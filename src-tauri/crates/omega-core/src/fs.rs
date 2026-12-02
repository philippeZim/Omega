//! File operations shared by Omega and omega-agent, so local and remote folders behave the same.
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// File errors the frontend shows translated (`src/lib/fsError.ts`) are sent as a stable code
/// `fs:<code>`; any other error stays the OS message.
pub fn io_err(e: std::io::Error) -> String {
    use std::io::ErrorKind::*;
    let code = match e.kind() {
        NotFound => "not_found",
        PermissionDenied => "permission_denied",
        AlreadyExists => "exists",
        IsADirectory => "is_dir",
        NotADirectory => "not_dir",
        DirectoryNotEmpty => "not_empty",
        _ => return e.to_string(),
    };
    format!("fs:{code}")
}

/// Normalises a path for the frontend: on Windows without the `\\?\` prefix and with "/" separators.
pub fn norm(p: impl AsRef<Path>) -> String {
    let s = p.as_ref().to_string_lossy().to_string();
    if cfg!(windows) {
        s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/")
    } else {
        s
    }
}


/// Refuses to create `target` when its path lies inside the open project `root` but its folder
/// resolves (through a symlinked folder) to somewhere outside it. Paths outside the project (Save As
/// elsewhere) and saving existing files stay allowed.
pub fn check_new_entry(root: Option<&Path>, target: &Path) -> Result<(), String> {
    match root {
        Some(root) => check_new_entry_in(root, target),
        None => Ok(()),
    }
}

pub fn check_new_entry_in(root: &Path, target: &Path) -> Result<(), String> {
    if !target.starts_with(root) {
        return Ok(());
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    // Missing folders in between get created, so the nearest existing one decides.
    let mut dir = target.parent();
    while let Some(d) = dir {
        if let Ok(c) = d.canonicalize() {
            return if c.starts_with(&root) { Ok(()) } else { Err("fs:outside_project".into()) };
        }
        dir = d.parent();
    }
    Ok(())
}

pub const HIDDEN: &[&str] = &[".git", "node_modules", "target", "__pycache__", ".venv", ".idea"];

pub fn list_dir(path: &str) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = fs::read_dir(path)
        .map_err(io_err)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if HIDDEN.contains(&name.as_str()) {
                return None;
            }
            let ft = e.file_type().ok()?;
            // `file_type` does not follow symlinks; a link to a directory is listed as a folder.
            // Broken links fall back to being shown as files.
            let is_dir = ft.is_dir() || (ft.is_symlink() && fs::metadata(e.path()).map(|m| m.is_dir()).unwrap_or(false));
            Some(Entry { name, path: norm(e.path()), is_dir })
        })
        .collect();
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(out)
}

/// Largest file read whole into memory. Above it a file only opens as a read-only head (#174).
pub const MAX_TEXT_FILE: u64 = 8 * 1024 * 1024;
/// Largest file that can still be opened whole, editable, with reduced features, after a warning.
pub const MAX_LARGE_FILE: u64 = 64 * 1024 * 1024;
/// How much of a too large file the read-only view shows.
pub const HEAD_BYTES: u64 = 1024 * 1024;

pub fn open_for_read(path: &str) -> Result<fs::File, String> {
    // Windows reports opening a folder as "access denied".
    let file = fs::File::open(path).map_err(|e| if Path::new(path).is_dir() { "fs:is_dir".to_string() } else { io_err(e) })?;
    if file.metadata().is_ok_and(|m| m.is_dir()) {
        return Err("fs:is_dir".into());
    }
    Ok(file)
}

/// The whole file, or `fs:too_large` above `max` bytes. The read is bounded as well as the size
/// check, because a file can grow in between and devices report no size.
pub fn read_limited(path: &str, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let file = open_for_read(path)?;
    if file.metadata().is_ok_and(|m| m.len() > max) {
        return Err("fs:too_large".into());
    }
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes).map_err(io_err)?;
    if bytes.len() as u64 > max {
        return Err("fs:too_large".into());
    }
    Ok(bytes)
}

pub fn read_file(path: &str) -> Result<String, String> {
    let bytes = read_limited(path, MAX_TEXT_FILE)?;
    String::from_utf8(bytes).map_err(|_| "fs:not_utf8".into())
}

/// A whole file for the large-file tier: regular, valid UTF-8 text without NUL bytes, and at most
/// `MAX_LARGE_FILE` bytes also if it grows while being read.
pub fn read_large(path: &str) -> Result<Vec<u8>, String> {
    // Checked before opening, because opening a FIFO would block.
    let meta = fs::metadata(path).map_err(io_err)?;
    if meta.is_dir() {
        return Err("fs:is_dir".into());
    }
    if !meta.is_file() {
        return Err("fs:not_utf8".into());
    }
    let bytes = read_limited(path, MAX_LARGE_FILE)?;
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return Err("fs:not_utf8".into());
    }
    Ok(bytes)
}


