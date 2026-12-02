//! LaTeX compilation with Tectonic, error parsing and SyncTeX parsing.
//!
//! The current (possibly unsaved) buffer is compiled without touching the user's files:
//! the root .tex is copied into a per-project build dir, the edited file is overlaid there,
//! and Tectonic's search path points back at the source dir for everything else.
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub use omega_core::latex::*;

fn which(cmd: &str) -> Option<PathBuf> {
    crate::env::which(cmd)
}

#[tauri::command]
pub async fn latex_available(path: Option<String>) -> bool {
    // A document on an SSH server is compiled there, with that server's Tectonic (#315).
    if let Some(r) = path.as_deref().and_then(crate::remote::of) {
        return crate::remote::procs::which(&r, "tectonic").await.ok().flatten().is_some();
    }
    which("tectonic").is_some()
}

#[tauri::command]
pub async fn latex_compile(app: AppHandle, window: tauri::WebviewWindow, path: Option<String>, content: String) -> Result<CompileResult, String> {
    if let Some(r) = path.as_deref().and_then(crate::remote::of) {
        return crate::remote::procs::latex(r, content).await;
    }
    let owner = window.label().to_string();
    tauri::async_runtime::spawn_blocking(move || compile(&app, &owner, path, content))
        .await
        .map_err(|e| e.to_string())?
}

fn compile(app: &AppHandle, owner: &str, path: Option<String>, content: String) -> Result<CompileResult, String> {
    let started = std::time::Instant::now();
    let tectonic = which("tectonic").ok_or("TECTONIC_MISSING")?;

    let home = crate::env::home();
    let src_path = path.map(PathBuf::from).unwrap_or_else(|| home.join("untitled.tex"));
    let src_dir = src_path.parent().unwrap_or(&home).to_path_buf();
    let root = find_root(&src_path, &content);
    let root_dir = root.parent().unwrap_or(&src_dir).to_path_buf();

    let mut h = DefaultHasher::new();
    root.hash(&mut h);
    let build = app
        .path()
        .app_cache_dir()
        .map_err(|e| e.to_string())?
        .join("latex")
        .join(format!("{:x}", h.finish()));
    std::fs::create_dir_all(&build).map_err(|e| e.to_string())?;

    let root_name = prepare_build(&build, &root, &root_dir, &src_path, &content)?;
    let emit = |p: Progress| {
        crate::windows::emit(app, owner, "latex-progress", p);
    };
    run_and_collect(&|p| crate::env::command(p), &tectonic, &build, &root_dir, &root_name, started, &mut |mut c, cached| if cached { c.output() } else { run_with_progress(c, &emit, None) })
}

/// Stops a run from outside and bounds what it keeps in memory.
pub(crate) struct RunGuard<'a> {
    pub(crate) cancel: &'a std::sync::atomic::AtomicBool,
    pub(crate) deadline: std::time::Instant,
    pub(crate) max_output: usize,
}

