//! File commands of the frontend. Local paths go to `omega_core::fs`; `ssh://` paths of an SSH
//! remote project go to its agent (`crate::remote`), which runs the same code on the server.

pub use omega_core::fs::*;
use crate::remote::{self, Remote};
use omega_core::proto::{Bytes, Op};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// Each window's open project folder (set by `watch_dir`), for the symlink check of new entries (#91).
static ROOTS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, PathBuf>>> = std::sync::LazyLock::new(Default::default);

fn owner_root(owner: &str) -> Option<PathBuf> {
    ROOTS.lock().ok().and_then(|r| r.get(owner).cloned())
}

/// Refuses a new entry that would leave the window's project through a symlinked folder.
#[cfg(test)]
fn check_new_entry(owner: &str, target: &Path) -> Result<(), String> {
    omega_core::fs::check_new_entry(owner_root(owner).as_deref(), target)
}

/// The window's project folder on the server of `r`, if it is open on that server.
fn remote_root(owner: &str, r: &Remote) -> Option<String> {
    let root = owner_root(owner)?;
    let (conn, path) = remote::split(root.to_str()?)?;
    (conn == r.conn).then_some(path)
}

/// Runs blocking file work off the async runtime's threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(err)?
}

#[tauri::command]
pub async fn list_dir(path: String) -> Result<Vec<Entry>, String> {
    if let Some(r) = remote::of(&path) {
        let entries: Vec<Entry> = r.call(Op::ListDir { path: r.path.clone() }).await?;
        return Ok(entries.into_iter().map(|e| Entry { path: r.local(&e.path), ..e }).collect());
    }
    blocking(move || omega_core::fs::list_dir(&path)).await
}

#[tauri::command]
pub async fn read_file(path: String) -> Result<String, String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::ReadFile { path: r.path.clone() }).await;
    }
    blocking(move || omega_core::fs::read_file(&path)).await
}

/// `read_file` for files of 8 to 64 MiB the user chose to open. Off the main thread, and sent as
/// raw bytes, because JSON would double the memory for the transfer.
#[tauri::command]
pub async fn read_file_large(path: String) -> Result<tauri::ipc::Response, String> {
    let bytes = match remote::of(&path) {
        Some(r) => r.call_bytes(Op::ReadLarge { path: r.path.clone() }).await?,
        None => blocking(move || read_large(&path)).await?,
    };
    Ok(tauri::ipc::Response::new(bytes))
}

/// The bytes of an image or PDF for a read-only viewer tab, sent raw like `read_file_large`.
#[tauri::command]
pub async fn read_file_view(path: String) -> Result<tauri::ipc::Response, String> {
    let bytes = match remote::of(&path) {
        Some(r) => r.call_bytes(Op::ReadView { path: r.path.clone() }).await?,
        None => blocking(move || read_view(&path, MAX_VIEW_FILE)).await?,
    };
    Ok(tauri::ipc::Response::new(bytes))
}

/// A piece of a PDF for pdf.js, which asks for what it needs, so a viewer tab never loads the whole file.
#[tauri::command]
pub async fn read_file_range(path: String, offset: u64, length: u64, size: u64, modified: u64) -> Result<tauri::ipc::Response, String> {
    let bytes = match remote::of(&path) {
        Some(r) => r.call_bytes(Op::ReadRange { path: r.path.clone(), offset, length, size, modified }).await?,
        None => blocking(move || read_range(&path, offset, length, MAX_RANGE_READ, size, modified)).await?,
    };
    Ok(tauri::ipc::Response::new(bytes))
}

/// Size of a file and which tier it falls into.
#[tauri::command]
pub async fn file_info(path: String) -> Result<FileInfo, String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::FileInfo { path: r.path.clone() }).await;
    }
    blocking(move || omega_core::fs::file_info(&path)).await
}

/// The start of a regular file as text. Binary content stays `fs:not_utf8`, like in `read_file`.
#[tauri::command]
pub async fn read_file_head(path: String) -> Result<FileHead, String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::ReadHead { path: r.path.clone() }).await;
    }
    blocking(move || omega_core::fs::read_file_head(&path)).await
}

#[tauri::command]
pub async fn write_file(path: String, content: String) -> Result<(), String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::WriteFile { path: r.path.clone(), data: Bytes(content.into_bytes()) }).await;
    }
    blocking(move || {
        // The content it had goes into the local history first (#171).
        crate::history::before_write(&path, content.as_bytes());
        omega_core::fs::write_file(&path, content.as_bytes())
    })
    .await
}