/// Largest image or PDF a viewer tab loads.
pub const MAX_VIEW_FILE: u64 = MAX_LARGE_FILE;

/// A whole regular file for a viewer tab, at most `max` bytes also if it grows while being read.
pub fn read_view(path: &str, max: u64) -> Result<Vec<u8>, String> {
    // Checked before opening, because opening a FIFO would block.
    let meta = fs::metadata(path).map_err(io_err)?;
    if meta.is_dir() {
        return Err("fs:is_dir".into());
    }
    if !meta.is_file() {
        return Err("fs:not_file".into());
    }
    read_limited(path, max)
}


/// Largest piece of a PDF one `read_file_range` returns.
pub const MAX_RANGE_READ: u64 = 4 * 1024 * 1024;

pub fn modified_ms(m: &fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as u64)
}

/// `len` bytes from `offset` of a regular file; less at its end. `fs:changed` if the open file no
/// longer has the size and time the document was opened with, so two versions never mix.
pub fn read_range(path: &str, offset: u64, len: u64, max: u64, size: u64, modified: u64) -> Result<Vec<u8>, String> {
    use std::io::{Read, Seek, SeekFrom};
    if len > max {
        return Err("fs:too_large".into());
    }
    // Checked before opening, because opening a FIFO would block.
    let meta = fs::metadata(path).map_err(io_err)?;
    if meta.is_dir() {
        return Err("fs:is_dir".into());
    }
    if !meta.is_file() {
        return Err("fs:not_file".into());
    }
    let file = open_for_read(path)?;
    let same = || file.metadata().is_ok_and(|m| m.is_file() && m.len() == size && modified_ms(&m) == modified);
    if !same() {
        return Err("fs:changed".into());
    }
    let mut reader = &file;
    reader.seek(SeekFrom::Start(offset)).map_err(io_err)?;
    let mut bytes = Vec::with_capacity(len as usize);
    reader.take(len).read_to_end(&mut bytes).map_err(io_err)?;
    // A write during the read would leave a mix in `bytes`.
    if !same() {
        return Err("fs:changed".into());
    }
    Ok(bytes)
}


#[derive(Serialize, Deserialize)]
pub struct FileInfo {
    pub size: u64,
    /// `read_file` refuses it.
    pub too_large: bool,
    /// Even `read_file_large` refuses it: only the read-only start can be shown.
    pub preview: bool,
    /// Last change in ms since the epoch (0 if unknown).
    pub modified: u64,
}

/// Size of a file and which tier it falls into.
pub fn file_info(path: &str) -> Result<FileInfo, String> {
    let m = fs::metadata(path).map_err(io_err)?;
    let modified = modified_ms(&m);
    Ok(FileInfo { size: m.len(), too_large: m.is_file() && m.len() > MAX_TEXT_FILE, preview: m.is_file() && m.len() > MAX_LARGE_FILE, modified })
}

#[derive(Serialize, Deserialize)]
pub struct FileHead {
    pub text: String,
    pub size: u64,
}

/// The start of a regular file as text. Binary content stays `fs:not_utf8`, like in `read_file`.
pub fn read_file_head(path: &str) -> Result<FileHead, String> {
    read_head(path, HEAD_BYTES)
}

pub fn read_head(path: &str, max: u64) -> Result<FileHead, String> {
    use std::io::Read;
    let file = open_for_read(path)?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file() {
        return Err("fs:not_utf8".into());
    }
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).map_err(io_err)?;
    // The cut can fall inside a character; anything else that isn't UTF-8 is binary.
    if let Err(e) = std::str::from_utf8(&bytes) {
        if e.error_len().is_some() {
            return Err("fs:not_utf8".into());
        }
        bytes.truncate(e.valid_up_to());
    }
    if bytes.contains(&0) {
        return Err("fs:not_utf8".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "fs:not_utf8".to_string())?;
    Ok(FileHead { text, size: meta.len() })
}

pub fn write_file(path: &str, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = Path::new(path).parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    fs::write(path, content).map_err(io_err)
}

/// Creates a new empty file. Fails instead of truncating if the file already exists.

pub fn create_file_in(root: Option<&Path>, path: &str) -> Result<(), String> {
    check_new_entry(root, Path::new(&path))?;
    if let Some(parent) = Path::new(&path).parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    match fs::OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// Writes binary data sent as base64 (e.g. screenshots from the report dialog).
pub fn write_file_base64(path: &str, data: &str) -> Result<(), String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(err)?;
    write_file(path, &bytes)
}


