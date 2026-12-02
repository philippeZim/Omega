//! LaTeX compilation with Tectonic, error parsing and SyncTeX parsing, shared by Omega and
//! omega-agent (a document on an SSH server is compiled there, #315).
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

impl SyncBox {
    #[doc(hidden)]
    pub fn for_test(file: &str) -> Self {
        SyncBox { page: 1, file: file.into(), line: 1, x: 0.0, y: 0.0, w: 1.0, h: 1.0 }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Diagnostic {
    /// Path of the file the message refers to (as reported by TeX, mapped back to the source dir).
    pub file: String,
    pub line: u32,
    pub message: String,
    pub severity: String,
}

/// One SyncTeX box: page (1-based), source line, and its PDF rectangle in PostScript points
/// (origin top-left of the page).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SyncBox {
    pub page: u32,
    pub file: String,
    pub line: u32,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CompileResult {
    pub ok: bool,
    pub pdf: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
    pub log: String,
    pub sync: Vec<SyncBox>,
    pub millis: u128,
}

/// Finds the root document for `path`: `% !TEX root = …`, the file itself if it has
/// `\documentclass`, else the nearest document in this or a parent folder that `\input`s /
/// `\include`s it, else the nearest main.tex.
pub fn find_root(path: &Path, content: &str) -> PathBuf {
    if let Some(root) = magic_root(path, content) {
        return root;
    }
    if content.contains("\\documentclass") {
        return path.to_path_buf();
    }
    let home = home_dir();
    let mut main = None;
    for dir in path.ancestors().skip(1).take(ROOT_SEARCH_DEPTH) {
        if dir.as_os_str().is_empty() {
            break;
        }
        if let Some(root) = including_document(dir, path) {
            return root;
        }
        if main.is_none() && dir.join("main.tex").is_file() {
            main = Some(dir.join("main.tex"));
        }
        // Don't climb out of the project (git root) or above the home folder.
        if dir.join(".git").exists() || dir == home {
            break;
        }
    }
    main.unwrap_or_else(|| path.to_path_buf())
}

/// The target of a `% !TEX root = …` comment in the first lines, as written (it can leave the folder).
pub fn magic_root(path: &Path, content: &str) -> Option<PathBuf> {
    for line in content.lines().take(10) {
        let l = line.trim_start_matches('%').trim();
        if let Some(rest) = l.strip_prefix("!TEX root").or_else(|| l.strip_prefix("!TeX root")) {
            let rel = rest.trim_start_matches([' ', '=']).trim();
            if let Some(dir) = path.parent() {
                return Some(dir.join(rel));
            }
        }
    }
    None
}

/// How many folders (the file's own and its parents) `find_root` searches.
const ROOT_SEARCH_DEPTH: usize = 6;

/// A `.tex` file directly in `dir` that has `\documentclass` and includes `file`
/// (`\input`, `\include` or `\subfile`, with or without `.tex`).
pub fn including_document(dir: &Path, file: &Path) -> Option<PathBuf> {
    let rel = file.strip_prefix(dir).ok()?;
    let mut docs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p != file && p.is_file() && p.extension().is_some_and(|e| e == "tex"))
        .collect();
    docs.sort();
    docs.into_iter().find(|p| {
        // A huge sibling is never read whole (#174).
        let Some(text) = p.to_str().and_then(|p| crate::fs::read_limited(p, crate::fs::MAX_TEXT_FILE).ok()).and_then(|b| String::from_utf8(b).ok()) else { return false };
        text.contains("\\documentclass") && includes(&text, rel)
    })
}

/// Whether `text` has an uncommented `\input{…}`, `\include{…}` or `\subfile{…}` naming `rel`.
pub fn includes(text: &str, rel: &Path) -> bool {
    let want = rel.with_extension("");
    for line in text.lines() {
        let code = line.split('%').next().unwrap_or("");
        for cmd in ["\\input{", "\\include{", "\\subfile{"] {
            for (i, _) in code.match_indices(cmd) {
                let arg = &code[i + cmd.len()..];
                let Some(end) = arg.find('}') else { continue };
                let name = arg[..end].trim().trim_start_matches("./");
                let name = Path::new(name.strip_suffix(".tex").unwrap_or(name));
                if name == want {
                    return true;
                }
            }
        }
    }
    false
}

/// Runs Tectonic in a prepared build dir and reads the result. `run` starts each attempt
/// (`cached`: the offline one).
pub fn run_and_collect(
    mk: &dyn Fn(&Path) -> std::process::Command,
    tectonic: &Path,
    build: &Path,
    root_dir: &Path,
    root_name: &str,
    started: std::time::Instant,
    run: &mut dyn FnMut(std::process::Command, bool) -> std::io::Result<std::process::Output>,
) -> Result<CompileResult, String> {
    // Offline first (≈0.2 s); if a package isn't cached yet, retry online so Tectonic can fetch it.
    // The online run can take minutes the first time (format + hundreds of support files), so it
    // keeps Tectonic's normal chatter and streams it to the UI as progress.
    let cmd = |cached: bool| {
        let mut c = mk(tectonic);
        c.current_dir(build);
        if cached {
            c.args(["--only-cached", "--chatter", "minimal"]);
        }
        c.args(["--synctex", "--keep-logs", "--keep-intermediates", "-Z", "continue-on-errors", "-Z"])
            .arg(format!("search-path={}", root_dir.display()))
            .arg(root_name);
        c
    };
    let mut out = run(cmd(true), true).map_err(|e| e.to_string())?;
    if !out.status.success() {
        out = run(cmd(false), false).map_err(|e| e.to_string())?;
    }

    let stem = root_name.trim_end_matches(".tex");
    let mut log = String::from_utf8_lossy(&out.stderr).to_string();
    log.push_str(&String::from_utf8_lossy(&out.stdout));
    let tex_log = std::fs::read_to_string(build.join(format!("{stem}.log"))).unwrap_or_default();

    let map_file = |f: &str| map_source(f, build, root_dir);

    let mut diagnostics = parse_tectonic(&log, &map_file);
    if diagnostics.iter().all(|d| d.severity != "error") {
        diagnostics.extend(parse_tex_log(&tex_log, &map_file).into_iter().filter(|d| d.severity == "warning"));
    }

    let pdf = build.join(format!("{stem}.pdf"));
    let sync = read_synctex(&build.join(format!("{stem}.synctex.gz")), &map_file).unwrap_or_default();
    let ok = out.status.success() && !diagnostics.iter().any(|d| d.severity == "error");
    Ok(CompileResult {
        ok,
        pdf: pdf.exists().then(|| crate::fs::norm(&pdf)),
        diagnostics,
        log: if tex_log.is_empty() { log } else { format!("{log}\n{tex_log}") },
        sync,
        millis: started.elapsed().as_millis(),
    })
}

/// Lists the overlays written into the build dir, so the next compile can remove them.
pub const OVERLAYS: &str = ".omega-overlays";

/// Puts the sources into the build dir: the root copy plus an overlay of the edited buffer
/// (relative to the root's directory). Overlays from earlier compiles are removed first: they
/// would shadow the source file in later compiles (unsaved edits that were saved, reverted or
/// discarded since). Returns the root's file name.
pub fn prepare_build(build: &Path, root: &Path, root_dir: &Path, src_path: &Path, content: &str) -> Result<String, String> {
    if let Ok(list) = std::fs::read_to_string(build.join(OVERLAYS)) {
        for rel in list.lines().filter(|l| !l.is_empty()) {
            let rel = Path::new(rel);
            if rel.is_relative() && !rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
                let _ = std::fs::remove_file(build.join(rel));
            }
        }
        let _ = std::fs::remove_file(build.join(OVERLAYS));
    }
    let root_name = root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or("main.tex".into());
    let root_copy = build.join(&root_name);
    if root == src_path {
        std::fs::write(&root_copy, content).map_err(|e| e.to_string())?;
    } else {
        std::fs::copy(root, &root_copy).map_err(|e| format!("Root-Datei {}: {e}", root.display()))?;
        if let Ok(rel) = src_path.strip_prefix(root_dir) {
            let overlay = build.join(rel);
            if let Some(p) = overlay.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            std::fs::write(build.join(OVERLAYS), format!("{}\n", rel.to_string_lossy())).map_err(|e| e.to_string())?;
            std::fs::write(&overlay, content).map_err(|e| e.to_string())?;
        }
    }
    Ok(root_name)
}

