//! LaTeX and images for Code Together guests, done by the host: a shared document compiled in a
//! separate build dir with the guests' live text overlaid, project images for their previews.
//! Shared by Omega and omega-agent, so a host's project on an SSH server is served there (#316).
use crate::guest::{guest_path_ok, is_git_name};
use crate::latex::{canonical, find_root, magic_root, prepare_build, run_and_collect, run_with_progress, Diagnostic, Progress, RunGuard, SyncBox, OVERLAYS};
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

fn home_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Largest image a guest can fetch.
pub const MAX_IMAGE: u64 = 8 * 1024 * 1024;

/// SVG is text that a browser parses, so it gets a tighter cap.
pub const MAX_SVG: u64 = 1024 * 1024;

#[derive(Serialize, Deserialize, Debug)]
pub struct GuestImage {
    pub mime: String,
    pub data: String,
}

/// The image type by its content (never the file name). SVG is only ever shown through `<img>` with
/// a `data:` URL on the guest, where scripts and external loads don't run.
pub fn sniff_image(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if b.len() > 12 && b.starts_with(b"RIFF") && &b[8..12] == b"WEBP" {
        Some("image/webp")
    } else if b.len() > 12 && &b[4..8] == b"ftyp" && (&b[8..12] == b"avif" || &b[8..12] == b"avis") {
        Some("image/avif")
    } else if b.starts_with(b"BM") {
        Some("image/bmp")
    } else if is_svg(b) {
        Some("image/svg+xml")
    } else {
        None
    }
}

/// Whether the text starts (after a BOM, XML prolog, comments, doctype) with an `<svg` element.
pub fn is_svg(b: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(&b[..b.len().min(MAX_SVG as usize + 1)]) else { return false };
    if b.len() as u64 > MAX_SVG {
        return false;
    }
    let mut s = text.trim_start_matches('\u{feff}').trim_start();
    loop {
        let end = if s.starts_with("<?") {
            s.find("?>").map(|i| i + 2)
        } else if s.starts_with("<!--") {
            s.find("-->").map(|i| i + 3)
        } else if s.starts_with("<!DOCTYPE") || s.starts_with("<!doctype") {
            s.find('>').map(|i| i + 1)
        } else {
            break;
        };
        let Some(end) = end else { return false };
        s = s[end..].trim_start();
    }
    s.strip_prefix("<svg").is_some_and(|r| r.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/'))
}

/// A relative path of plain names: nothing absolute, no `.`/`..`, no git folder, no backslash.
pub fn safe_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\0')
        && !rel.contains('\\')
        && Path::new(rel).components().all(|c| matches!(c, Component::Normal(n) if !is_git_name(&n.to_string_lossy())))
        && !rel.split('/').any(|s| s.is_empty() || s == "." || s == "..")
}

/// Opens a regular file without following a final symlink, and checks where it really is.
pub fn open_inside(path: &Path, real_root: &Path) -> Option<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK); // a FIFO must not hang the host
    }
    let file = o.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    #[cfg(target_os = "linux")]
    let real = {
        use std::os::fd::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?
    };
    #[cfg(not(target_os = "linux"))]
    let real = path.canonicalize().ok()?;
    let rel = real.strip_prefix(real_root).ok()?;
    rel.components().all(|c| !is_git_name(&c.as_os_str().to_string_lossy())).then_some(file)
}

