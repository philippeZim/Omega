//! What a Code Together host does for its guests on the project's files: the path checks (no
//! escapes through symlinks, nothing in `.git`, the hooks locked) and the guests' searches, reads
//! and writes. Shared by Omega and omega-agent, so a project on an SSH server is guarded by the
//! same rules, run on that server (#316).
use crate::search::{build_mask, candidates, match_text, read_bounded, read_text, regex_builder, Hit, SearchOptions, WalkLimit};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

/// Whether `path` stays inside `root` once symlinks are resolved (#138: a guest's request for
/// "ext/etc/passwd" with `ext -> /` in the shared folder). A path that doesn't exist yet is judged
/// by its nearest existing folder; a dangling symlink is refused (writing would follow it).
pub fn path_inside(root: &Path, path: &Path) -> bool {
    let Ok(root) = root.canonicalize() else { return false };
    if path.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) && path.canonicalize().is_err() {
        return false;
    }
    let mut p = Some(path);
    while let Some(c) = p {
        if let Ok(real) = c.canonicalize() {
            return real.starts_with(&root);
        }
        p = c.parent();
    }
    false
}

/// Whether a file name means the git folder, also in the spellings Windows and macOS resolve to it:
/// any case, trailing dots/spaces, an NTFS stream (".git::$INDEX_ALLOCATION"), the 8.3 short name
/// and characters HFS+ ignores.
pub fn is_git_name(name: &str) -> bool {
    name.split('\\').any(|part| {
        let visible: String = part.chars().filter(|c| !matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}')).collect();
        let base = visible.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']).to_lowercase();
        base == ".git" || base == "git~1"
    })
}

pub fn has_git_part(path: &Path) -> bool {
    path.components().any(|c| is_git_name(&c.as_os_str().to_string_lossy()))
}

/// Whether a guest may use `path`: inside `root` and not in a git folder, neither as written nor
/// after resolving symlinks (`cfg -> .git/config`). Git config can run commands on the host.
pub fn guest_path_ok(root: &Path, path: &Path) -> bool {
    if !path_inside(root, path) || path.strip_prefix(root).is_ok_and(has_git_part) {
        return false;
    }
    let Ok(real_root) = root.canonicalize() else { return false };
    let mut p = Some(path);
    while let Some(c) = p {
        if let Ok(real) = c.canonicalize() {
            return real.strip_prefix(&real_root).is_ok_and(|rel| !has_git_part(rel));
        }
        p = c.parent();
    }
    false
}

/// The most `collab_read_bounded` reads, whatever the caller asks for.
pub const MAX_BOUNDED_READ: u64 = 8 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoundedRead {
    Text { text: String },
    TooLarge,
    Binary,
    Missing,
}

/// Reads a regular file of at most `max` bytes. The size is checked first and the read is bounded
/// too, because the file can grow in between.
pub fn read_bounded_text(path: &Path, max: u64) -> BoundedRead {
    use std::io::Read;
    let max = max.min(MAX_BOUNDED_READ);
    let Ok(meta) = std::fs::metadata(path) else { return BoundedRead::Missing };
    if !meta.is_file() {
        return BoundedRead::Binary;
    }
    if meta.len() > max {
        return BoundedRead::TooLarge;
    }
    let Ok(file) = std::fs::File::open(path) else { return BoundedRead::Missing };
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return BoundedRead::Binary;
    }
    let mut bytes = Vec::new();
    if file.take(max + 1).read_to_end(&mut bytes).is_err() {
        return BoundedRead::Binary;
    }
    if bytes.len() as u64 > max {
        return BoundedRead::TooLarge;
    }
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => BoundedRead::Text { text },
        _ => BoundedRead::Binary,
    }
}

