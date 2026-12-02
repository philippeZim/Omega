//! LaTeX and images for Code Together guests, on the host.
//!
//! Compiling is what the `run` capability allows, so it uses the host's normal Tectonic path. A guest
//! names a shared file and nothing else: no flags, environment or paths outside the project. The
//! shared text goes into a separate build dir, so the host's files and its own builds stay as they are.
use serde::Serialize;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use tauri::{AppHandle, Manager};

pub use omega_core::guest_latex::*;
use omega_core::latex::Progress;








/// Host: a project image for a guest's Markdown preview. Errors are stable codes without paths.
#[tauri::command]
pub async fn collab_read_image(app: AppHandle, window: tauri::WebviewWindow, root: String, rel: String) -> Result<GuestImage, String> {
    crate::collab::guard(&app, &window, Some(&root)).map_err(|_| "asset_missing".to_string())?;
    if let Some(r) = crate::remote::of(&root) {
        return r.call(omega_core::proto::Op::GuestImage { root: r.path.clone(), rel }).await.map_err(|e| if e.starts_with("asset_") || e == "too_large" { e } else { "asset_missing".into() });
    }
    tauri::async_runtime::spawn_blocking(move || read_image(Path::new(&root), &rel).map_err(str::to_string))
        .await
        .map_err(|_| "asset_missing".to_string())?
}


















#[derive(Default)]
struct Jobs {
    /// The one compile running for guests.
    active: Option<(String, Arc<AtomicBool>)>,
    /// Cancels that came before their job started. Job ids are unique, so old ones do no harm.
    early: VecDeque<String>,
}

impl Jobs {
    fn claim(&mut self, job: &str) -> Result<Arc<AtomicBool>, &'static str> {
        if let Some(i) = self.early.iter().position(|j| j == job) {
            self.early.remove(i);
            return Err("cancelled");
        }
        if self.active.is_some() {
            return Err("busy");
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.active = Some((job.to_string(), cancel.clone()));
        Ok(cancel)
    }

    fn cancel(&mut self, job: &str) {
        match &self.active {
            Some((id, cancel)) if id == job => cancel.store(true, Ordering::SeqCst),
            _ => {
                if self.early.len() >= MAX_EARLY_CANCELS {
                    self.early.pop_front();
                }
                self.early.push_back(job.to_string());
            }
        }
    }
}

const MAX_EARLY_CANCELS: usize = 64;
static JOBS: LazyLock<Mutex<Jobs>> = LazyLock::new(Default::default);
fn jobs() -> std::sync::MutexGuard<'static, Jobs> {
    JOBS.lock().unwrap_or_else(|e| e.into_inner())
}

struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        jobs().active = None;
    }
}

#[derive(Serialize, Clone)]
struct JobProgress {
    job: String,
    #[serde(flatten)]
    progress: Progress,
}

/// Host: compiles a shared file for a guest. Errors are stable codes without paths.
#[tauri::command]
pub async fn latex_guest_compile(app: AppHandle, window: tauri::WebviewWindow, job: String, root: Option<String>, file: Option<String>, content: String, overlays: Vec<Overlay>) -> Result<GuestCompile, String> {
    crate::collab::guard(&app, &window, root.as_deref()).map_err(|_| "compile_failed".to_string())?;
    let cancel = jobs().claim(&job)?;
    let slot = Slot;
    // A host's project on an SSH server compiles there, with the same rules (#316).
    if let Some(r) = root.as_deref().and_then(crate::remote::of) {
        let _slot = slot;
        return crate::remote::guest_latex(&r, job, file, content, overlays, cancel).await;
    }
    let tectonic = crate::env::which("tectonic").ok_or("tectonic_missing")?;
    let cache = app.path().app_cache_dir().map_err(|_| "compile_failed")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _slot = slot;
        let emit = |progress: Progress| {
            crate::windows::emit(&app, window.label(), "latex-guest-progress", JobProgress { job: job.clone(), progress });
        };
        let req = Request { root: root.as_deref().map(Path::new), file: file.as_deref(), content: &content, overlays: &overlays };
        compile_job(&|p| crate::env::command(p), &tectonic, &cache, &req, &cancel, &emit).map_err(str::to_string)
    })
    .await
    .map_err(|_| "compile_failed".to_string())?
}

