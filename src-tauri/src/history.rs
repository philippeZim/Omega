//! Local file history (#171): before Omega overwrites a local text file, the content it had is kept
//! in a private folder, so an edit, replace or rename gone wrong can be undone after the tab is
//! closed, also outside Git. One folder per file (`<app local data>/history/<hash of path>/`, an
//! instance under `instances/<name>/`), readable only by the user, holding `path` (the file's
//! absolute path) and one `<unix ms>-<reason>.txt` per version.
//!
//! Autosave writes every few hundred milliseconds, so a plain save keeps a version at most every
//! `THROTTLE`. Before a change with a reason (replace in files, rename, restore …) the frontend
//! calls `history_keep`, which always keeps one.
//! Versions go after `MAX_AGE`, past `MAX_PER_FILE` per file and past `MAX_TOTAL` for all files.
//! Secrets (`.env`, keys …) are never kept, and the user can turn the history off.
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager};

/// Largest file kept. Bigger ones (large files, #174) get no history.
const MAX_FILE: u64 = 4 << 20;
/// A plain save keeps a version only if the newest one is older than this.
const THROTTLE: Duration = Duration::from_secs(5 * 60);
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const MAX_PER_FILE: usize = 100;
const MAX_TOTAL: u64 = 256 << 20;
/// The whole history is checked against `MAX_TOTAL` / `MAX_AGE` on the first version of a run and
/// then every this many.
const SWEEP_EVERY: u32 = 25;

static ROOT: OnceLock<PathBuf> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(true);
static WRITES: AtomicU32 = AtomicU32::new(0);

pub fn init(app: &AppHandle) {
    if let Ok(dir) = app.path().app_local_data_dir() {
        let _ = ROOT.set(match crate::instance::name() {
            Some(n) => dir.join("instances").join(n).join("history"),
            None => dir.join("history"),
        });
    }
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Version {
    /// `<unix ms>-<reason>`, the name of the version's file.
    pub id: String,
    /// Unix milliseconds.
    pub time: u64,
    /// "save", or why the version was kept ("replace", "rename", "restore" …).
    pub reason: String,
    pub size: u64,
}

/// Files that may hold secrets: never copied into the history.
pub fn excluded(path: &Path) -> bool {
    const DIRS: [&str; 5] = [".git", ".ssh", ".gnupg", ".aws", ".kube"];
    const NAMES: [&str; 9] = [".npmrc", ".pypirc", ".netrc", ".git-credentials", ".pgpass", "credentials", "credentials.json", "secrets.json", "secrets.yaml"];
    const EXTS: [&str; 9] = ["pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "gpg", "age"];
    if path.components().any(|c| DIRS.iter().any(|d| c.as_os_str() == *d)) {
        return true;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return true };
    let name = name.to_ascii_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".env")
        || NAMES.contains(&name.as_str())
        || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|k| name.starts_with(k))
        || name.rsplit_once('.').is_some_and(|(_, ext)| EXTS.contains(&ext))
}

fn valid_reason(s: &str) -> bool {
    !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_lowercase())
}

fn parse_id(id: &str) -> Option<(u64, &str)> {
    let (ms, reason) = id.split_once('-')?;
    if ms.is_empty() || ms.len() > 16 || !ms.bytes().all(|b| b.is_ascii_digit()) || !valid_reason(reason) {
        return None;
    }
    Some((ms.parse().ok()?, reason))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn folder(root: &Path, path: &str) -> PathBuf {
    let hash = Sha256::digest(path.as_bytes());
    root.join(hash.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>())
}

/// Creates the folder (and its parents) so that only the user can enter it.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn private_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    // Written next to it and renamed, so a crash mid-write leaves no half version.
    let tmp = path.with_extension("tmp");
    let mut f = o.open(&tmp)?;
    f.write_all(data)?;
    drop(f);
    fs::rename(&tmp, path)
}

/// The versions in a file's folder, newest first.
fn versions_in(dir: &Path) -> Vec<Version> {
    let Ok(files) = fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<Version> = files
        .flatten()
        .filter_map(|f| {
            let name = f.file_name().into_string().ok()?;
            let id = name.strip_suffix(".txt")?;
            let (time, reason) = parse_id(id)?;
            Some(Version { id: id.to_string(), time, reason: reason.to_string(), size: f.metadata().ok()?.len() })
        })
        .collect();
    out.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| b.id.cmp(&a.id)));
    out
}