pub fn read_image(root: &Path, rel: &str) -> Result<GuestImage, &'static str> {
    if !safe_rel(rel) {
        return Err("asset_refused");
    }
    let path = root.join(rel);
    if !guest_path_ok(root, &path) {
        return Err("asset_refused");
    }
    let real_root = root.canonicalize().map_err(|_| "asset_refused")?;
    let file = open_inside(&path, &real_root).ok_or("asset_missing")?;
    let mut bytes = Vec::new();
    file.take(MAX_IMAGE + 1).read_to_end(&mut bytes).map_err(|_| "asset_missing")?;
    if bytes.len() as u64 > MAX_IMAGE {
        return Err("too_large");
    }
    let mime = sniff_image(&bytes).ok_or("asset_unsupported")?;
    Ok(GuestImage { mime: mime.to_string(), data: base64::engine::general_purpose::STANDARD.encode(&bytes) })
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Overlay {
    pub rel: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct GuestCompile {
    pub ok: bool,
    /// The PDF, base64.
    pub pdf: Option<String>,
    /// `file` is relative to the project, "" for anything else.
    pub diagnostics: Vec<Diagnostic>,
    pub log: String,
    pub sync: Vec<SyncBox>,
    pub millis: u128,
}

pub const MAX_TEXT: usize = 16 * 1024 * 1024;

/// The PDF, before base64.
pub const MAX_PDF: u64 = 16 * 1024 * 1024;

/// The whole answer as JSON, below the RPC limit (24 MB) with room for its envelope.
pub const MAX_RESPONSE: usize = 23 * 1024 * 1024;

pub const MAX_SYNC: usize = 40_000;

pub const MAX_DIAGNOSTICS: usize = 500;

pub const MAX_MESSAGE: usize = 2000;

/// A job folder older than this was left by a crash.
pub const STALE_JOB: Duration = Duration::from_secs(3600);

pub const MAX_LOG: usize = 256 * 1024;

pub const MAX_OUTPUT: usize = 4 * 1024 * 1024;

pub const MAX_TIME: Duration = Duration::from_secs(170);

pub fn is_tex(p: &Path) -> bool {
    p.extension().is_some_and(|e| ["tex", "ltx", "latex"].contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// Resolves `.` and `..` without touching the disk.
pub fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The document to compile. An explicit `!TEX root` that leaves the project is refused; a guess
/// that leaves it falls back to the file itself.
pub fn guest_root(project: &Path, rel: &str, content: &str) -> Result<PathBuf, &'static str> {
    let file = project.join(rel);
    if !safe_rel(rel) || !guest_path_ok(project, &file) {
        return Err("path_refused");
    }
    let usable = |p: &Path| p.strip_prefix(project).ok().and_then(|r| r.to_str()).is_some_and(safe_rel) && guest_path_ok(project, p) && p.is_file();
    let root = match magic_root(&file, content) {
        Some(magic) => {
            let magic = lexical(&magic);
            if magic != file && !usable(&magic) {
                return Err("root_outside");
            }
            magic
        }
        None => Some(lexical(&find_root(&file, content))).filter(|f| usable(f)).unwrap_or(file),
    };
    if is_tex(&root) { Ok(root) } else { Err("no_root") }
}

/// Puts the other shared files' current text into the build dir, where TeX finds it before the
/// project's copy. Only files at or below the root's folder can be shadowed this way.
pub fn write_overlays(build: &Path, project: &Path, root_dir: &Path, overlays: &[Overlay]) -> Result<(), &'static str> {
    let mut listed = std::fs::read_to_string(build.join(OVERLAYS)).unwrap_or_default();
    let mut total = 0;
    for o in overlays {
        let abs = project.join(&o.rel);
        if !safe_rel(&o.rel) || !guest_path_ok(project, &abs) {
            continue;
        }
        let Ok(rel) = abs.strip_prefix(root_dir) else { continue };
        total += o.text.len();
        if total > MAX_TEXT {
            return Err("project_too_large");
        }
        let dest = build.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "compile_failed")?;
        }
        std::fs::write(&dest, &o.text).map_err(|_| "compile_failed")?;
        listed.push_str(&format!("{}\n", rel.to_string_lossy()));
    }
    std::fs::write(build.join(OVERLAYS), listed).map_err(|_| "compile_failed")
}