/// A path with symlinks resolved as far as it exists; the missing rest is appended as written.
pub fn resolve_lenient(path: &Path) -> std::path::PathBuf {
    let mut rest = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(mut real) = cur.canonicalize() {
            for part in rest.iter().rev() {
                match part {
                    std::path::Component::ParentDir => {
                        real.pop();
                    }
                    std::path::Component::CurDir => {}
                    other => real.push(other.as_os_str()),
                }
            }
            return real;
        }
        let (Some(last), Some(parent)) = (cur.components().next_back(), cur.parent()) else { return path.to_path_buf() };
        rest.push(last);
        cur = parent;
    }
}

/// Hook entries looked at for symlinks to scripts elsewhere.
pub const HOOK_SCAN_LIMIT: usize = 256;

/// What running a hook executes: the folder, husky's real scripts one level above its `_` folder,
/// and the targets of symlinked hooks (`.git/hooks/pre-commit -> ../../scripts/check`).
pub fn hook_roots(dir: &Path) -> Vec<std::path::PathBuf> {
    let real = resolve_lenient(dir);
    let mut roots = vec![real.clone()];
    if real.file_name().is_some_and(|n| n == "_") {
        if let Some(parent) = real.parent().filter(|p| p.file_name().is_some_and(|n| n == ".husky")) {
            roots.push(parent.to_path_buf());
        }
    }
    for folder in roots.clone() {
        let Ok(entries) = std::fs::read_dir(&folder) else { continue };
        for entry in entries.flatten().take(HOOK_SCAN_LIMIT) {
            if let Ok(target) = std::fs::read_link(entry.path()) {
                roots.push(resolve_lenient(&folder.join(target)));
            }
        }
    }
    roots
}

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HooksCheck {
    /// False if the hooks can't be determined: treat everything as protected.
    pub ok: bool,
    pub in_project: bool,
    pub locked: Vec<bool>,
    pub structural: Vec<bool>,
}

/// A path for comparing, in the one spelling the file system resolves its variants to. Matters for
/// parts that don't exist yet, which `canonicalize` can't settle. Exact on Linux.
pub fn spelling_key(path: &Path) -> std::path::PathBuf {
    if !cfg!(any(windows, target_os = "macos")) {
        return path.to_path_buf();
    }
    path.components()
        .map(|c| match c {
            std::path::Component::Normal(n) => std::ffi::OsString::from(name_key(&n.to_string_lossy())),
            other => other.as_os_str().to_os_string(),
        })
        .collect()
}

/// Windows: any case, trailing dots and spaces, and an NTFS stream (`hooks::$INDEX_ALLOCATION`).
#[cfg(windows)]
pub fn name_key(name: &str) -> String {
    name.split(':').next().unwrap_or("").trim_end_matches(['.', ' ']).to_lowercase()
}