/// Creates a new empty file. Fails instead of truncating if the file already exists.
#[tauri::command]
pub async fn create_file(window: tauri::WebviewWindow, path: String) -> Result<(), String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::CreateFile { root: remote_root(window.label(), &r), path: r.path.clone() }).await;
    }
    create_file_for(window.label(), path)
}

fn create_file_for(owner: &str, path: String) -> Result<(), String> {
    create_file_in(owner_root(owner).as_deref(), &path)
}

/// Writes binary data sent as base64 (e.g. screenshots from the report dialog).
#[tauri::command]
pub async fn write_file_base64(path: String, data: String) -> Result<(), String> {
    if let Some(r) = remote::of(&path) {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(err)?;
        return r.call(Op::WriteFile { path: r.path.clone(), data: Bytes(bytes) }).await;
    }
    blocking(move || omega_core::fs::write_file_base64(&path, &data)).await
}

#[tauri::command]
pub async fn create_dir(window: tauri::WebviewWindow, path: String) -> Result<(), String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::CreateDir { root: remote_root(window.label(), &r), path: r.path.clone() }).await;
    }
    create_dir_for(window.label(), path)
}

fn create_dir_for(owner: &str, path: String) -> Result<(), String> {
    create_dir_in(owner_root(owner).as_deref(), &path)
}

#[tauri::command]
pub async fn rename_path(window: tauri::WebviewWindow, from: String, to: String) -> Result<(), String> {
    match (remote::of(&from), remote::of(&to)) {
        (Some(a), Some(b)) if a.conn == b.conn => a.call(Op::Rename { root: remote_root(window.label(), &a), from: a.path.clone(), to: b.path }).await,
        (None, None) => {
            rename_path_for(window.label(), from.clone(), to.clone())?;
            crate::history::renamed(&from, &to);
            Ok(())
        }
        // Moving between this computer and a server (or two servers) isn't a rename.
        _ => Err("fs:other_device".into()),
    }
}

fn rename_path_for(owner: &str, from: String, to: String) -> Result<(), String> {
    rename_in(owner_root(owner).as_deref(), &from, &to)
}

fn copy_into_for(owner: &str, sources: Vec<String>, dir: String) -> Result<Vec<String>, String> {
    copy_into_in(owner_root(owner).as_deref(), sources, &dir)
}

/// Copies files and folders into `dir`, under a free name each; returns the new paths (#299).
#[tauri::command]
pub async fn copy_into(window: tauri::WebviewWindow, sources: Vec<String>, dir: String) -> Result<Vec<String>, String> {
    if let Some(r) = remote::of(&dir) {
        let mut on_server = Vec::new();
        for s in &sources {
            match remote::of(s) {
                Some(sr) if sr.conn == r.conn => on_server.push(sr.path),
                // Copying across machines would need an upload; not supported yet.
                _ => return Err("fs:other_device".into()),
            }
        }
        let out: Vec<String> = r.call(Op::CopyInto { root: remote_root(window.label(), &r), sources: on_server, dir: r.path.clone() }).await?;
        return Ok(out.iter().map(|p| r.local(p)).collect());
    }
    if sources.iter().any(|s| remote::of(s).is_some()) {
        return Err("fs:other_device".into());
    }
    let owner = window.label().to_string();
    blocking(move || copy_into_for(&owner, sources, dir)).await
}

/// Writes base64 bytes as a new file `name` in `dir` (a free name if taken); returns its path.
#[tauri::command]
pub async fn create_file_base64(window: tauri::WebviewWindow, dir: String, name: String, data: String) -> Result<String, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD.decode(data).map_err(err)?;
    if let Some(r) = remote::of(&dir) {
        let p: String = r.call(Op::CreateFileBytes { root: remote_root(window.label(), &r), dir: r.path.clone(), name, data: Bytes(bytes) }).await?;
        return Ok(r.local(&p));
    }
    create_file_bytes_in(owner_root(window.label()).as_deref(), &dir, &name, &bytes)
}

#[tauri::command]
pub async fn delete_path(path: String) -> Result<(), String> {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::Delete { path: r.path.clone() }).await;
    }
    blocking(move || omega_core::fs::delete_path(&path)).await
}

#[tauri::command]
pub async fn path_exists(path: String) -> bool {
    if let Some(r) = remote::of(&path) {
        return r.call(Op::Exists { path: r.path.clone() }).await.unwrap_or(false);
    }
    omega_core::fs::path_exists(&path)
}