/// Drops versions past the age and count limits from one folder; removes it when empty.
fn prune(dir: &Path, now: u64) {
    let cutoff = now.saturating_sub(MAX_AGE.as_millis() as u64);
    for (i, v) in versions_in(dir).iter().enumerate() {
        if i >= MAX_PER_FILE || v.time < cutoff {
            let _ = fs::remove_file(dir.join(format!("{}.txt", v.id)));
        }
    }
    if versions_in(dir).is_empty() {
        let _ = fs::remove_dir_all(dir);
    }
}

/// Applies the limits to the whole history: age per folder, then the oldest versions go until
/// everything fits into `MAX_TOTAL`.
fn sweep(root: &Path, now: u64) {
    let Ok(dirs) = fs::read_dir(root) else { return };
    let dirs: Vec<PathBuf> = dirs.flatten().map(|d| d.path()).filter(|p| p.is_dir()).collect();
    let mut all: Vec<(u64, PathBuf, u64)> = vec![];
    for d in &dirs {
        prune(d, now);
        all.extend(versions_in(d).into_iter().map(|v| (v.time, d.join(format!("{}.txt", v.id)), v.size)));
    }
    let mut total: u64 = all.iter().map(|(_, _, s)| s).sum();
    all.sort_by_key(|(t, _, _)| *t);
    for (_, p, size) in all {
        if total <= MAX_TOTAL {
            break;
        }
        if fs::remove_file(&p).is_ok() {
            total -= size;
            if let Some(d) = p.parent().filter(|d| versions_in(d).is_empty()) {
                let _ = fs::remove_dir_all(d);
            }
        }
    }
}

/// Keeps the current content of `path` as a version before it is overwritten with `new`.
/// Returns whether a version was written. Never fails: the history must not block a save.
fn keep(root: &Path, path: &str, new: &[u8], reason: Option<&str>, now: u64) -> bool {
    let p = Path::new(path);
    if !p.is_absolute() || excluded(p) {
        return false;
    }
    let Ok(meta) = fs::metadata(p) else { return false };
    if !meta.is_file() || meta.len() > MAX_FILE {
        return false;
    }
    match fs::read(p) {
        Ok(old) if old != new => keep_content(root, path, &old, reason, now),
        _ => false,
    }
}

/// Keeps `old` as the newest version of `path`. Without a reason (a plain save) only if the newest
/// version is older than `THROTTLE`; never if it has the same content.
fn keep_content(root: &Path, path: &str, old: &[u8], reason: Option<&str>, now: u64) -> bool {
    let p = Path::new(path);
    if !p.is_absolute() || excluded(p) || reason.is_some_and(|r| !valid_reason(r)) || old.len() as u64 > MAX_FILE {
        return false;
    }
    // Binary or not UTF-8: nothing a text diff could show or restore.
    if old.contains(&0) || std::str::from_utf8(old).is_err() {
        return false;
    }
    let dir = folder(root, path);
    let versions = versions_in(&dir);
    if let Some(last) = versions.first() {
        if reason.is_none() && now.saturating_sub(last.time) < THROTTLE.as_millis() as u64 {
            return false;
        }
        if fs::read(dir.join(format!("{}.txt", last.id))).is_ok_and(|b| b == old) {
            return false;
        }
    }
    // Two versions in the same millisecond get distinct times.
    let time = versions.first().map_or(now, |l| now.max(l.time + 1));
    let id = format!("{time}-{}", reason.unwrap_or("save"));
    let ok = private_dir(root).is_ok()
        && private_dir(&dir).is_ok()
        && (dir.join("path").exists() || private_write(&dir.join("path"), path.as_bytes()).is_ok())
        && private_write(&dir.join(format!("{id}.txt")), old).is_ok();
    if ok {
        prune(&dir, now);
    }
    ok
}

fn after_keep(root: &Path, kept: bool, now: u64) {
    if kept && WRITES.fetch_add(1, Ordering::Relaxed) % SWEEP_EVERY == 0 {
        sweep(root, now);
    }
}

/// Called by `write_file` for a local path just before it writes: a plain save.
pub fn before_write(path: &str, new: &[u8]) {
    let Some(root) = ROOT.get() else { return };
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let now = now_ms();
    after_keep(root, keep(root, path, new, None, now), now);
}