/// Maps a file name as TeX reports it (relative to the build dir, or a path inside it) back to
/// the source dir. `\input{chapters/one}` is reported without `.tex`, so that is added when only
/// the `.tex` file exists. TeX reports absolute paths with symlinks resolved (e.g. a cache dir
/// that is a symlink from an old app id), so the canonical build and root dirs are matched too.
pub fn map_source(f: &str, build: &Path, root_dir: &Path) -> String {
    let p = Path::new(f);
    let build_real = canonical(build);
    let root_real = canonical(root_dir);
    let rel = p
        .strip_prefix(build)
        .ok()
        .or_else(|| build_real.as_deref().and_then(|b| p.strip_prefix(b).ok()))
        .or_else(|| root_real.as_deref().filter(|r| *r != root_dir).and_then(|r| p.strip_prefix(r).ok()))
        .unwrap_or(p);
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    let mut path = if rel.is_absolute() { rel.to_path_buf() } else { root_dir.join(rel) };
    if !path.exists() {
        let mut tex = path.clone().into_os_string();
        tex.push(".tex");
        if Path::new(&tex).is_file() {
            path = tex.into();
        }
    }
    crate::fs::norm(path)
}

/// `canonicalize` without the verbatim prefix Windows adds (`\\?\C:\…`), which would never
/// match the plain `C:\…` paths TeX reports. UNC paths (`\\?\UNC\…`) are kept as they are.
pub fn canonical(p: &Path) -> Option<PathBuf> {
    let c = p.canonicalize().ok()?;
    let plain = c.to_str().and_then(|s| s.strip_prefix(r"\\?\")).filter(|r| !r.starts_with("UNC\\")).map(PathBuf::from);
    Some(plain.unwrap_or(c))
}

#[derive(Serialize, Clone)]
pub struct Progress {
    /// "format" (building the LaTeX format, first run only), "download", "tex", "rerun", "pdf", "write"
    pub phase: &'static str,
    /// Files downloaded so far in this run.
    pub downloads: u32,
    /// File currently being downloaded.
    pub file: Option<String>,
}

/// Tectonic reports `error: file.tex:12: Undefined control sequence` (also `warning:`).
pub fn parse_tectonic(out: &str, map_file: &dyn Fn(&str) -> String) -> Vec<Diagnostic> {
    let mut v = Vec::new();
    for line in out.lines() {
        let (sev, rest) = if let Some(r) = line.strip_prefix("error: ") {
            ("error", r)
        } else if let Some(r) = line.strip_prefix("warning: ") {
            ("warning", r)
        } else {
            continue;
        };
        if rest.starts_with("errors were issued by the TeX engine") {
            continue;
        }
        match split_location(rest) {
            Some((f, l, m)) => v.push(Diagnostic { file: map_file(f), line: l, message: m.into(), severity: sev.into() }),
            None => v.push(Diagnostic { file: String::new(), line: 0, message: rest.trim().into(), severity: sev.into() }),
        }
    }
    // Tectonic repeats messages on every TeX pass (not necessarily adjacent): keep the first of each.
    let mut seen = std::collections::HashSet::new();
    v.retain(|d| seen.insert((d.file.clone(), d.line, d.message.clone())));
    v
}

/// Splits `file:line: message` at the first `:<digits>:` segment, so colons inside the
/// file name (Windows drive letters like `C:\x\a.tex`) or the message don't break it.
pub fn split_location(rest: &str) -> Option<(&str, u32, &str)> {
    for (i, _) in rest.match_indices(':') {
        let after = &rest[i + 1..];
        let Some(j) = after.find(':') else { break };
        let file = rest[..i].trim();
        if let (false, Ok(line)) = (file.is_empty(), after[..j].trim().parse::<u32>()) {
            return Some((file, line, after[j + 1..].trim()));
        }
    }
    None
}

/// Picks up `LaTeX Warning: … on input line 42.` style warnings from the .log.
pub fn parse_tex_log(log: &str, _map_file: &dyn Fn(&str) -> String) -> Vec<Diagnostic> {
    let mut v = Vec::new();
    let joined = log.replace("\n", " ");
    for chunk in joined.split("LaTeX Warning: ").skip(1) {
        let msg: String = chunk.chars().take(300).collect();
        let line = msg
            .find("input line ")
            .and_then(|i| msg[i + 11..].split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok()))
            .unwrap_or(0);
        let text = msg.split(" on input line").next().unwrap_or(&msg).split("  ").next().unwrap_or("").trim().to_string();
        if !text.is_empty() {
            v.push(Diagnostic { file: String::new(), line, message: text, severity: "warning".into() });
        }
    }
    v
}

/// Minimal SyncTeX reader: returns every box/glue/kern record with its page and rectangle.
pub fn read_synctex(path: &Path, map_file: &dyn Fn(&str) -> String) -> Option<Vec<SyncBox>> {
    let mut raw = String::new();
    GzDecoder::new(std::fs::File::open(path).ok()?).read_to_string(&mut raw).ok()?;

    let mut inputs: std::collections::HashMap<u32, String> = Default::default();
    let (mut unit, mut mag, mut xoff, mut yoff) = (1.0f32, 1000.0f32, 0.0f32, 0.0f32);
    let mut page = 0u32;
    let mut out = Vec::new();
    // TeX sp → PostScript big points
    let to_bp = |v: f32, unit: f32, mag: f32| v * unit * mag / 1000.0 / 65781.76;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("Input:") {
            if let Some((tag, file)) = rest.split_once(':') {
                if let Ok(t) = tag.parse() {
                    inputs.insert(t, map_file(file));
                }
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("Unit:") { unit = v.parse().unwrap_or(1.0); continue; }
        if let Some(v) = line.strip_prefix("Magnification:") { mag = v.parse().unwrap_or(1000.0); continue; }
        if let Some(v) = line.strip_prefix("X Offset:") { xoff = v.parse().unwrap_or(0.0); continue; }
        if let Some(v) = line.strip_prefix("Y Offset:") { yoff = v.parse().unwrap_or(0.0); continue; }
        if let Some(v) = line.strip_prefix('{') { page = v.parse().unwrap_or(page); continue; }

        let kind = line.as_bytes().first().copied().unwrap_or(0);
        if !matches!(kind, b'[' | b'(' | b'h' | b'v' | b'x' | b'k' | b'g' | b'$') {
            continue;
        }
        // Format: K tag,line:x,y[:W,H,D]
        let body = &line[1..];
        let mut sections = body.split(':');
        let (Some(tl), Some(xy)) = (sections.next(), sections.next()) else { continue };
        let Some((tag, ln)) = tl.split_once(',') else { continue };
        let Some((x, y)) = xy.split_once(',') else { continue };
        let (Ok(tag), Ok(ln), Ok(x), Ok(y)) = (tag.parse::<u32>(), ln.parse::<u32>(), x.parse::<f32>(), y.parse::<f32>()) else { continue };
        let (mut w, mut hgt) = (0.0, 0.0);
        if let Some(whd) = sections.next() {
            let n: Vec<f32> = whd.split(',').filter_map(|s| s.parse().ok()).collect();
            if n.len() >= 2 {
                w = n[0];
                hgt = n[1];
            }
        }
        if ln == 0 {
            continue;
        }
        out.push(SyncBox {
            page,
            file: inputs.get(&tag).cloned().unwrap_or_default(),
            line: ln,
            x: to_bp(x, unit, mag) + to_bp(xoff, 1.0, 1000.0),
            y: to_bp(y - hgt, unit, mag) + to_bp(yoff, 1.0, 1000.0),
            w: to_bp(w, unit, mag),
            h: to_bp(hgt, unit, mag).max(8.0),
        });
    }
    Some(out)
}


/// Stops a run from outside and bounds what it keeps in memory.
pub struct RunGuard<'a> {
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub deadline: std::time::Instant,
    pub max_output: usize,
}

/// Runs Tectonic, turning its `note:` lines (stdout) into progress. With a guard, a cancelled or
/// overdue run is killed and ends in an `Interrupted` error.
pub fn run_with_progress(mut c: std::process::Command, emit: &(dyn Fn(Progress) + Sync), guard: Option<&RunGuard>) -> std::io::Result<std::process::Output> {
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