pub fn create_dir_in(root: Option<&Path>, path: &str) -> Result<(), String> {
    check_new_entry(root, Path::new(&path))?;
    fs::create_dir_all(&path).map_err(io_err)
}


pub fn rename_in(root: Option<&Path>, from: &str, to: &str) -> Result<(), String> {
    // symlink_metadata also sees a dangling link, which exists() would report as missing (#98).
    if fs::symlink_metadata(&to).is_ok() {
        return Err("fs:exists".into());
    }
    check_new_entry(root, Path::new(&to))?;
    fs::rename(&from, &to).map_err(io_err)
}

/// A free path for `name` in `dir`: the name itself, else "stem (2).ext", "stem (3).ext" … (#299).
pub fn free_target(dir: &Path, name: &str, is_dir: bool) -> PathBuf {
    let first = dir.join(name);
    if fs::symlink_metadata(&first).is_err() {
        return first;
    }
    // Folders and dotfiles (".env") keep their whole name in front of the number.
    let (stem, ext) = match name.rfind('.') {
        Some(i) if !is_dir && i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| fs::symlink_metadata(p).is_err())
        .unwrap()
}

/// Copies a file, folder (recursively) or symlink (as a link) from `from` to the new path `to`.
pub fn copy_entry(from: &Path, to: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        return std::os::unix::fs::symlink(fs::read_link(from)?, to);
        #[cfg(not(unix))]
        return fs::copy(from, to).map(|_| ());
    }
    if meta.is_dir() {
        fs::create_dir(to)?;
        for e in fs::read_dir(from)? {
            let e = e?;
            copy_entry(&e.path(), &to.join(e.file_name()))?;
        }
        return Ok(());
    }
    fs::copy(from, to).map(|_| ())
}

pub fn copy_into_in(root: Option<&Path>, sources: Vec<String>, dir: &str) -> Result<Vec<String>, String> {
    let dir = PathBuf::from(dir);
    if !dir.is_dir() {
        return Err("fs:not_dir".into());
    }
    let real_dir = dir.canonicalize().map_err(io_err)?;
    let mut out = Vec::new();
    for src in sources {
        let from = PathBuf::from(&src);
        let meta = fs::symlink_metadata(&from).map_err(io_err)?;
        let Some(name) = from.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
        // A folder can't be copied into itself or one of its subfolders.
        if meta.is_dir() && from.canonicalize().is_ok_and(|f| real_dir.starts_with(f)) {
            return Err("fs:into_itself".into());
        }
        let to = free_target(&dir, &name, meta.is_dir());
        check_new_entry(root, &to)?;
        copy_entry(&from, &to).map_err(io_err)?;
        out.push(norm(&to));
    }
    Ok(out)
}


/// Writes base64 bytes as a new file `name` in `dir` (a free name if taken); returns its path.
pub fn create_file_bytes_in(root: Option<&Path>, dir: &str, name: &str, bytes: &[u8]) -> Result<String, String> {
    let to = free_target(Path::new(dir), name, false);
    check_new_entry(root, &to)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&to)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .map_err(io_err)?;
    Ok(norm(&to))
}

pub fn delete_path(path: &str) -> Result<(), String> {
    let p = PathBuf::from(path);
    if p.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }.map_err(io_err)
}

pub fn path_exists(path: &str) -> bool {
    Path::new(path).exists()
}



/// The walk behind `list_files`, stopping after `cap` files. The result is always sorted.
pub fn collect_files(root: &str, cap: usize) -> Vec<String> {
    walk_files(root, cap, &|_, _| true, &|| false, None).unwrap_or_default().0
}

/// The same walk for a Code Together guest: symlinked folders aren't entered (what they point to
/// inside the project is listed under its real path), a symlinked file only counts if `keep` allows
/// it. `None` if `stop` ended the walk. The flag says whether the cap or `deadline` left files out.
pub fn collect_guest_files(root: &str, cap: usize, keep: &dyn Fn(&Path) -> bool, stop: &dyn Fn() -> bool, deadline: std::time::Instant) -> Option<(Vec<String>, bool)> {
    let (mut files, late) = walk_files(root, cap.saturating_add(1), &|path, is_dir| !is_dir && keep(path), stop, Some(deadline))?;
    let truncated = late && files.len() <= cap || files.len() > cap;
    files.truncate(cap);
    Some((files, truncated))
}