/// Replaces `needle`, also where TeX wrapped it across lines in its log (the line break is kept out).
pub fn replace_wrapped(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let (bytes, want) = (text.as_bytes(), needle.as_bytes());
    let mut out = String::with_capacity(text.len());
    let (mut i, mut copied) = (0, 0);
    while i < bytes.len() {
        if bytes[i] == want[0] {
            let (mut t, mut n) = (i, 0);
            while t < bytes.len() && n < want.len() {
                if bytes[t] == want[n] {
                    n += 1;
                    t += 1;
                } else if bytes[t] == b'\n' && n > 0 {
                    t += 1;
                } else {
                    break;
                }
            }
            if n == want.len() {
                out.push_str(&text[copied..i]);
                out.push_str(with);
                i = t;
                copied = t;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

/// Takes the host's own folders out of a text for a guest.
pub fn scrub(text: &str, build: &Path, project: Option<&Path>) -> String {
    let mut dirs = vec![(build.to_path_buf(), "."), (home_dir(), "~")];
    if let Some(p) = project {
        dirs.push((p.to_path_buf(), "."));
    }
    for (d, to) in dirs.clone() {
        if let Some(real) = canonical(&d) {
            dirs.push((real, to));
        }
    }
    scrub_dirs(text, dirs.iter().map(|(d, to)| (d.to_string_lossy().to_string(), *to)).collect())
}

/// Replaces each folder by its short form, as written and with the other kind of slash: TeX and
/// Tectonic report Windows paths as `C:/Users/…` as well as `C:\\Users\\…`.
pub fn scrub_dirs(text: &str, dirs: Vec<(String, &str)>) -> String {
    let mut all: Vec<(String, &str)> = Vec::new();
    for (d, to) in dirs {
        if d.len() <= 1 {
            continue;
        }
        let d = d.trim_end_matches(['/', '\\']).to_string();
        if d.contains('\\') {
            all.push((d.replace('\\', "/"), to));
        } else if d.as_bytes().get(1) == Some(&b':') {
            all.push((d.replace('/', "\\"), to));
        }
        all.push((d, to));
    }
    // Longest first: the project usually lies inside the home folder.
    all.sort_by_key(|(d, _)| std::cmp::Reverse(d.len()));
    let mut out = text.to_string();
    for (d, to) in all {
        let short = if to == "." { "" } else { "~/" };
        out = replace_wrapped(&out, &format!("{d}/"), short);
        out = replace_wrapped(&out, &format!("{d}\\"), short);
        out = replace_wrapped(&out, &d, to);
    }
    out
}

/// Keeps the JSON of an answer within `limit`: SyncTeX goes first, as it's only a convenience. A
/// PDF that doesn't fit even then is refused rather than cut.
pub fn fit_response(r: &mut GuestCompile, limit: usize) -> Result<(), &'static str> {
    let size = |r: &GuestCompile| serde_json::to_vec(r).map_or(usize::MAX, |v| v.len());
    while size(r) > limit && !r.sync.is_empty() {
        let keep = r.sync.len() / 2;
        r.sync.truncate(keep);
    }
    if size(r) <= limit {
        return Ok(());
    }
    r.log = tail(&r.log, 16 * 1024).to_string();
    r.diagnostics.truncate(50);
    if size(r) <= limit {
        Ok(())
    } else if r.pdf.is_some() {
        Err("pdf_too_large")
    } else {
        Err("output_too_large")
    }
}

pub fn cut(s: &mut String, max: usize) {
    if s.len() > max {
        let mut i = max;
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        s.truncate(i);
    }
}

/// A build folder for one compile: no output of an earlier one can be taken for this one's, and
/// guests don't share files. Removed however the compile ends.
pub struct JobDir(pub PathBuf);

impl JobDir {
    pub fn new(cache: &Path) -> Result<Self, &'static str> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = cache.join("latex").join("guest-jobs");
        std::fs::create_dir_all(&parent).map_err(|_| "compile_failed")?;
        // What a crash left behind. Not everything: another instance may be compiling.
        for e in std::fs::read_dir(&parent).into_iter().flatten().flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > STALE_JOB);
            if old {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = parent.join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst)));
        std::fs::create_dir(&dir).map_err(|_| "compile_failed")?;
        Ok(JobDir(dir))
    }
}

impl Drop for JobDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn tail(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = s.len() - max;
    while !s.is_char_boundary(i) {
        i += 1;
    }
    &s[i..]
}