/// Runs Tectonic, turning its `note:` lines (stdout) into progress. With a guard, a cancelled or
/// overdue run is killed and ends in an `Interrupted` error.
pub(crate) fn run_with_progress(mut c: std::process::Command, emit: &(dyn Fn(Progress) + Sync), guard: Option<&RunGuard>) -> std::io::Result<std::process::Output> {
    use std::io::BufRead;
    use std::process::Stdio;
    use std::sync::atomic::{AtomicBool, Ordering};
    let max_output = guard.map_or(usize::MAX, |g| g.max_output);
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let mut stderr = child.stderr.take().expect("piped stderr");
    let child_stdout = child.stdout.take().expect("piped stdout");
    let err_thread = std::thread::spawn(move || {
        let mut b = Vec::new();
        let mut chunk = [0u8; 8192];
        while let Ok(n) = stderr.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if b.len() < max_output {
                b.extend_from_slice(&chunk[..n]);
            }
        }
        b
    });
    let child = std::sync::Mutex::new(child);
    let (finished, stopped) = (AtomicBool::new(false), AtomicBool::new(false));
    let mut stdout = Vec::new();
    let mut phase = "tex";
    let mut downloads = 0;
    std::thread::scope(|scope| -> std::io::Result<()> {
    if let Some(g) = guard {
        let (child, finished, stopped) = (&child, &finished, &stopped);
        scope.spawn(move || {
            while !finished.load(Ordering::SeqCst) {
                if g.cancel.load(Ordering::SeqCst) || std::time::Instant::now() > g.deadline {
                    stopped.store(true, Ordering::SeqCst);
                    let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
        });
    }
    let done = |r| {
        finished.store(true, Ordering::SeqCst);
        r
    };
    for line in std::io::BufReader::new(child_stdout).split(b'\n') {
        let line = match line {
            Ok(l) => l,
            Err(e) => return done(Err(e)),
        };
        let text = String::from_utf8_lossy(&line);
        let note = text.trim().strip_prefix("note: ").unwrap_or("");
        let mut file = None;
        if note.starts_with("generating format") {
            phase = "format";
        } else if let Some(f) = note.strip_prefix("downloading ") {
            downloads += 1;
            file = Some(f.to_string());
            if phase != "format" && phase != "pdf" {
                phase = "download";
            }
        } else if note.starts_with("Running TeX") {
            phase = "tex";
        } else if note.starts_with("Rerunning TeX") {
            phase = "rerun";
        } else if note.starts_with("Running xdvipdfmx") {
            phase = "pdf";
        } else if note.starts_with("Writing") {
            phase = "write";
        } else {
            if stdout.len() < max_output {
                stdout.extend_from_slice(&line);
                stdout.push(b'\n');
            }
            continue;
        }
        emit(Progress { phase, downloads, file });
    }
    done(Ok(()))
    })?;
    let status = child.into_inner().unwrap_or_else(|e| e.into_inner()).wait()?;
    if stopped.load(Ordering::SeqCst) {
        return Err(std::io::Error::from(std::io::ErrorKind::Interrupted));
    }
    Ok(std::process::Output { status, stdout, stderr: err_thread.join().unwrap_or_default() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Run with LATEX_TEST_DIR pointing at a dir containing main.synctex.gz.
    #[test]
    fn synctex_and_errors() {
        let out = "error: main.tex:9: Undefined control sequence\nerror: main.tex:9: Undefined control sequence\nwarning: errors were issued by the TeX engine, but were ignored; use --print";
        let d = parse_tectonic(out, &|f| f.to_string());
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].line, 9);
        let Ok(dir) = std::env::var("LATEX_TEST_DIR") else { return };
        let boxes = read_synctex(&Path::new(&dir).join("main.synctex.gz"), &|f| f.to_string()).unwrap();
        let l5: Vec<_> = boxes.iter().filter(|b| b.line == 5).collect();
        println!("{} boxes; line 5: {:?}", boxes.len(), l5.first().map(|b| (b.page, b.x, b.y, b.w, b.h)));
        assert!(!l5.is_empty());
        assert!(l5.iter().all(|b| b.x > 50.0 && b.x < 600.0 && b.y > 50.0 && b.y < 800.0));
    }

    fn id(f: &str) -> String {
        f.to_string()
    }

    #[test]
    fn tectonic_warning_and_no_location() {
        let out = "note: Running TeX ...\nwarning: main.tex:4: Overfull \\hbox\nerror: something went wrong\nwarning: no colon here";
        let d = parse_tectonic(out, &|f| format!("/src/{f}"));
        assert_eq!(d.len(), 3);
        assert_eq!((d[0].file.as_str(), d[0].line, d[0].message.as_str(), d[0].severity.as_str()), ("/src/main.tex", 4, "Overfull \\hbox", "warning"));
        assert_eq!((d[1].file.as_str(), d[1].line, d[1].message.as_str(), d[1].severity.as_str()), ("", 0, "something went wrong", "error"));
        assert_eq!((d[2].file.as_str(), d[2].line, d[2].message.as_str()), ("", 0, "no colon here"));
    }

    #[test]
    fn tectonic_non_numeric_line_falls_back() {
        let d = parse_tectonic("error: a.tex:x: msg", &id);
        assert_eq!((d[0].file.as_str(), d[0].line, d[0].message.as_str()), ("", 0, "a.tex:x: msg"));
    }

    #[test]
    fn tectonic_dedupes_non_adjacent() {
        let out = "error: a.tex:1: A\nerror: a.tex:2: B\nerror: a.tex:1: A\nerror: b.tex:1: A\nwarning: a.tex:2: B";
        let d = parse_tectonic(out, &id);
        let got: Vec<_> = d.iter().map(|d| (d.file.as_str(), d.line, d.message.as_str())).collect();
        // Same file/line/message with another severity counts as a duplicate too.
        assert_eq!(got, vec![("a.tex", 1, "A"), ("a.tex", 2, "B"), ("b.tex", 1, "A")]);
    }

    #[test]
    fn tectonic_windows_path() {
        let d = parse_tectonic("error: C:\\x\\a.tex:3: msg", &id);
        assert_eq!((d[0].file.as_str(), d[0].line, d[0].message.as_str()), ("C:\\x\\a.tex", 3, "msg"));
    }

    #[test]
    fn tectonic_message_with_colons() {
        let out = "error: a.tex:5: Missing $ inserted: see b.tex:12: here\nwarning: C:\\x\\a.tex:7: Overfull \\hbox: 3pt too wide";
        let d = parse_tectonic(out, &id);
        let got: Vec<_> = d.iter().map(|d| (d.file.as_str(), d.line, d.message.as_str(), d.severity.as_str())).collect();
        assert_eq!(
            got,
            vec![
                ("a.tex", 5, "Missing $ inserted: see b.tex:12: here", "error"),
                ("C:\\x\\a.tex", 7, "Overfull \\hbox: 3pt too wide", "warning"),
            ]
        );
    }

    #[test]
    fn tectonic_unix_path_and_no_line() {
        let d = parse_tectonic("error: /home/u/a.tex:3: msg\nerror: C:\\x\\a.tex: no line", &id);
        assert_eq!((d[0].file.as_str(), d[0].line, d[0].message.as_str()), ("/home/u/a.tex", 3, "msg"));
        assert_eq!((d[1].file.as_str(), d[1].line, d[1].message.as_str()), ("", 0, "C:\\x\\a.tex: no line"));
    }

    #[test]
    fn tex_log_reference_warning() {
        let log = "(./main.tex\nLaTeX Warning: Reference `fig:a' on page 1 undefined on input line 42.\n\n[1]";
        let d = parse_tex_log(log, &id);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].line, 42);
        assert_eq!(d[0].message, "Reference `fig:a' on page 1 undefined");
        assert_eq!(d[0].severity, "warning");
        assert_eq!(d[0].file, "");
    }

    #[test]
    fn tex_log_without_input_line() {
        let log = "LaTeX Warning: There were undefined references.\n\n\nLaTeX Warning: Label(s) may have changed. Rerun to get cross-references right.\n\n )";
        let d = parse_tex_log(log, &id);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].line, d[0].message.as_str()), (0, "There were undefined references."));
        assert_eq!((d[1].line, d[1].message.as_str()), (0, "Label(s) may have changed. Rerun to get cross-references right."));
    }

    #[test]
    fn tex_log_wrapped_lines() {
        let log = "LaTeX Warning: Citation `knuth84' on page 3 undefined on input\nline 17.\n\n";
        let d = parse_tex_log(log, &id);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].line, 17);
        assert_eq!(d[0].message, "Citation `knuth84' on page 3 undefined");
        let log = "LaTeX Warning: Reference `a' on page 1 undefined\non input line 5.\n\n";
        let d = parse_tex_log(log, &id);
        assert_eq!((d[0].line, d[0].message.as_str()), (5, "Reference `a' on page 1 undefined"));
        assert!(parse_tex_log("no warnings here", &id).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn source_through_symlinked_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        std::fs::create_dir_all(real.join("cache/abc")).unwrap();
        std::fs::create_dir_all(real.join("proj")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (build, src) = (link.join("cache/abc"), link.join("proj"));
        let norm = |p: PathBuf| crate::env::norm(p);
        let real = real.canonicalize().unwrap();
        // SyncTeX names the build copy by its resolved path.
        let f = real.join("cache/abc/./main.tex");
        assert_eq!(map_source(&f.to_string_lossy(), &build, &src), norm(src.join("main.tex")));
        // Files found through the search path, resolved as well.
        let f = real.join("proj/chapters/one.tex");
        assert_eq!(map_source(&f.to_string_lossy(), &build, &src), norm(src.join("chapters/one.tex")));
        // Unresolved and relative names keep working.
        assert_eq!(map_source(&build.join("main.tex").to_string_lossy(), &build, &src), norm(src.join("main.tex")));
        assert_eq!(map_source("./chapters/one.tex", &build, &src), norm(src.join("chapters/one.tex")));
        assert_eq!(map_source("/usr/share/x.sty", &build, &src), "/usr/share/x.sty");
    }

    #[test]
    fn source_without_tex_extension() {
        let dir = tempfile::tempdir().unwrap();
        let (src, build) = (dir.path().join("src"), dir.path().join("build"));
        std::fs::create_dir_all(src.join("chapters")).unwrap();
        std::fs::write(src.join("chapters/broken.tex"), "").unwrap();
        std::fs::write(src.join("data"), "").unwrap();
        std::fs::write(src.join("data.tex"), "").unwrap();
        let norm = |p: PathBuf| crate::env::norm(p);
        assert_eq!(map_source("chapters/broken", &build, &src), norm(src.join("chapters/broken.tex")));
        assert_eq!(map_source("./chapters/broken.tex", &build, &src), norm(src.join("chapters/broken.tex")));
        assert_eq!(map_source(&build.join("main.tex").to_string_lossy(), &build, &src), norm(src.join("main.tex")));
        // An existing file without extension is kept; a missing one stays as reported.
        assert_eq!(map_source("data", &build, &src), norm(src.join("data")));
        assert_eq!(map_source("missing", &build, &src), norm(src.join("missing")));
    }

    #[test]
    fn stale_overlays_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (src, build) = (dir.path().join("src"), dir.path().join("build"));
        std::fs::create_dir_all(src.join("chapters")).unwrap();
        std::fs::create_dir_all(&build).unwrap();
        let (main, one) = (src.join("main.tex"), src.join("chapters/one.tex"));
        std::fs::write(&main, "\\documentclass{article}").unwrap();
        std::fs::write(&one, "saved").unwrap();
        // Compiling while chapters/one.tex has unsaved edits overlays them.
        assert_eq!(prepare_build(&build, &main, &src, &one, "unsaved").unwrap(), "main.tex");
        assert_eq!(std::fs::read_to_string(build.join("chapters/one.tex")).unwrap(), "unsaved");
        // The edits are discarded and main.tex is compiled: the source file must win again.
        prepare_build(&build, &main, &src, &main, "\\documentclass{article}").unwrap();
        assert!(!build.join("chapters/one.tex").exists());
        assert!(!build.join(OVERLAYS).exists());
        assert!(build.join("main.tex").exists());
        // A manifest entry can't delete anything outside the build dir.
        std::fs::write(build.join(OVERLAYS), "../src/chapters/one.tex\n/etc/passwd\n").unwrap();
        prepare_build(&build, &main, &src, &main, "x").unwrap();
        assert!(one.exists());
    }

    #[test]
    fn root_magic_comment() {
        let p = Path::new("/proj/chapters/ch1.tex");
        assert_eq!(find_root(p, "% !TEX root = ../main.tex\n\\section{A}"), Path::new("/proj/chapters").join("../main.tex"));
        assert_eq!(find_root(p, "%!TeX root=main.tex\n"), Path::new("/proj/chapters/main.tex"));
        // Magic comment wins over \documentclass.
        assert_eq!(find_root(p, "% !TEX root = book.tex\n\\documentclass{article}"), Path::new("/proj/chapters/book.tex"));
    }

    #[test]
    fn root_documentclass_sibling_and_self() {
        let dir = tempfile::tempdir().unwrap();
        let ch = dir.path().join("ch.tex");
        assert_eq!(find_root(&ch, "\\section{A}"), ch);
        assert_eq!(find_root(&ch, "\\documentclass{article}"), ch);
        std::fs::write(dir.path().join("main.tex"), "\\documentclass{article}").unwrap();
        assert_eq!(find_root(&ch, "\\section{A}"), dir.path().join("main.tex"));
        assert_eq!(find_root(&ch, "\\documentclass{article}"), ch);
    }

    #[test]
    fn including_document_skips_a_huge_sibling() {
        let t = tempfile::tempdir().unwrap();
        let (huge, part) = (t.path().join("huge.tex"), t.path().join("part.tex"));
        std::fs::write(&huge, "\\documentclass{article}\n\\input{part}\n").unwrap();
        std::fs::OpenOptions::new().write(true).open(&huge).unwrap().set_len(crate::fs::MAX_TEXT_FILE + 1).unwrap();
        std::fs::write(&part, "x").unwrap();
        assert_eq!(including_document(t.path(), &part), None);
    }

    #[test]
    fn root_in_parent_folder() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path();
        std::fs::create_dir_all(proj.join("chapters/deep")).unwrap();
        std::fs::create_dir(proj.join(".git")).unwrap();
        let one = proj.join("chapters/one.tex");
        // A parent main.tex is found even without an \input of the file.
        std::fs::write(proj.join("main.tex"), "\\documentclass{article}").unwrap();
        assert_eq!(find_root(&one, "\\section{A}"), proj.join("main.tex"));
        // A document that includes the file wins over main.tex.
        std::fs::write(proj.join("thesis.tex"), "\\documentclass{book}\n% \\input{chapters/two}\n\\input{./chapters/one}\n").unwrap();
        assert_eq!(find_root(&one, "\\section{A}"), proj.join("thesis.tex"));
        assert_eq!(find_root(&proj.join("chapters/deep/x.tex"), ""), proj.join("main.tex"));
        // Commented-out includes don't count.
        assert_eq!(find_root(&proj.join("chapters/two.tex"), ""), proj.join("main.tex"));
        // The search stops at the git root.
        let sub = proj.join("sub");
        std::fs::create_dir_all(sub.join(".git")).unwrap();
        assert_eq!(find_root(&sub.join("a.tex"), ""), sub.join("a.tex"));
    }

    #[test]
    fn include_matching() {
        let rel = Path::new("chapters/one.tex");
        assert!(includes("\\input{chapters/one}", rel));
        assert!(includes("x \\include{ chapters/one.tex }", rel));
        assert!(includes("\\subfile{./chapters/one}", rel));
        assert!(!includes("\\input{chapters/one2}", rel));
        assert!(!includes("% \\input{chapters/one}", rel));
    }
}