/// `keep_link(path, is_dir)` decides whether a symlink is followed or listed.
pub fn walk_files(root: &str, cap: usize, keep_link: &dyn Fn(&Path, bool) -> bool, stop: &dyn Fn() -> bool, deadline: Option<std::time::Instant>) -> Option<(Vec<String>, bool)> {
    const SKIP: &[&str] = &[".git", "node_modules", "target", "__pycache__", ".venv", "venv", ".idea", "build", "dist", ".gradle", ".mypy_cache", ".pytest_cache", ".cache"];
    let base = PathBuf::from(root);
    let mut out = Vec::new();
    // Symlinks are followed, but every real directory is visited only once (tracked by its
    // canonical path), so loops and webs of links can't make the walk explode. Entries are
    // walked in sorted order, and symlinked folders are deferred until all real folders are
    // done, so a folder inside the root appears under its real path and links only add what
    // isn't reachable otherwise. Only symlinks are canonicalized: a real directory's canonical path is
    // its parent's plus its name. If canonicalizing fails (RAM disks, network or shared
    // folders), the raw path stands in.
    let base_canon = base.canonicalize().unwrap_or_else(|_| base.clone());
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![(base.clone(), base_canon)];
    let mut deferred = std::collections::VecDeque::new();
    let mut capped = false;
    'walk: loop {
        if stop() {
            return None;
        }
        if deadline.is_some_and(|d| std::time::Instant::now() > d) {
            capped = true;
            break;
        }
        let Some((dir, canon)) = stack.pop().or_else(|| deferred.pop_front()) else { break };
        if !visited.insert(canon.clone()) {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        let (mut subdirs, mut links) = (Vec::new(), Vec::new());
        for e in entries {
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(mut ft) = e.file_type() else { continue };
            let link = ft.is_symlink();
            if link {
                // Broken links are skipped.
                let Ok(m) = fs::metadata(e.path()) else { continue };
                ft = m.file_type();
                if !keep_link(&e.path(), ft.is_dir()) {
                    continue;
                }
            }
            if ft.is_dir() {
                if !SKIP.contains(&name.as_str()) && !(name.starts_with('.') && name != ".github") {
                    let c = if link { e.path().canonicalize().unwrap_or_else(|_| e.path()) } else { canon.join(e.file_name()) };
                    if !visited.contains(&c) {
                        if link { links.push((e.path(), c)) } else { subdirs.push((e.path(), c)) }
                    }
                }
            } else if ft.is_file() {
                if let Ok(rel) = e.path().strip_prefix(&base) {
                    out.push(norm(rel));
                }
                if out.len() >= cap {
                    // Stop the walk, but still sort what was collected.
                    break 'walk;
                }
            }
        }
        stack.extend(subdirs.into_iter().rev());
        deferred.extend(links);
    }
    out.sort();
    Some((out, capped))
}


/// Whether a changed path sits in a skipped folder inside the project. Folders above the project
/// don't count: a project in `~/target/app` still gets live updates.
pub fn hidden_below(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).unwrap_or(path).components().any(|c| HIDDEN.contains(&c.as_os_str().to_string_lossy().as_ref()))
}


/// Watches a folder recursively. If a folder behind a symlink can't be read (`etc -> /etc` with an
/// unreadable `sudoers.d`), the whole watch would fail: then it watches without following links.
pub fn watch_tree<F>(path: &Path, handler: F) -> Result<notify::RecommendedWatcher, String>
where
    F: FnMut(notify::Result<notify::Event>) + Send + Clone + 'static,
{
    use notify::{Config, RecursiveMode, Watcher};
    let mut w = notify::RecommendedWatcher::new(handler.clone(), Config::default()).map_err(err)?;
    if w.watch(path, RecursiveMode::Recursive).is_ok() {
        return Ok(w);
    }
    drop(w);
    let mut w = notify::RecommendedWatcher::new(handler, Config::default().with_follow_symlinks(false)).map_err(err)?;
    w.watch(path, RecursiveMode::Recursive).map_err(err)?;
    Ok(w)
}

#[cfg(all(test, target_os = "linux"))]
mod watch_tests {
    use super::*;

    #[test]
    fn a_linked_folder_that_cant_be_read_doesnt_stop_the_watch() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let proj = t.path().join("proj");
        let locked = t.path().join("outside/locked");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        std::os::unix::fs::symlink(t.path().join("outside"), proj.join("link")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let w = watch_tree(&proj, move |e: notify::Result<notify::Event>| {
            if let Ok(e) = e {
                let _ = tx.send(e.paths);
            }
        });
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let _w = w.expect("watching works without following the link");
        fs::write(proj.join("new.txt"), "x").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut seen = false;
        while !seen && std::time::Instant::now() < deadline {
            if let Ok(paths) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
                seen = paths.iter().any(|p| p.ends_with("new.txt"));
            }
        }
        assert!(seen, "no event for the new file");
    }
}