/// A file was renamed or moved: its history goes along, unless the target already has one.
fn move_history(root: &Path, from: &str, to: &str) {
    let (a, b) = (folder(root, from), folder(root, to));
    if a.is_dir() && !b.exists() && fs::rename(&a, &b).is_ok() {
        let _ = private_write(&b.join("path"), to.as_bytes());
    }
}

pub fn renamed(from: &str, to: &str) {
    if let Some(root) = ROOT.get() {
        move_history(root, from, to);
    }
}

fn read_version(root: &Path, path: &str, id: &str) -> Result<String, String> {
    if parse_id(id).is_none() {
        return Err("history:invalid".into());
    }
    let bytes = fs::read(folder(root, path).join(format!("{id}.txt"))).map_err(|_| "history:gone".to_string())?;
    String::from_utf8(bytes).map_err(|_| "fs:not_utf8".into())
}

fn root() -> Result<&'static PathBuf, String> {
    ROOT.get().ok_or_else(|| "history:unavailable".into())
}

#[tauri::command]
pub fn history_set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// Keeps a version before a change the user may want to undo as a whole (replace in files, rename,
/// restore …): `content` if given (an open tab's text, maybe not saved yet), else the file on disk.
#[tauri::command]
pub async fn history_keep(path: String, reason: String, content: Option<String>) -> Result<bool, String> {
    let root = root()?;
    if !ENABLED.load(Ordering::Relaxed) {
        return Ok(false);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let now = now_ms();
        let kept = match content {
            Some(c) => keep_content(root, &path, c.as_bytes(), Some(&reason), now),
            None => fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE)
                && fs::read(&path).is_ok_and(|old| keep_content(root, &path, &old, Some(&reason), now)),
        };
        after_keep(root, kept, now);
        kept
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn history_list(path: String) -> Result<Vec<Version>, String> {
    let root = root()?;
    tauri::async_runtime::spawn_blocking(move || versions_in(&folder(root, &path))).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn history_read(path: String, id: String) -> Result<String, String> {
    let root = root()?;
    tauri::async_runtime::spawn_blocking(move || read_version(root, &path, &id)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: u64 = 60_000;

    fn setup() -> (tempfile::TempDir, PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("history");
        let file = dir.path().join("notes.md");
        fs::write(&file, "v1").unwrap();
        let path = file.to_str().unwrap().to_string();
        (dir, root, path)
    }

    /// Like `write_file`: keep a version, then write.
    fn save(root: &Path, path: &str, text: &str, reason: Option<&str>, now: u64) -> bool {
        let kept = keep(root, path, text.as_bytes(), reason, now);
        fs::write(path, text).unwrap();
        kept
    }

    fn texts(root: &Path, path: &str) -> Vec<String> {
        versions_in(&folder(root, path)).iter().map(|v| read_version(root, path, &v.id).unwrap()).collect()
    }

    #[test]
    fn keeps_the_old_content_and_throttles_plain_saves() {
        let (_d, root, path) = setup();
        let t0 = 1_000_000_000_000;
        assert!(save(&root, &path, "v2", None, t0));
        assert!(!save(&root, &path, "v3", None, t0 + MIN)); // too soon
        assert!(save(&root, &path, "v4", None, t0 + 6 * MIN));
        assert_eq!(texts(&root, &path), vec!["v3", "v1"]);
        let v = versions_in(&folder(&root, &path));
        assert_eq!((v[0].reason.as_str(), v[0].time, v[0].size), ("save", t0 + 6 * MIN, 2));
        assert_eq!(fs::read_to_string(folder(&root, &path).join("path")).unwrap(), path);
    }

    #[test]
    fn a_reason_skips_the_throttle_but_not_duplicates() {
        let (_d, root, path) = setup();
        let t0 = 1_000_000_000_000;
        assert!(save(&root, &path, "v2", None, t0));
        assert!(save(&root, &path, "v3", Some("replace"), t0 + 1));
        assert_eq!(versions_in(&folder(&root, &path))[0].reason, "replace");
        // Same content as the newest version: nothing new.
        fs::write(&path, "v2").unwrap();
        assert!(!keep(&root, &path, b"x", Some("rename"), t0 + 2));
        // Writing what is already there: nothing to keep.
        assert!(!keep(&root, &path, b"v2", Some("rename"), t0 + 3));
        assert!(!keep(&root, &path, b"x", Some("Bad-Reason"), t0 + 4));
    }

    #[test]
    fn keeps_given_content_like_an_unsaved_tab() {
        let (_d, root, path) = setup();
        assert!(keep_content(&root, &path, b"typed, not saved", Some("replace"), 5));
        assert!(!keep_content(&root, &path, b"typed, not saved", Some("replace"), 6));
        assert!(!keep_content(&root, &path, &[0xff, 0xfe], Some("replace"), 7));
        assert_eq!(texts(&root, &path), vec!["typed, not saved"]);
    }

    #[test]
    fn skips_secrets_binaries_large_and_missing_files() {
        let (d, root, _) = setup();
        let now = 1_000_000_000_000;
        for name in [".env", ".env.local", "prod.env", "server.key", "cert.PEM", "id_ed25519", ".netrc"] {
            let p = d.path().join(name);
            fs::write(&p, "secret").unwrap();
            assert!(!keep(&root, p.to_str().unwrap(), b"x", Some("save"), now), "{name}");
        }
        let git = d.path().join(".git");
        fs::create_dir(&git).unwrap();
        fs::write(git.join("config"), "x").unwrap();
        assert!(!keep(&root, git.join("config").to_str().unwrap(), b"y", None, now));
        let bin = d.path().join("a.bin");
        fs::write(&bin, [1u8, 0, 2]).unwrap();
        assert!(!keep(&root, bin.to_str().unwrap(), b"x", None, now));
        let big = d.path().join("big.txt");
        fs::write(&big, "x".repeat(MAX_FILE as usize + 1)).unwrap();
        assert!(!keep(&root, big.to_str().unwrap(), b"x", None, now));
        assert!(!keep(&root, d.path().join("new.txt").to_str().unwrap(), b"x", None, now));
        assert!(!keep(&root, "relative.txt", b"x", None, now));
        assert!(!root.exists());
        assert!(!excluded(Path::new("/p/environment.md")) && !excluded(Path::new("/p/keyboard.txt")));
    }

    #[test]
    fn prunes_by_age_and_count() {
        let (_d, root, path) = setup();
        let t0 = 1_000_000_000_000;
        for i in 0..MAX_PER_FILE as u64 + 5 {
            save(&root, &path, &format!("v{}", i + 2), Some("replace"), t0 + i);
        }
        let v = versions_in(&folder(&root, &path));
        assert_eq!(v.len(), MAX_PER_FILE);
        assert_eq!(v.last().unwrap().time, t0 + 5);
        // A month later the next version clears out the old ones.
        save(&root, &path, "late", None, t0 + MAX_AGE.as_millis() as u64 + 10 * MIN);
        assert_eq!(versions_in(&folder(&root, &path)).len(), 1);
    }

    #[test]
    fn sweep_drops_old_folders_and_the_oldest_versions() {
        let (d, root, path) = setup();
        let t0 = 1_000_000_000_000;
        save(&root, &path, "v2", None, t0);
        let other = d.path().join("other.md");
        fs::write(&other, "o1").unwrap();
        save(&root, other.to_str().unwrap(), "o2", None, t0 + MAX_AGE.as_millis() as u64);
        sweep(&root, t0 + MAX_AGE.as_millis() as u64 + 1);
        assert!(!folder(&root, &path).exists());
        assert!(folder(&root, other.to_str().unwrap()).exists());
    }

    #[test]
    fn history_follows_a_rename() {
        let (d, root, path) = setup();
        save(&root, &path, "v2", None, 1);
        let to = d.path().join("moved.md");
        fs::rename(&path, &to).unwrap();
        move_history(&root, &path, to.to_str().unwrap());
        assert!(versions_in(&folder(&root, &path)).is_empty());
        assert_eq!(texts(&root, to.to_str().unwrap()), vec!["v1"]);
    }

    #[test]
    fn rejects_bad_ids() {
        let (_d, root, path) = setup();
        save(&root, &path, "v2", None, 1);
        assert_eq!(read_version(&root, &path, "../../etc/passwd").unwrap_err(), "history:invalid");
        assert_eq!(read_version(&root, &path, "1-save/../x").unwrap_err(), "history:invalid");
        assert_eq!(read_version(&root, &path, "2-save").unwrap_err(), "history:gone");
        assert_eq!(read_version(&root, &path, "1-save").unwrap(), "v1");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, root, path) = setup();
        save(&root, &path, "v2", None, 1);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&folder(&root, &path)), 0o700);
        assert_eq!(mode(&folder(&root, &path).join("1-save.txt")), 0o600);
    }
}