#[tauri::command]
pub fn home_dir() -> String {
    crate::env::norm(crate::env::home())
}

/// All files below `root` (relative paths), skipping VCS/dependency/build folders. Capped for huge trees.
#[tauri::command]
pub async fn list_files(root: String) -> Result<Vec<String>, String> {
    if let Some(r) = remote::of(&root) {
        return r.call(Op::ListFiles { root: r.path.clone() }).await;
    }
    blocking(move || Ok(collect_files(&root, 50_000))).await
}

// ------------------------------------------------------------------ file watcher

/// One watcher per window, on that window's project: a local one, or a watch id on an agent.
enum Watch {
    Local(#[allow(dead_code)] notify::RecommendedWatcher),
    Remote(#[allow(dead_code)] remote::WatchHandle),
}

static WATCHERS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, Watch>>> = std::sync::LazyLock::new(Default::default);

/// The project folder open in a window.
pub fn root_of(owner: &str) -> Option<PathBuf> {
    owner_root(owner)
}

/// The window is gone: stops its watcher and forgets its project.
pub fn forget_window(owner: &str) {
    if let Ok(mut w) = WATCHERS.lock() {
        w.remove(owner);
    }
    if let Ok(mut r) = ROOTS.lock() {
        r.remove(owner);
    }
}

#[derive(Serialize, Clone)]
pub(crate) struct FsChanged {
    pub dirs: Vec<String>,
    pub files: Vec<String>,
}

/// Watches the open folder recursively and emits `fs-changed` (debounced) with
///  - `dirs`: parent directories of created/removed/renamed entries, so the explorer can reload
///    exactly those folders, and
///  - `files`: every file whose content or existence changed (e.g. to recompile LaTeX when an
///    included file was edited outside the editor).
/// Changes inside HIDDEN folders (.git, node_modules, target, …) are ignored.
/// Calling it again replaces the previous watch; `None` stops watching. A remote folder is
/// watched by its agent, which sends the same batches.
#[tauri::command]
pub async fn watch_dir(app: tauri::AppHandle, window: tauri::WebviewWindow, path: Option<String>) -> Result<(), String> {
    let owner = window.label().to_string();
    crate::windows::set_root(&app, &owner, path.as_deref());
    // Dropping the old entry stops its watcher (locally) or unwatches it on the agent.
    WATCHERS.lock().map_err(err)?.remove(&owner);
    if let Ok(mut roots) = ROOTS.lock() {
        match &path {
            Some(p) => roots.insert(owner.clone(), PathBuf::from(p)),
            None => roots.remove(&owner),
        };
    }
    let Some(path) = path else { return Ok(()) };
    let watch = match remote::of(&path) {
        Some(r) => Watch::Remote(r.watch(app.clone(), owner.clone()).await?),
        None => Watch::Local(watch_local(app, owner.clone(), path.clone())?),
    };
    // A newer watch_dir for this window may have run while the agent answered; that one wins.
    let current = ROOTS.lock().ok().and_then(|r| r.get(&owner).cloned());
    if current == Some(PathBuf::from(&path)) {
        WATCHERS.lock().map_err(err)?.insert(owner, watch);
    }
    Ok(())
}

fn watch_local(app: tauri::AppHandle, owner: String, path: String) -> Result<notify::RecommendedWatcher, String> {
    use notify::EventKind;
    use std::collections::BTreeSet;
    use std::sync::mpsc;
    use std::time::Duration;

    // (path, structural): structural = created/removed/renamed, i.e. the parent listing changed.
    let (tx, rx) = mpsc::channel::<(PathBuf, bool)>();
    let root = PathBuf::from(&path);
    let watcher = watch_tree(Path::new(&path), move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        let structural = matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_)));
        if !structural && !matches!(ev.kind, EventKind::Modify(_)) {
            return; // access events etc.
        }
        for p in ev.paths {
            if hidden_below(&root, &p) {
                continue;
            }
            let _ = tx.send((p, structural));
        }
    })?;

    std::thread::spawn(move || {
        // Blocks until the first change; ends when the watcher (sender) is dropped.
        while let Ok(first) = rx.recv() {
            let (mut dirs, mut files) = (BTreeSet::new(), BTreeSet::new());
            let mut add = |(p, structural): (PathBuf, bool)| {
                if structural {
                    if let Some(parent) = p.parent() {
                        dirs.insert(crate::env::norm(parent));
                    }
                }
                files.insert(crate::env::norm(&p));
            };
            add(first);
            // Collect until 250 ms of quiet, but flush at least every second during long bursts.
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(x) => add(x),
                    Err(_) => break,
                }
            }
            crate::windows::emit(&app, &owner, "fs-changed", FsChanged { dirs: dirs.into_iter().collect(), files: files.into_iter().collect() });
        }
    });
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    // The commands are async (a remote path waits for the server); local paths run these.
    fn list_dir(p: String) -> Result<Vec<Entry>, String> {
        omega_core::fs::list_dir(&p)
    }
    fn delete_path(p: String) -> Result<(), String> {
        omega_core::fs::delete_path(&p)
    }
    fn write_file_base64(p: String, d: String) -> Result<(), String> {
        omega_core::fs::write_file_base64(&p, &d)
    }
    fn read_file(p: String) -> Result<String, String> {
        omega_core::fs::read_file(&p)
    }
    fn file_info(p: String) -> Result<FileInfo, String> {
        omega_core::fs::file_info(&p)
    }
    fn read_file_head(p: String) -> Result<FileHead, String> {
        omega_core::fs::read_file_head(&p)
    }
    fn write_file(p: String, c: String) -> Result<(), String> {
        omega_core::fs::write_file(&p, c.as_bytes())
    }
    use std::io::Write;

    #[test]
    fn only_folders_inside_the_project_are_skipped() {
        let root = Path::new("/home/me/build/target/app");
        assert!(!hidden_below(root, &root.join("src/main.rs")));
        assert!(hidden_below(root, &root.join("target/debug/x")));
        assert!(hidden_below(root, &root.join("sub/node_modules/a.js")));
    }

    #[test]
    fn create_file_keeps_existing_content() {
        let dir = std::env::temp_dir().join(format!("omega-create-file-{}", std::process::id()));
        let file = dir.join("sub/main.c");
        let path = file.to_string_lossy().to_string();
        create_file_for("t", path.clone()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"");
        fs::write(&file, "int main() {}").unwrap();
        assert!(create_file_for("t", path).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "int main() {}");
        fs::remove_dir_all(dir).unwrap();
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().to_string()
    }

    /// A path as the commands return it (forward slashes on Windows).
    fn n(p: &Path) -> String {
        crate::env::norm(p)
    }

    #[test]
    fn list_dir_dirs_first_case_insensitive_hidden_skipped() {
        let t = tempfile::tempdir().unwrap();
        for d in ["zeta", "Alpha", ".git", "node_modules", "target", "src"] {
            fs::create_dir(t.path().join(d)).unwrap();
        }
        for f in ["b.txt", "A.txt", "c.TXT", ".env"] {
            fs::write(t.path().join(f), "").unwrap();
        }
        let out = list_dir(s(t.path())).unwrap();
        let names: Vec<(&str, bool)> = out.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
        assert_eq!(
            names,
            [("Alpha", true), ("src", true), ("zeta", true), (".env", false), ("A.txt", false), ("b.txt", false), ("c.TXT", false)]
        );
        assert_eq!(out[0].path, crate::env::norm(t.path().join("Alpha")));
    }

    #[test]
    fn list_dir_missing_is_err() {
        let t = tempfile::tempdir().unwrap();
        assert!(list_dir(s(&t.path().join("nope"))).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn list_dir_symlinked_dir_is_dir() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
        std::os::unix::fs::symlink(t.path().join("gone"), t.path().join("broken")).unwrap();
        fs::write(t.path().join("a.txt"), "").unwrap();
        let out = list_dir(s(t.path())).unwrap();
        let names: Vec<(&str, bool)> = out.iter().map(|e| (e.name.as_str(), e.is_dir)).collect();
        // The link sorts with the folders; the broken link doesn't crash and shows as a file.
        assert_eq!(names, [("link", true), ("real", true), ("a.txt", false), ("broken", false)]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_files_follows_symlinked_dirs_without_looping() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("real/sub")).unwrap();
        fs::write(r.join("real/sub/x.txt"), "").unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("o.txt"), "").unwrap();
        std::os::unix::fs::symlink(outside.path(), r.join("ext")).unwrap();
        // Loops: a link to the root and a link to its own parent.
        std::os::unix::fs::symlink(r, r.join("real/sub/up")).unwrap();
        std::os::unix::fs::symlink(r.join("real"), r.join("real/self")).unwrap();
        std::os::unix::fs::symlink(r.join("missing"), r.join("broken")).unwrap();
        let out = list_files(s(r)).await.unwrap();
        assert_eq!(out, ["ext/o.txt", "real/sub/x.txt"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_files_includes_symlinked_files() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::write(r.join("a.txt"), "").unwrap();
        std::os::unix::fs::symlink(r.join("a.txt"), r.join("b.txt")).unwrap();
        assert_eq!(list_files(s(r)).await.unwrap(), ["a.txt", "b.txt"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_files_mutual_sibling_links_list_each_file_once() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("a")).unwrap();
        fs::create_dir_all(r.join("b")).unwrap();
        fs::write(r.join("a/x.txt"), "").unwrap();
        fs::write(r.join("b/y.txt"), "").unwrap();
        std::os::unix::fs::symlink(r.join("b"), r.join("a/l")).unwrap();
        std::os::unix::fs::symlink(r.join("a"), r.join("b/l")).unwrap();
        // Real paths win over the links.
        assert_eq!(list_files(s(r)).await.unwrap(), ["a/x.txt", "b/y.txt"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_files_link_and_target_give_each_file_once_deterministically() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("real/sub")).unwrap();
        fs::write(r.join("real/a.txt"), "").unwrap();
        fs::write(r.join("real/sub/b.txt"), "").unwrap();
        std::os::unix::fs::symlink(r.join("real"), r.join("link")).unwrap();
        let first = list_files(s(r)).await.unwrap();
        // The real path wins even though "link" sorts first.
        assert_eq!(first, ["real/a.txt", "real/sub/b.txt"]);
        for _ in 0..5 {
            assert_eq!(list_files(s(r)).await.unwrap(), first);
        }
    }

    #[test]
    fn copy_into_picks_free_names_and_copies_folders() {
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("src"), t.path().join("dst"));
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        fs::write(src.join("sub/deep/x.txt"), "X").unwrap();
        fs::write(src.join("pic.png"), "P").unwrap();
        fs::write(src.join(".env"), "E").unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(dst.join("pic.png"), "old").unwrap();
        let out = copy_into_for("t", vec![s(&src.join("pic.png")), s(&src.join("sub")), s(&src.join(".env"))], s(&dst)).unwrap();
        assert_eq!(out, vec![n(&dst.join("pic (2).png")), n(&dst.join("sub")), n(&dst.join(".env"))]);
        assert_eq!(fs::read_to_string(dst.join("pic.png")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dst.join("pic (2).png")).unwrap(), "P");
        assert_eq!(fs::read_to_string(dst.join("sub/deep/x.txt")).unwrap(), "X");
        // Again: the folder and the dotfile get numbers in front of nothing.
        let out = copy_into_for("t", vec![s(&src.join("sub")), s(&src.join(".env"))], s(&dst)).unwrap();
        assert_eq!(out, vec![n(&dst.join("sub (2)")), n(&dst.join(".env (2)"))]);
        // The source itself stays untouched.
        assert_eq!(fs::read_to_string(src.join("pic.png")).unwrap(), "P");
    }

    #[test]
    fn copy_into_refuses_folder_into_itself() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        fs::create_dir_all(a.join("b")).unwrap();
        assert_eq!(copy_into_for("t", vec![s(&a)], s(&a.join("b"))).unwrap_err(), "fs:into_itself");
        assert_eq!(copy_into_for("t", vec![s(&a)], s(&a)).unwrap_err(), "fs:into_itself");
        // Into its own parent is a duplicate.
        assert_eq!(copy_into_for("t", vec![s(&a)], s(t.path())).unwrap(), vec![n(&t.path().join("a (2)"))]);
    }

    #[test]
    fn rename_path_moves_and_refuses_existing_target() {
        let t = tempfile::tempdir().unwrap();
        let (a, b, c) = (t.path().join("a"), t.path().join("b"), t.path().join("c"));
        fs::write(&a, "A").unwrap();
        fs::write(&b, "B").unwrap();
        let e = rename_path_for("t", s(&a), s(&b)).unwrap_err();
        assert_eq!(e, "fs:exists");
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
        assert_eq!(fs::read_to_string(&b).unwrap(), "B");
        rename_path_for("t", s(&a), s(&c)).unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(&c).unwrap(), "A");
    }

    #[test]
    fn delete_path_file_and_dir_tree() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        delete_path(s(&f)).unwrap();
        assert!(!f.exists());
        let d = t.path().join("d");
        fs::create_dir_all(d.join("x/y")).unwrap();
        fs::write(d.join("x/y/z.txt"), "z").unwrap();
        fs::write(d.join("top.txt"), "t").unwrap();
        delete_path(s(&d)).unwrap();
        assert!(!d.exists());
        assert!(delete_path(s(&d)).is_err());
    }

    #[test]
    fn write_file_base64_decodes_and_rejects_bad_input() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("sub/img.bin");
        write_file_base64(s(&f), "AAEC/w==".into()).unwrap();
        assert_eq!(fs::read(&f).unwrap(), [0u8, 1, 2, 255]);
        let bad = t.path().join("bad/x.bin");
        assert!(write_file_base64(s(&bad), "not base64!!".into()).is_err());
        assert!(!bad.exists());
        assert!(!t.path().join("bad").exists(), "no parent dir created on decode error");
    }

    #[tokio::test]
    async fn list_files_skips_dot_dirs_keeps_github_sorted_relative() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        for d in ["src/nested", ".github/workflows", ".git", ".vscode", "node_modules/pkg", "target/debug", "build"] {
            fs::create_dir_all(r.join(d)).unwrap();
        }
        for f in [
            "z.txt",
            "a.txt",
            ".env",
            "src/main.rs",
            "src/nested/deep.rs",
            ".github/workflows/ci.yml",
            ".git/HEAD",
            ".vscode/settings.json",
            "node_modules/pkg/index.js",
            "target/debug/omega",
            "build/out.o",
        ] {
            fs::write(r.join(f), "").unwrap();
        }
        let out = list_files(s(r)).await.unwrap();
        assert_eq!(out, [".env", ".github/workflows/ci.yml", "a.txt", "src/main.rs", "src/nested/deep.rs", "z.txt"]);
    }

    #[test]
    fn collect_files_sorts_when_capped() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("a")).unwrap();
        // The walk lists the files of a folder before its subfolders, so an unsorted result is
        // ["b.txt", "a/z.txt"].
        for f in ["b.txt", "a/z.txt"] {
            fs::write(r.join(f), "").unwrap();
        }
        assert_eq!(collect_files(&s(r), 2), ["a/z.txt", "b.txt"]);
    }

    #[test]
    fn file_errors_are_codes() {
        let t = tempfile::tempdir().unwrap();
        let bin = t.path().join("data.bin");
        fs::write(&bin, [0xff, 0xfe, 0x00]).unwrap();
        assert_eq!(read_file(s(&bin)).unwrap_err(), "fs:not_utf8");
        assert_eq!(read_file(s(&t.path().join("nope"))).unwrap_err(), "fs:not_found");
        assert_eq!(read_file(s(t.path())).unwrap_err(), "fs:is_dir");
        assert_eq!(create_file_for("t", s(&bin)).unwrap_err(), "fs:exists");
        #[cfg(unix)]
        {
            let link = t.path().join("broken-link");
            std::os::unix::fs::symlink(t.path().join("gone"), &link).unwrap();
            assert_eq!(create_file_for("t", s(&link)).unwrap_err(), "fs:exists");
        }
    }

    fn sparse(path: &Path, head: &[u8], len: u64) {
        fs::write(path, head).unwrap();
        fs::OpenOptions::new().write(true).open(path).unwrap().set_len(len).unwrap();
    }

    #[test]
    fn read_file_stops_at_the_limit() {
        let t = tempfile::tempdir().unwrap();
        let (fits, big) = (t.path().join("fits.log"), t.path().join("big.log"));
        sparse(&fits, b"ok", MAX_TEXT_FILE);
        sparse(&big, b"ok", MAX_TEXT_FILE + 1);
        assert_eq!(read_file(s(&fits)).unwrap().len() as u64, MAX_TEXT_FILE);
        assert_eq!(read_file(s(&big)).unwrap_err(), "fs:too_large");
        assert!(!file_info(s(&fits)).unwrap().too_large);
        let info = file_info(s(&big)).unwrap();
        assert!(info.too_large);
        assert_eq!(info.size, MAX_TEXT_FILE + 1);
    }

    #[test]
    fn tiers_change_exactly_at_8_and_64_mib() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f.log");
        let tier = |len: u64| {
            sparse(&f, b"x", len);
            let i = file_info(s(&f)).unwrap();
            (i.too_large, i.preview)
        };
        assert_eq!(tier(MAX_TEXT_FILE), (false, false));
        assert_eq!(tier(MAX_TEXT_FILE + 1), (true, false));
        assert_eq!(tier(MAX_LARGE_FILE), (true, false));
        assert_eq!(tier(MAX_LARGE_FILE + 1), (true, true));
    }

    #[test]
    fn large_read_takes_64_mib_and_refuses_one_byte_more() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f.log");
        fs::write(&f, vec![b'a'; MAX_LARGE_FILE as usize]).unwrap();
        assert_eq!(read_large(&s(&f)).unwrap().len() as u64, MAX_LARGE_FILE);
        assert_eq!(read_file(s(&f)).unwrap_err(), "fs:too_large");
        fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"a").unwrap();
        assert_eq!(read_large(&s(&f)).unwrap_err(), "fs:too_large");
    }

    #[test]
    fn large_read_keeps_bytes_and_refuses_binary() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "\u{feff}a\r\nä\r\n").unwrap();
        assert_eq!(read_large(&s(&f)).unwrap(), "\u{feff}a\r\nä\r\n".as_bytes());
        fs::write(&f, b"a\0b").unwrap();
        assert_eq!(read_large(&s(&f)).unwrap_err(), "fs:not_utf8");
        fs::write(&f, [b'a', 0xff]).unwrap();
        assert_eq!(read_large(&s(&f)).unwrap_err(), "fs:not_utf8");
        assert_eq!(read_large(&s(t.path())).unwrap_err(), "fs:is_dir");
        #[cfg(unix)]
        assert_eq!(read_large("/dev/zero").unwrap_err(), "fs:not_utf8");
    }

    #[cfg(unix)]
    #[test]
    fn read_view_returns_binary_and_enforces_the_limit() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("a.png");
        fs::write(&file, [0x89, 0, 0xff, 0x50]).unwrap();
        assert_eq!(read_view(&s(&file), 4).unwrap(), vec![0x89, 0, 0xff, 0x50]);
        assert_eq!(read_view(&s(&file), 3).unwrap_err(), "fs:too_large");
        assert_eq!(read_view(&s(t.path()), 4).unwrap_err(), "fs:is_dir");
        assert_eq!(read_view(&s(&t.path().join("nope.png")), 4).unwrap_err(), "fs:not_found");
    }

    fn stamp(p: &Path) -> (u64, u64) {
        let m = fs::metadata(p).unwrap();
        (m.len(), modified_ms(&m))
    }

    #[test]
    fn read_range_returns_the_piece_and_stops_at_the_end() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("a.pdf");
        fs::write(&file, b"0123456789").unwrap();
        let (size, time) = stamp(&file);
        assert_eq!(read_range(&s(&file), 2, 3, 8, size, time).unwrap(), b"234");
        assert_eq!(read_range(&s(&file), 8, 5, 8, size, time).unwrap(), b"89");
        assert!(read_range(&s(&file), 50, 5, 8, size, time).unwrap().is_empty());
        assert_eq!(read_range(&s(&file), 0, 9, 8, size, time).unwrap_err(), "fs:too_large");
        assert_eq!(read_range(&s(t.path()), 0, 1, 8, size, time).unwrap_err(), "fs:is_dir");
        assert_eq!(read_range(&s(&t.path().join("nope.pdf")), 0, 1, 8, size, time).unwrap_err(), "fs:not_found");
    }

    #[test]
    fn read_range_refuses_another_version_of_the_file() {
        let t = tempfile::tempdir().unwrap();
        let file = t.path().join("a.pdf");
        fs::write(&file, b"0123456789").unwrap();
        let (size, time) = stamp(&file);
        // Same size, rewritten in place: only the time differs.
        fs::write(&file, b"abcdefghij").unwrap();
        let f = fs::OpenOptions::new().write(true).open(&file).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(time + 5000)).unwrap();
        assert_eq!(read_range(&s(&file), 0, 4, 8, size, time).unwrap_err(), "fs:changed");
        // Larger, with the old time.
        fs::write(&file, b"0123456789AB").unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(time)).unwrap();
        assert_eq!(read_range(&s(&file), 0, 4, 8, size, time).unwrap_err(), "fs:changed");
    }

    #[cfg(unix)]
    #[test]
    fn read_range_refuses_a_fifo_without_blocking() {
        let t = tempfile::tempdir().unwrap();
        let fifo = t.path().join("pipe.pdf");
        let c = std::ffi::CString::new(s(&fifo)).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(read_range(&s(&fifo), 0, 1, 8, 0, 0).unwrap_err(), "fs:not_file");
    }

    #[cfg(unix)]
    #[test]
    fn read_view_refuses_a_fifo_without_blocking() {
        let t = tempfile::tempdir().unwrap();
        let fifo = t.path().join("pipe.png");
        let c = std::ffi::CString::new(s(&fifo)).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(read_view(&s(&fifo), 4).unwrap_err(), "fs:not_file");
    }

    #[cfg(unix)]
    #[test]
    fn read_limited_bounds_files_without_a_size() {
        assert_eq!(read_limited("/dev/zero", 1024).unwrap_err(), "fs:too_large");
        assert!(!file_info("/dev/zero".into()).unwrap().too_large);
        assert_eq!(read_head("/dev/zero", 1024).err().unwrap(), "fs:not_utf8");
    }

    #[test]
    fn head_of_a_1_gb_sparse_file_is_bounded() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("huge.log");
        let line = "log line\n".repeat(200_000);
        sparse(&f, line.as_bytes(), 1024 * 1024 * 1024);
        let head = read_file_head(s(&f)).unwrap();
        assert_eq!(head.text.len() as u64, HEAD_BYTES);
        assert_eq!(head.size, 1024 * 1024 * 1024);
        assert_eq!(read_file(s(&f)).unwrap_err(), "fs:too_large");
    }

    #[test]
    fn head_cuts_before_a_split_character_and_refuses_binary() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("a.txt");
        fs::write(&f, "aä").unwrap();
        assert_eq!(read_head(&s(&f), 2).unwrap().text, "a");
        fs::write(&f, [b'a', 0xff, b'b']).unwrap();
        assert_eq!(read_head(&s(&f), 3).err().unwrap(), "fs:not_utf8");
        fs::write(&f, b"a\0b").unwrap();
        assert_eq!(read_head(&s(&f), 3).err().unwrap(), "fs:not_utf8");
        assert_eq!(read_head(&s(t.path()), 3).err().unwrap(), "fs:is_dir");
    }

    #[cfg(unix)]
    #[test]
    fn rename_path_refuses_dangling_symlink_target() {
        let t = tempfile::tempdir().unwrap();
        let (a, link) = (t.path().join("a"), t.path().join("broken-link"));
        fs::write(&a, "A").unwrap();
        std::os::unix::fs::symlink(t.path().join("gone"), &link).unwrap();
        assert_eq!(rename_path_for("t", s(&a), s(&link)).unwrap_err(), "fs:exists");
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn new_entries_through_a_link_out_of_the_project_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let (root, outside) = (t.path().join("proj"), t.path().join("outside"));
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("ext")).unwrap();
        let err = Err("fs:outside_project".to_string());
        assert_eq!(check_new_entry_in(&root, &root.join("ext/x")), err);
        assert_eq!(check_new_entry_in(&root, &root.join("ext/new/deeper/x")), err);
        assert_eq!(check_new_entry_in(&root, &root.join("sub/../../outside/x")), err);
        assert_eq!(check_new_entry_in(&root, &root.join("sub/x")), Ok(()));
        assert_eq!(check_new_entry_in(&root, &root.join("new/deeper/x")), Ok(()));
        // Explicit paths outside the project (Save As elsewhere) stay allowed.
        assert_eq!(check_new_entry_in(&root, &outside.join("x")), Ok(()));

        // Through the commands, with the project root set like watch_dir does.
        ROOTS.lock().unwrap().insert("test-owner".into(), root.clone());
        ROOTS.lock().unwrap().insert("test-other".into(), outside.clone());
        assert_eq!(create_file_for("test-owner", s(&root.join("ext/x"))), err);
        // Only the calling window's project counts.
        assert_eq!(check_new_entry("test-other", &root.join("ext/x")), Ok(()));
        assert_eq!(create_dir_for("test-owner", s(&root.join("ext/d"))), err);
        fs::write(root.join("a.txt"), "A").unwrap();
        assert_eq!(rename_path_for("test-owner", s(&root.join("a.txt")), s(&root.join("ext/a.txt"))), err);
        assert!(!outside.join("x").exists() && !outside.join("d").exists() && !outside.join("a.txt").exists());
        create_file_for("test-owner", s(&root.join("sub/ok.txt"))).unwrap();
        // Saving an existing file through the link stays allowed.
        fs::write(outside.join("linked.txt"), "old").unwrap();
        write_file(s(&root.join("ext/linked.txt")), "new".into()).unwrap();
        assert_eq!(fs::read_to_string(outside.join("linked.txt")).unwrap(), "new");
        forget_window("test-owner");
        forget_window("test-other");
    }
}