/// macOS: APFS ignores case and Unicode normalization by default. On a case-sensitive volume this
/// locks a few paths too many, which is the safe side. Upper then lower also folds `ß` and `ſ`.
#[cfg(target_os = "macos")]
pub fn name_key(name: &str) -> String {
    let nfd = icu_normalizer::DecomposingNormalizerBorrowed::new_nfd();
    nfd.normalize(&nfd.normalize(name).to_uppercase().to_lowercase()).into_owned()
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn name_key(name: &str) -> String {
    name.to_string()
}

pub fn hooks_check(mk: &crate::git::MakeCmd, root: &str, paths: &[String]) -> HooksCheck {
    let closed = || HooksCheck { ok: false, in_project: true, locked: vec![true; paths.len()], structural: vec![true; paths.len()] };
    let Ok(dir) = crate::git::hooks_dir(mk, root) else { return closed() };
    let Ok(real_root) = Path::new(root).canonicalize() else { return closed() };
    let mut roots = Vec::new();
    if let Some(d) = dir {
        roots = hook_roots(&d);
        // A file the repository's config includes can set the hooks folder, or any command.
        let Ok(includes) = crate::git::config_include_files(mk, root) else { return closed() };
        roots.extend(includes.iter().map(|f| resolve_lenient(f)));
    }
    let roots: Vec<_> = roots.iter().map(|r| spelling_key(r)).collect();
    let real_root = spelling_key(&real_root);
    let in_project = roots.iter().any(|r| r.strip_prefix(&real_root).is_ok_and(|rel| !has_git_part(rel)));
    let real: Vec<_> = paths.iter().map(|p| spelling_key(&resolve_lenient(Path::new(p)))).collect();
    let locked: Vec<bool> = real.iter().map(|p| roots.iter().any(|r| p.starts_with(r))).collect();
    let structural = real.iter().zip(&locked).map(|(p, l)| *l || roots.iter().any(|r| r.starts_with(p))).collect();
    HooksCheck { ok: true, in_project, locked, structural }
}

/// Entries `tree_has_git` looks at before it gives up and answers "yes".
pub const GIT_SCAN_LIMIT: usize = 200_000;

/// Whether a folder holds a git folder at any depth, so deleting or moving it would change a nested
/// repository. Symlinks aren't followed; what can't be read or scanned counts as "yes".
pub fn tree_has_git(path: &Path, limit: usize) -> bool {
    let Ok(meta) = path.symlink_metadata() else { return false };
    if !meta.is_dir() {
        return false;
    }
    let mut stack = vec![path.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { return true };
        for entry in entries {
            let Ok(entry) = entry else { return true };
            seen += 1;
            if seen > limit || is_git_name(&entry.file_name().to_string_lossy()) {
                return true;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(entry.path());
            }
        }
    }
    false
}

pub const GUEST_MAX_HITS: usize = 5000;

pub const GUEST_MAX_FILES: usize = 5000;

pub const GUEST_MAX_LISTED: usize = 50_000;

/// Text of all hits together, well below the RPC limit.
pub const GUEST_MAX_BYTES: usize = 8 * 1024 * 1024;

pub const GUEST_MAX_FILE: usize = 8 * 1024 * 1024;

pub const GUEST_MAX_RANGES: usize = 100;

pub const GUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// A guest's pattern compiles into at most this much, so it can't take the host's memory.
pub const GUEST_REGEX_LIMIT: usize = 1024 * 1024;

/// Files a guest's walk looks at.
pub const GUEST_MAX_CANDIDATES: usize = 200_000;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GuestQuery {
    pub query: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
    pub mask: String,
    /// Relative folder to search in ("" = the project).
    #[serde(default)]
    pub folder: String,
    /// Relative files (scope "open files"); empty = walk the folder.
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub max_results: usize,
    /// Relative path -> live text of files open in the session, which may be ahead of the disk.
    #[serde(default)]
    pub overlay: HashMap<String, String>,
    /// Open files whose live text didn't fit `overlay`: skipped, as the disk may be behind them.
    #[serde(default)]
    pub omit: HashSet<String>,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct GuestHits {
    pub hits: Vec<Hit>,
    pub files: usize,
    pub total: usize,
    pub truncated: bool,
    /// Relative path -> version of the text the hits came from.
    pub versions: HashMap<String, String>,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct GuestFiles {
    pub files: Vec<String>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub versions: HashMap<String, String>,
}

/// Identifies a text across machines (FNV-1a and length), so a Replace can tell that it still works
/// on what the guest saw. Not a defence against a crafted text: a guest with `edit` can write anyway.
pub fn text_version(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    format!("{:x}-{hash:016x}", text.len())
}

pub fn guest_regex(q: &GuestQuery) -> Result<regex::Regex, String> {
    regex_builder(&q.query, q.case_sensitive, q.whole_word, q.regex).size_limit(GUEST_REGEX_LIMIT).dfa_size_limit(GUEST_REGEX_LIMIT).build().map_err(|_| "bad_pattern".to_string())
}

pub fn guest_ok(root: &str, path: &Path) -> bool {
    guest_path_ok(Path::new(root), Path::new(&crate::fs::norm(path)))
}

/// The files of a guest's search, each with its relative path. Only what the guest may read.
pub fn guest_candidates(root: &str, q: &GuestQuery, stopped: &dyn Fn() -> bool, started: std::time::Instant) -> Result<(Vec<(String, PathBuf)>, bool), String> {
    let base = Path::new(root);
    let (inc, exc) = build_mask(&q.mask).map_err(|_| "bad_pattern".to_string())?;
    let folder = if q.folder.is_empty() { base.to_path_buf() } else { base.join(&q.folder) };
    if !guest_ok(root, &folder) {
        return Err("unavailable".into());
    }
    let files: Vec<String> = q.files.iter().map(|f| crate::fs::norm(base.join(f))).collect();
    let opts = SearchOptions { query: String::new(), case_sensitive: false, whole_word: false, regex: false, mask: String::new(), files, max_results: 0 };
    let limit = WalkLimit { max: GUEST_MAX_CANDIDATES, deadline: started + GUEST_DEADLINE, hit: Default::default() };
    let paths = candidates(&crate::fs::norm(&folder), &opts, &inc, &exc, stopped, Some(&limit)).ok_or("cancelled")?;
    Ok((paths.into_iter().filter_map(|p| Some((crate::fs::norm(p.strip_prefix(base).ok()?), p))).collect(), limit.hit.get()))
}

/// The text a guest's search sees: the live copy of an open file, else the disk. The check sits
/// right before the read, so a file swapped for a symlink during the walk isn't followed.
pub fn guest_text(root: &str, q: &GuestQuery, rel: &str, path: &Path) -> Option<String> {
    if q.omit.contains(rel) || !guest_ok(root, path) {
        return None;
    }
    match q.overlay.get(rel) {
        Some(live) => (live.len() <= GUEST_MAX_FILE).then(|| live.clone()),
        None => read_text(path),
    }
}

pub fn run_guest_search(root: &str, q: &GuestQuery, stopped: &dyn Fn() -> bool) -> Result<GuestHits, String> {
    let re = guest_regex(q)?;
    let max = q.max_results.clamp(1, GUEST_MAX_HITS);
    let started = std::time::Instant::now();
    let (mut out, mut total, mut files, mut bytes) = (Vec::new(), 0usize, 0usize, 0usize);
    let mut versions = HashMap::new();
    let (paths, mut truncated) = guest_candidates(root, q, stopped, started)?;
    for (rel, path) in paths {
        if stopped() {
            return Err("cancelled".into());
        }
        if started.elapsed() > GUEST_DEADLINE {
            truncated = true;
            break;
        }
        let Some(text) = guest_text(root, q, &rel, &path) else { continue };
        let (mut hits, capped) = match_text(&re, &rel, &text, &mut total, max);
        if !hits.is_empty() {
            files += 1;
            versions.insert(rel.clone(), text_version(&text));
            let lines: Vec<&str> = text.lines().collect();
            for hit in &mut hits {
                hit.version = lines.get(hit.line - 1).map(|l| text_version(l));
            }
        }
        for hit in &mut hits {
            hit.ranges.truncate(GUEST_MAX_RANGES);
            bytes += hit.text.len() + rel.len();
        }
        out.append(&mut hits);
        if capped || bytes > GUEST_MAX_BYTES {
            truncated = true;
            break;
        }
    }
    Ok(GuestHits { hits: out, files, total, truncated, versions })
}

/// Every file with a match (Replace All), up to `GUEST_MAX_FILES`. Lines, like the search itself.
pub fn run_guest_matching(root: &str, q: &GuestQuery, stopped: &dyn Fn() -> bool) -> Result<GuestFiles, String> {
    let re = guest_regex(q)?;
    let started = std::time::Instant::now();
    let mut files = Vec::new();
    let mut versions = HashMap::new();
    let (paths, mut truncated) = guest_candidates(root, q, stopped, started)?;
    for (rel, path) in paths {
        if stopped() {
            return Err("cancelled".into());
        }
        if files.len() >= GUEST_MAX_FILES || started.elapsed() > GUEST_DEADLINE {
            truncated = true;
            break;
        }
        let Some(text) = guest_text(root, q, &rel, &path) else { continue };
        if text.lines().any(|l| re.find_iter(l).any(|m| m.end() > m.start())) {
            versions.insert(rel.clone(), text_version(&text));
            files.push(rel);
        }
    }
    Ok(GuestFiles { files, truncated, versions })
}

/// The project's files by the rules of the host's own list, without what a guest may not see.
pub fn run_guest_list(root: &str, stopped: &dyn Fn() -> bool) -> Result<GuestFiles, String> {
    let deadline = std::time::Instant::now() + GUEST_DEADLINE;
    let (files, truncated) = crate::fs::collect_guest_files(root, GUEST_MAX_LISTED, &|p| guest_ok(root, p), stopped, deadline).ok_or("cancelled")?;
    let base = Path::new(root);
    Ok(GuestFiles { files: files.into_iter().filter(|f| guest_ok(root, &base.join(f))).collect(), truncated, versions: HashMap::new() })
}

/// A file a guest names, for preview or Replace. Like `doc.open`, naming a file may reach hidden and
/// ignored ones, which only the walk leaves out; `.git` and escapes stay refused. `None` also for what
/// search skips (binary, huge, not UTF-8).
pub fn read_guest_file(root: &str, rel: &str) -> Option<String> {
    let path = Path::new(root).join(rel);
    if guest_ok(root, &path) { read_text(&path) } else { None }
}

/// Whether a guest's change may reach this file. A second hard link may alias a file outside the
/// project, which no path check can see. A missing file is fine: only its open copy is left.
pub fn check_guest_write(root: &str, rel: &str) -> Result<(), String> {
    let path = Path::new(root).join(rel);
    if !guest_ok(root, &path) {
        return Err("unavailable".into());
    }
    match std::fs::metadata(&path) {
        Err(_) => Ok(()),
        Ok(meta) if !meta.is_file() => Err("unreadable".into()),
        Ok(meta) => check_links(&meta),
    }
}

pub fn check_links(_meta: &std::fs::Metadata) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if _meta.nlink() > 1 {
            return Err("hardlinked".into());
        }
    }
    Ok(())
}

/// Writes a guest's Replace into a file nobody has open, if it still holds the `expected` version.
/// In place through one handle: the inode keeps its mode, owner and links, a symlink keeps pointing
/// at it, and the check and the write are about the same file. A writer outside Omega can still
/// slip in between them; only it could prevent that.
pub fn write_guest_file(root: &str, rel: &str, expected: &str, content: &str) -> Result<(), String> {
    let path = Path::new(root).join(rel);
    if !guest_ok(root, &path) {
        return Err("unavailable".into());
    }
    let real = path.canonicalize().map_err(|_| "unavailable")?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let mut file = options.open(&real).map_err(|_| "unavailable")?;
    let meta = file.metadata().map_err(|_| "unavailable")?;
    if !meta.is_file() {
        return Err("unreadable".into());
    }
    check_links(&meta)?;
    // A folder on the way may have been swapped while this was opened.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = std::fs::metadata(&path).map_err(|_| "unavailable")?;
        if (now.dev(), now.ino()) != (meta.dev(), meta.ino()) || !guest_ok(root, &path) {
            return Err("unavailable".into());
        }
    }
    let bytes = read_bounded(&mut file, meta.len()).ok_or("too_large")?;
    if std::str::from_utf8(&bytes).map(text_version).ok().as_deref() != Some(expected) {
        return Err("changed".into());
    }
    file.seek(std::io::SeekFrom::Start(0)).map_err(|_| "write_failed")?;
    file.write_all(content.as_bytes()).map_err(|_| "write_failed")?;
    file.set_len(content.len() as u64).map_err(|_| "write_failed")?;
    Ok(())
}