/// An absolute path from the compile as a project-relative one; "" if it isn't a project file.
pub fn to_project(f: &str, project: Option<&Path>) -> String {
    let Some(project) = project else { return String::new() };
    // `canonical` drops the `\\?\` prefix, so a path that has it would never match.
    let plain = if cfg!(windows) { f.strip_prefix(r"\\?\").filter(|r| !r.starts_with("UNC\\")).unwrap_or(f) } else { f };
    let p = Path::new(plain);
    let real = canonical(project);
    let rel = p.strip_prefix(project).ok().or_else(|| real.as_deref().and_then(|r| p.strip_prefix(r).ok()));
    // Project paths use "/"; on Windows "\" is only the separator here, and safe_rel refuses it.
    match rel.and_then(|r| r.to_str()).map(|r| if cfg!(windows) { r.replace('\\', "/") } else { r.to_string() }) {
        Some(r) if safe_rel(&r) && guest_path_ok(project, p) && p.is_file() => r,
        _ => String::new(),
    }
}

pub struct Request<'a> {
    pub root: Option<&'a Path>,
    pub file: Option<&'a str>,
    pub content: &'a str,
    pub overlays: &'a [Overlay],
}

pub fn compile_job(mk: &dyn Fn(&Path) -> std::process::Command, tectonic: &Path, cache: &Path, req: &Request, cancel: &AtomicBool, emit: &(dyn Fn(Progress) + Sync)) -> Result<GuestCompile, &'static str> {
    let started = Instant::now();
    if req.content.len() > MAX_TEXT {
        return Err("project_too_large");
    }
    let target = match (req.root, req.file) {
        (Some(project), Some(file)) => Some((project, project.join(file), guest_root(project, file, req.content)?)),
        (None, None) => None,
        _ => return Err("path_refused"),
    };
    // Its own folder: a host compile of the same document may be running.
    let job = JobDir::new(cache)?;
    let build = job.0.clone();
    let (root_dir, root_name) = match &target {
        Some((project, file, root)) => {
            let dir = root.parent().ok_or("root_outside")?.to_path_buf();
            let name = prepare_build(&build, root, &dir, file, req.content).map_err(|_| "compile_failed")?;
            write_overlays(&build, project, &dir, req.overlays)?;
            (dir, name)
        }
        None => {
            // An unsaved tab has no folder: it sees nothing of the host's.
            std::fs::write(build.join("main.tex"), req.content).map_err(|_| "compile_failed")?;
            (build.clone(), "main.tex".to_string())
        }
    };
    if cancel.load(Ordering::SeqCst) {
        return Err("cancelled");
    }
    let guard = RunGuard { cancel, deadline: started + MAX_TIME, max_output: MAX_OUTPUT };
    let mut run = |c: std::process::Command, _cached: bool| run_with_progress(c, emit, Some(&guard));
    let result = run_and_collect(mk, tectonic, &build, &root_dir, &root_name, started, &mut run);
    if cancel.load(Ordering::SeqCst) {
        return Err("cancelled");
    }
    if Instant::now() > guard.deadline {
        return Err("compile_timeout");
    }
    let r = result.map_err(|_| "compile_failed")?;
    let project = req.root;
    let pdf = match &r.pdf {
        Some(p) if r.ok || !r.sync.is_empty() => {
            let file = std::fs::File::open(p).map_err(|_| "compile_failed")?;
            let mut bytes = Vec::new();
            file.take(MAX_PDF + 1).read_to_end(&mut bytes).map_err(|_| "compile_failed")?;
            if bytes.len() as u64 > MAX_PDF {
                return Err("pdf_too_large");
            }
            Some(base64::engine::general_purpose::STANDARD.encode(bytes))
        }
        _ => None,
    };
    let mut diagnostics = r.diagnostics;
    // Errors first: they're what the panel can't do without.
    diagnostics.sort_by_key(|d| d.severity != "error");
    diagnostics.truncate(MAX_DIAGNOSTICS);
    for d in &mut diagnostics {
        d.file = to_project(&d.file, project);
        d.message = scrub(&d.message, &build, project);
        cut(&mut d.message, MAX_MESSAGE);
    }
    let mut sync = r.sync;
    sync.truncate(MAX_SYNC);
    let mut known = std::collections::HashMap::new();
    for b in &mut sync {
        let mapped = known.entry(std::mem::take(&mut b.file)).or_insert_with_key(|f| to_project(f, project));
        b.file = mapped.clone();
    }
    // A bit more than is kept, so a path cut off by the tail is scrubbed first.
    let log = scrub(tail(&r.log, MAX_LOG + 8192), &build, project);
    let mut answer = GuestCompile { ok: r.ok, pdf, diagnostics, log: tail(&log, MAX_LOG).to_string(), sync, millis: r.millis };
    fit_response(&mut answer, MAX_RESPONSE)?;
    Ok(answer)
}
