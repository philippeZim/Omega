//! Crash recovery (#170): the content of unsaved tabs is kept in a private folder while they are
//! unsaved, so a crash, power loss or forced quit doesn't lose it. One folder per window
//! (`<app local data>/recovery/<label>/<tab id>.json`, an instance under `instances/<name>/`),
//! readable only by the user. The frontend writes an entry while a tab has unsaved edits and
//! removes it once the tab is saved, discarded or closed; whatever is still there at the next start
//! is brought back. The JSON itself is opaque to the backend.
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// Largest single entry. Bigger tabs (large files, #174) aren't kept.
const MAX_ENTRY: usize = 16 << 20;
/// All entries of all windows together.
const MAX_TOTAL: u64 = 64 << 20;

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn root(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_local_data_dir().map_err(|e| e.to_string())?;
    Ok(match crate::instance::name() {
        Some(n) => dir.join("instances").join(n).join("recovery"),
        None => dir.join("recovery"),
    })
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

fn private_file(path: &Path) -> std::io::Result<fs::File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// Bytes used by all entries except `skip`.
fn used(root: &Path, skip: &Path) -> u64 {
    let Ok(dirs) = fs::read_dir(root) else { return 0 };
    dirs.flatten()
        .filter_map(|d| fs::read_dir(d.path()).ok())
        .flat_map(|files| files.flatten())
        .filter(|f| f.path() != skip)
        .filter_map(|f| f.metadata().ok())
        .map(|m| m.len())
        .sum()
}

fn entry_path(root: &Path, label: &str, id: &str) -> Result<PathBuf, String> {
    if !valid_name(label) || !valid_name(id) {
        return Err("recovery:invalid".into());
    }
    Ok(root.join(label).join(format!("{id}.json")))
}

fn write_entry(root: &Path, label: &str, id: &str, data: &str) -> Result<(), String> {
    let path = entry_path(root, label, id)?;
    if data.len() > MAX_ENTRY || used(root, &path) + data.len() as u64 > MAX_TOTAL {
        // An outdated copy would bring back old content: drop it.
        let _ = fs::remove_file(&path);
        return Err("recovery:too_large".into());
    }
    private_dir(root).and_then(|_| private_dir(path.parent().unwrap())).map_err(|e| e.to_string())?;
    // Written next to it and renamed, so a crash mid-write leaves the previous copy whole.
    let tmp = path.with_extension("tmp");
    let mut f = private_file(&tmp).map_err(|e| e.to_string())?;
    f.write_all(data.as_bytes()).and_then(|_| f.sync_data()).map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

fn remove_entry(root: &Path, label: &str, id: &str) -> Result<(), String> {
    let path = entry_path(root, label, id)?;
    match fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    let _ = fs::remove_dir(root.join(label)); // only if empty
    Ok(())
}

fn clear_window(root: &Path, label: &str) -> Result<(), String> {
    if !valid_name(label) {
        return Err("recovery:invalid".into());
    }
    match fs::remove_dir_all(root.join(label)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

/// The entries left for this window, plus those of windows that no longer exist (their window
/// didn't come back, e.g. after a lost session file): this window takes them over.
fn list_entries(root: &Path, label: &str, open: &[String]) -> Vec<String> {
    if !valid_name(label) {
        return vec![];
    }
    let own = root.join(label);
    if let Ok(dirs) = fs::read_dir(root) {
        for d in dirs.flatten() {
            let name = d.file_name().to_string_lossy().into_owned();
            if name == label || open.contains(&name) || !d.path().is_dir() {
                continue;
            }
            let Ok(files) = fs::read_dir(d.path()) else { continue };
            for f in files.flatten() {
                if f.path().extension().is_some_and(|e| e == "json") && private_dir(&own).is_ok() {
                    let _ = fs::rename(f.path(), own.join(f.file_name()));
                }
            }
            let _ = fs::remove_dir_all(d.path());
        }
    }
    let Ok(files) = fs::read_dir(&own) else { return vec![] };
    let mut out: Vec<(std::time::SystemTime, String)> = vec![];
    for f in files.flatten() {
        let p = f.path();
        if p.extension().is_some_and(|e| e == "tmp") {
            let _ = fs::remove_file(&p); // a write the crash cut short
            continue;
        }
        if !p.extension().is_some_and(|e| e == "json") || f.metadata().map_or(true, |m| m.len() > MAX_ENTRY as u64) {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&p) {
            out.push((f.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), text));
        }
    }
    out.sort_by_key(|(t, _)| *t);
    out.into_iter().map(|(_, t)| t).collect()
}

#[tauri::command]
pub async fn recovery_write(app: AppHandle, window: tauri::WebviewWindow, id: String, data: String) -> Result<(), String> {
    write_entry(&root(&app)?, window.label(), &id, &data)
}

#[tauri::command]
pub async fn recovery_remove(app: AppHandle, window: tauri::WebviewWindow, id: String) -> Result<(), String> {
    remove_entry(&root(&app)?, window.label(), &id)
}

/// The window closes and the user let its unsaved work go.
#[tauri::command]
pub async fn recovery_clear(app: AppHandle, window: tauri::WebviewWindow) -> Result<(), String> {
    clear_window(&root(&app)?, window.label())
}

#[tauri::command]
pub async fn recovery_list(app: AppHandle, window: tauri::WebviewWindow) -> Result<Vec<String>, String> {
    let open = crate::windows::open_labels(&app);
    Ok(list_entries(&root(&app)?, window.label(), &open))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_reads_and_removes_an_entry() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recovery");
        write_entry(&root, "main", "t1", "{\"text\":\"a\"}").unwrap();
        write_entry(&root, "main", "t1", "{\"text\":\"ab\"}").unwrap();
        assert_eq!(list_entries(&root, "main", &["main".into()]), vec!["{\"text\":\"ab\"}"]);
        remove_entry(&root, "main", "t1").unwrap();
        assert!(list_entries(&root, "main", &["main".into()]).is_empty());
        assert!(!root.join("main").exists());
        remove_entry(&root, "main", "t1").unwrap(); // already gone: fine
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recovery");
        write_entry(&root, "main", "t1", "secret").unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&root), 0o700);
        assert_eq!(mode(&root.join("main")), 0o700);
        assert_eq!(mode(&root.join("main/t1.json")), 0o600);
    }

    #[test]
    fn rejects_bad_names_and_too_much_data() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recovery");
        assert!(write_entry(&root, "../x", "t1", "a").is_err());
        assert!(write_entry(&root, "main", "../../etc/passwd", "a").is_err());
        assert!(clear_window(&root, "..").is_err());
        write_entry(&root, "main", "big", "old").unwrap();
        let big = "x".repeat(MAX_ENTRY + 1);
        assert_eq!(write_entry(&root, "main", "big", &big).unwrap_err(), "recovery:too_large");
        // The outdated copy is gone too.
        assert!(list_entries(&root, "main", &[]).is_empty());
        let part = "x".repeat(MAX_ENTRY);
        for i in 0..4 {
            write_entry(&root, "main", &format!("p{i}"), &part).unwrap();
        }
        assert_eq!(write_entry(&root, "w2", "more", "x").unwrap_err(), "recovery:too_large");
        // Rewriting an entry counts only its new size.
        write_entry(&root, "main", "p0", &part).unwrap();
    }

    #[test]
    fn takes_over_entries_of_windows_that_are_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recovery");
        write_entry(&root, "main", "a", "A").unwrap();
        write_entry(&root, "w-gone", "b", "B").unwrap();
        write_entry(&root, "w-open", "c", "C").unwrap();
        fs::write(root.join("main/x.tmp"), "half").unwrap();
        let open = vec!["main".to_string(), "w-open".to_string()];
        let mut got = list_entries(&root, "main", &open);
        got.sort();
        assert_eq!(got, vec!["A", "B"]);
        assert!(!root.join("w-gone").exists());
        assert!(!root.join("main/x.tmp").exists());
        assert_eq!(list_entries(&root, "w-open", &open), vec!["C"]);
    }

    #[test]
    fn clearing_a_window_keeps_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("recovery");
        write_entry(&root, "main", "a", "A").unwrap();
        write_entry(&root, "w2", "b", "B").unwrap();
        clear_window(&root, "main").unwrap();
        clear_window(&root, "main").unwrap();
        assert!(list_entries(&root, "main", &["main".into(), "w2".into()]).is_empty());
        assert_eq!(list_entries(&root, "w2", &["main".into(), "w2".into()]), vec!["B"]);
    }
}