#[tauri::command]
pub fn latex_guest_cancel(app: AppHandle, window: tauri::WebviewWindow, job: String) {
    if !crate::collab::can_cancel(&app, &window) {
        return;
    }
    jobs().cancel(&job);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)]
    use omega_core::latex::{Diagnostic, SyncBox};
    #[allow(unused_imports)]
    use serde::Deserialize;
    #[allow(unused_imports)]
    use std::{io::Read, path::{Component, PathBuf}, time::{Duration, Instant}};

    fn no_progress(_: Progress) {}

    /// Tectonic with a cached LaTeX format, for the tests that really compile.
    fn tectonic() -> Option<PathBuf> {
        let exe = crate::env::which("tectonic").or_else(|| {
            let p = crate::env::home().join(".local/share/com.eron.ide/tools/tectonic/tectonic");
            p.is_file().then_some(p)
        })?;
        let cache = std::env::var_os("TECTONIC_CACHE_DIR").map(PathBuf::from).unwrap_or_else(|| crate::env::home().join(".cache/tectonic"));
        std::fs::read_dir(cache.join("formats")).ok()?.next().map(|_| exe)
    }

    const END: &str = "\\shipout\\hbox{\\vrule width 1pt height 1pt}\\csname @@end\\endcsname\\end\n";

    #[test]
    fn the_root_stays_in_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(project.join("ch")).unwrap();
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(dir.path().join("evil.tex"), "\\documentclass{article}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("evil.tex"), project.join("link.tex")).unwrap();
        std::fs::write(project.join("main.tex"), "\\documentclass{article}").unwrap();
        std::fs::write(project.join(".git/x.tex"), "").unwrap();
        for bad in ["../../evil.tex", "/etc/passwd", "../.git/x.tex"] {
            assert_eq!(guest_root(&project, "ch/a.tex", &format!("% !TEX root = {bad}\n")), Err("root_outside"), "{bad}");
        }
        #[cfg(unix)]
        assert_eq!(guest_root(&project, "ch/a.tex", "% !TEX root = ../link.tex\n"), Err("root_outside"));
        assert_eq!(guest_root(&project, "ch/a.tex", "% !TEX root = ../main.tex\n"), Ok(project.join("main.tex")));
        for bad in ["../evil.tex", ".git/x.tex", "/etc/passwd"] {
            assert_eq!(guest_root(&project, bad, ""), Err("path_refused"), "{bad}");
        }
    }

    #[test]
    fn a_guessed_root_outside_the_project_falls_back_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(dir.path().join("main.tex"), "\\documentclass{article}\n\\input{proj/a}\n").unwrap();
        assert_eq!(guest_root(&project, "a.tex", "text"), Ok(project.join("a.tex")));
    }

    #[test]
    fn results_name_only_project_files() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(project.join("ch")).unwrap();
        std::fs::write(project.join("ch/a.tex"), "").unwrap();
        let abs = project.join("ch/a.tex");
        assert_eq!(to_project(&abs.to_string_lossy(), Some(&project)), "ch/a.tex");
        assert_eq!(to_project(&abs.canonicalize().unwrap().to_string_lossy(), Some(&project)), "ch/a.tex");
        for other in ["/etc/passwd", "article.cls", "../x.tex"] {
            assert_eq!(to_project(other, Some(&project)), "", "{other}");
        }
        assert_eq!(to_project(&abs.to_string_lossy(), None), "");
    }

    #[test]
    fn logs_lose_host_paths_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let (build, project) = (dir.path().join("cache/guest-1"), dir.path().join("proj"));
        std::fs::create_dir_all(&build).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let p = project.to_string_lossy().to_string();
        let (head, rest) = p.split_at(p.len() / 2);
        let log = format!("({}/main.tex\n! Undefined control sequence.\nl.3 ({head}\n{rest}/ch/a.tex) ({}/x.aux) 100% /usr/share/x", build.display(), project.display());
        let out = scrub(&log, &build, Some(&project));
        assert!(!out.contains(&p) && !out.contains(head), "{out}");
        assert!(out.starts_with("(main.tex\n! Undefined control sequence.\nl.3 (ch/a.tex) (x.aux) 100% /usr/share/x"), "{out}");
    }

    #[test]
    fn the_shared_text_is_compiled_and_the_host_files_stay() {
        let Some(exe) = tectonic() else { return eprintln!("skipped: needs Tectonic with a cached format") };
        let dir = tempfile::tempdir().unwrap();
        let (project, cache) = (dir.path().join("proj"), dir.path().join("cache"));
        std::fs::create_dir_all(project.join("ch")).unwrap();
        std::fs::write(project.join("main.tex"), "saved main").unwrap();
        std::fs::write(project.join("ch/one.tex"), "\\immediate\\write16{SAVED-PART}\n").unwrap();
        let doc = format!("\\immediate\\write16{{UNSAVED-MAIN}}\n\\input{{ch/one}}\n{END}");
        let overlays = [Overlay { rel: "ch/one.tex".into(), text: "\\immediate\\write16{UNSAVED-PART}\n".into() }];
        let req = Request { root: Some(&project), file: Some("main.tex"), content: &doc, overlays: &overlays };
        let r = compile_job(&|p| crate::env::command(p), &exe, &cache, &req, &AtomicBool::new(false), &no_progress).unwrap();
        assert!(r.log.contains("UNSAVED-MAIN") && r.log.contains("UNSAVED-PART") && !r.log.contains("SAVED-PART\n\n"), "{}", r.log);
        assert!(r.pdf.is_some());
        assert_eq!(std::fs::read_to_string(project.join("main.tex")).unwrap(), "saved main");
        assert_eq!(std::fs::read_to_string(project.join("ch/one.tex")).unwrap(), "\\immediate\\write16{SAVED-PART}\n");
        assert_eq!(std::fs::read_dir(&project).unwrap().count(), 2, "nothing new in the project");
        assert!(!r.log.contains(&project.display().to_string()) && !r.log.contains(&cache.display().to_string()), "{}", r.log);
    }

    #[test]
    fn shell_escape_stays_off() {
        let Some(exe) = tectonic() else { return eprintln!("skipped: needs Tectonic with a cached format") };
        let dir = tempfile::tempdir().unwrap();
        let (project, marker) = (dir.path().join("proj"), dir.path().join("pwned"));
        std::fs::create_dir_all(&project).unwrap();
        let doc = format!("\\immediate\\write18{{touch {}}}\n{END}", marker.display());
        std::fs::write(project.join("main.tex"), &doc).unwrap();
        let req = Request { root: Some(&project), file: Some("main.tex"), content: &doc, overlays: &[] };
        compile_job(&|p| crate::env::command(p), &exe, &dir.path().join("cache"), &req, &AtomicBool::new(false), &no_progress).unwrap();
        assert!(!marker.exists());
    }

    #[test]
    fn a_cancelled_compile_is_killed() {
        let Some(exe) = tectonic() else { return eprintln!("skipped: needs Tectonic with a cached format") };
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(&project).unwrap();
        let doc = "\\def\\spin{\\spin}\\spin\n";
        std::fs::write(project.join("main.tex"), doc).unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            flag.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let req = Request { root: Some(&project), file: Some("main.tex"), content: doc, overlays: &[] };
        assert_eq!(compile_job(&|p| crate::env::command(p), &exe, &dir.path().join("cache"), &req, &cancel, &no_progress).err(), Some("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_failed_compile_never_returns_an_older_pdf() {
        let Some(exe) = tectonic() else { return eprintln!("skipped: needs Tectonic with a cached format") };
        let dir = tempfile::tempdir().unwrap();
        let (project, cache) = (dir.path().join("proj"), dir.path().join("cache"));
        std::fs::create_dir_all(&project).unwrap();
        let good = format!("\\immediate\\write16{{GOOD}}\n{END}");
        std::fs::write(project.join("main.tex"), &good).unwrap();
        let req = Request { root: Some(&project), file: Some("main.tex"), content: &good, overlays: &[] };
        assert!(compile_job(&|p| crate::env::command(p), &exe, &cache, &req, &AtomicBool::new(false), &no_progress).unwrap().pdf.is_some());
        let broken = "\\csname @@end\\endcsname\\end\n"; // no page, so no new PDF
        let req = Request { root: Some(&project), file: Some("main.tex"), content: broken, overlays: &[] };
        let r = compile_job(&|p| crate::env::command(p), &exe, &cache, &req, &AtomicBool::new(false), &no_progress).unwrap();
        assert!(r.pdf.is_none() && r.sync.is_empty() && !r.log.contains("GOOD"), "stale output: {}", r.log);
    }

    #[test]
    fn nothing_stays_behind_after_a_compile_or_a_failed_overlay() {
        let Some(exe) = tectonic() else { return eprintln!("skipped: needs Tectonic with a cached format") };
        let dir = tempfile::tempdir().unwrap();
        let (project, cache) = (dir.path().join("proj"), dir.path().join("cache"));
        std::fs::create_dir_all(&project).unwrap();
        let doc = format!("{END}");
        std::fs::write(project.join("main.tex"), &doc).unwrap();
        // The second needs the first to be a folder, so the list fails halfway.
        let overlays = [Overlay { rel: "a.tex".into(), text: "SECRET-UNSAVED".into() }, Overlay { rel: "a.tex/b.tex".into(), text: "x".into() }];
        let req = Request { root: Some(&project), file: Some("main.tex"), content: &doc, overlays: &overlays };
        assert_eq!(compile_job(&|p| crate::env::command(p), &exe, &cache, &req, &AtomicBool::new(false), &no_progress).err(), Some("compile_failed"));
        let jobs = cache.join("latex/guest-jobs");
        assert_eq!(std::fs::read_dir(&jobs).unwrap().count(), 0, "overlays stayed behind");
        let req = Request { root: Some(&project), file: Some("main.tex"), content: &doc, overlays: &[] };
        compile_job(&|p| crate::env::command(p), &exe, &cache, &req, &AtomicBool::new(false), &no_progress).unwrap();
        assert_eq!(std::fs::read_dir(&jobs).unwrap().count(), 0);
    }

    #[test]
    fn two_unsaved_tabs_never_share_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (JobDir::new(dir.path()).unwrap(), JobDir::new(dir.path()).unwrap());
        assert_ne!(a.0, b.0);
        let path = a.0.clone();
        drop(a);
        assert!(!path.exists() && b.0.exists());
    }

    #[test]
    fn windows_paths_are_scrubbed_with_either_slash() {
        let dirs = || vec![("C:\\Users\\me\\proj".to_string(), "."), ("C:\\Users\\me".to_string(), "~")];
        let log = "(C:/Users/me/proj/main.tex) (C:\\Users\\me\\proj\\ch.tex) C:/Users/me/x.sty C:/Users/me/proj";
        assert_eq!(scrub_dirs(log, dirs()), "(main.tex) (ch.tex) ~/x.sty .");
        let wrapped = "(C:/Users/m\ne/proj/main.tex)";
        assert_eq!(scrub_dirs(wrapped, dirs()), "(main.tex)");
        // Not a folder of the host's: stays.
        assert_eq!(scrub_dirs("D:/Users/me/a.tex C:/Users/meta", dirs()), "D:/Users/me/a.tex ~ta");
    }

    fn answer(pdf: usize, sync: usize) -> GuestCompile {
        let boxes = (0..sync).map(|_| serde_json::from_value::<SyncBoxForTest>(serde_json::json!({})).unwrap().0).collect();
        GuestCompile { ok: true, pdf: (pdf > 0).then(|| "x".repeat(pdf)), diagnostics: vec![], log: "l".repeat(1000), sync: boxes, millis: 1 }
    }
    struct SyncBoxForTest(SyncBox);
    impl<'de> Deserialize<'de> for SyncBoxForTest {
        fn deserialize<D: serde::Deserializer<'de>>(_: D) -> Result<Self, D::Error> {
            Ok(SyncBoxForTest(SyncBox::for_test("chapters/one.tex")))
        }
    }

    #[test]
    fn an_answer_fits_the_limit_or_says_why_not() {
        let mut r = answer(1000, 2000);
        let full = serde_json::to_vec(&r).unwrap().len();
        let limit = full / 2;
        fit_response(&mut r, limit).unwrap();
        assert!(serde_json::to_vec(&r).unwrap().len() <= limit);
        assert!(!r.sync.is_empty() && r.pdf.is_some(), "only as much SyncTeX as needed goes");
        let mut r = answer(5000, 10);
        assert_eq!(fit_response(&mut r, 1000), Err("pdf_too_large"));
    }

    #[test]
    fn a_cancel_before_the_job_registers_is_not_lost() {
        let mut j = Jobs::default();
        j.cancel("early");
        assert_eq!(j.claim("early").err(), Some("cancelled"));
        assert!(j.active.is_none(), "a cancelled job takes no slot");
        let flag = j.claim("early").unwrap(); // once only
        assert!(!flag.load(Ordering::SeqCst));
        assert_eq!(j.claim("other").err(), Some("busy"));
        j.cancel("early");
        assert!(flag.load(Ordering::SeqCst));
        for i in 0..200 {
            j.cancel(&format!("x{i}"));
        }
        assert!(j.early.len() <= MAX_EARLY_CANCELS);
    }

    #[test]
    fn images_are_checked_by_content_and_place() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("proj");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let png = b"\x89PNG\r\n\x1a\nrest";
        std::fs::write(project.join("a.png"), png).unwrap();
        std::fs::write(project.join("fake.png"), "<html><script>alert(1)</script>").unwrap();
        std::fs::write(project.join("b.svg"), "<?xml version='1.0'?>\n<!-- c -->\n<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
        std::fs::write(project.join("big.svg"), format!("<svg>{}</svg>", " ".repeat(MAX_SVG as usize))).unwrap();
        std::fs::write(project.join(".git/c.png"), png).unwrap();
        std::fs::write(dir.path().join("out.png"), png).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("out.png"), project.join("link.png")).unwrap();
        std::fs::write(project.join("big.png"), vec![0u8; MAX_IMAGE as usize + 1]).unwrap();
        assert_eq!(read_image(&project, "a.png").unwrap().mime, "image/png");
        assert_eq!(read_image(&project, "b.svg").unwrap().mime, "image/svg+xml");
        let code = |rel: &str| read_image(&project, rel).err().unwrap();
        assert_eq!(code("fake.png"), "asset_unsupported");
        assert_eq!(code("big.svg"), "asset_unsupported");
        assert_eq!(code("big.png"), "too_large");
        for bad in ["../out.png", "/etc/passwd", ".git/c.png", "a/../a.png"] {
            assert_eq!(code(bad), "asset_refused", "{bad}");
        }
        #[cfg(unix)]
        assert_eq!(code("link.png"), "asset_refused");
    }
}
