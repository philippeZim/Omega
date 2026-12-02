//! Private working folders for files whose language the user chose by hand (Code mode). Compilers
//! that insist on a file extension get a copy here, and build output lands here, so nothing is
//! written into the project. The base folder has a random name and mode 0700, is created
//! atomically (never reused if it already exists) and is removed when the app exits. Each source
//! file has three folders: `run` (copy plus links to its neighbours), `bin` (build output, never
//! any links, so a compiler can't write through one) and `lsp` (the language server's copy).
//! Everything sits below a folder per window, so two windows never share a copy or a server's
//! index, and closing or reloading one removes only its own.
//!
//! A running Omega holds a lock on `.lock` in its base folder. After a crash the lock is gone, and
//! the next start removes the leftover folder (see `sweep_in`).
use crate::env::norm;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The base folder and the lock that marks it as in use for as long as this process lives.
static BASE: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

const LOCK: &str = ".lock";
/// A lock file this young may belong to a start that hasn't taken the lock yet.
const MIN_STALE_AGE: Duration = Duration::from_secs(600);

/// Entries linked next to a run copy at most (a huge folder must not stall every Run).
const MAX_LINKS: usize = 2000;

fn create_private(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    fs::create_dir(dir)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Creates a new private folder in `parent`. An existing name is never taken over.
fn new_base(parent: &Path) -> Result<PathBuf, String> {
    for _ in 0..8 {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|e| e.to_string())?;
        let dir = parent.join(format!("omega-lang-{}", hex(&id)));
        match create_private(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free temp folder".into())
}

/// The per-user runtime folder where there is one; the temp folder is shared on some systems,
/// which the random name and mode 0700 account for.
fn parent_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(std::env::temp_dir)
}

fn lock_base(dir: &Path) -> Result<File, String> {
    let lock = OpenOptions::new().write(true).create_new(true).open(dir.join(LOCK)).map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| e.to_string())?;
    Ok(lock)
}

fn base() -> Result<PathBuf, String> {
    let mut slot = BASE.lock().map_err(|e| e.to_string())?;
    if let Some((dir, _)) = slot.as_ref().filter(|(d, _)| d.is_dir()) {
        return Ok(dir.clone());
    }
    let dir = new_base(&parent_dir())?;
    let lock = lock_base(&dir)?;
    *slot = Some((dir.clone(), lock));
    Ok(dir)
}

/// `omega-lang-` and the 32 lowercase hex digits `new_base` gives it, nothing else.
#[cfg(unix)]
fn is_base_name(name: &str) -> bool {
    name.strip_prefix("omega-lang-").is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

/// Whether `dir` is a leftover of a process that is gone. Anything uncertain counts as in use: a
/// young folder or lock file, another owner, a link, or a lock someone holds.
#[cfg(unix)]
fn is_stale(dir: &Path, uid: u32, min_age: Duration) -> bool {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let Ok(meta) = fs::symlink_metadata(dir) else { return false };
    if !meta.file_type().is_dir() || meta.uid() != uid {
        return false;
    }
    let lock = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(dir.join(LOCK)) {
        Ok(lock) => lock,
        // An exiting Omega removed its lock, and a language server wrote into the folder after
        // that. A start creates the lock right after the folder, so an old folder without one is
        // nobody's.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return meta.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age >= min_age);
        }
        Err(_) => return false,
    };
    let Ok(info) = lock.metadata() else { return false };
    if !info.file_type().is_file() || info.uid() != uid {
        return false;
    }
    let old = info.modified().ok().and_then(|m| m.elapsed().ok()).is_some_and(|age| age >= min_age);
    // Dropping `lock` afterwards releases it; a holder keeps its own lock, so this fails for it.
    old && lock.try_lock().is_ok()
}

/// Removes leftover base folders in `parent`. Only in a folder others can't rename things in: our
/// own, or a sticky one like /tmp. `remove_dir_all` doesn't follow the links inside.
#[cfg(unix)]
fn sweep_in(parent: &Path, min_age: Duration) {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and can't fail.
    let uid = unsafe { libc::geteuid() };
    let Ok(meta) = fs::metadata(parent) else { return };
    if meta.uid() != uid && meta.mode() & 0o1000 == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(parent) else { return };
    for e in entries.flatten() {
        if e.file_name().to_str().is_some_and(is_base_name) && is_stale(&e.path(), uid, min_age) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// At startup: folders a crashed Omega left behind. On Windows there is no such sweep.
pub fn sweep_stale() {
    #[cfg(unix)]
    sweep_in(&parent_dir(), MIN_STALE_AGE);
}

/// The folder of one source file below `base`. Only `run` ever holds links: the language server
/// must not see the project's build files, and build output must not land on a link.
fn file_dir(base: &Path, file: &str, part: &str) -> Result<PathBuf, String> {
    let id = hex(&Sha256::digest(file.as_bytes())[..12]);
    let dir = base.join(id).join(part);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// A plain file name: no separators, no leading dot or dash, nothing a shell would act on.
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && !name.starts_with(['.', '-']) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
}

/// A plain file name, or one below folders of plain names (a Java copy sits in its package path).
fn valid_rel(rel: &str) -> bool {
    rel.len() <= 255 && rel.split('/').all(valid_name)
}

fn part_name(part: &str) -> Result<&str, String> {
    if matches!(part, "run" | "bin" | "lsp") { Ok(part) } else { Err("invalid folder".into()) }
}

/// Replaces the links of an earlier run with links to what lies next to the source now, so
/// relative imports of the copy resolve to the real files.
#[cfg(unix)]
fn link_siblings(dir: &Path, source: &Path, copy_name: &str) {
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    let Some(parent) = source.parent() else { return };
    let Ok(entries) = fs::read_dir(parent) else { return };
    for e in entries.flatten().take(MAX_LINKS) {
        let name = e.file_name();
        // No hidden entries: tools keep their build state there (`.scala-build`), and it must not
        // be written through a link into the project.
        let hidden = name.as_encoded_bytes().first() == Some(&b'.');
        if hidden || name == copy_name || e.path() == source || dir.join(&name).symlink_metadata().is_ok() {
            continue;
        }
        let _ = std::os::unix::fs::symlink(e.path(), dir.join(&name));
    }
}

#[cfg(not(unix))]
fn link_siblings(_dir: &Path, _source: &Path, _copy_name: &str) {}

fn copy_into(dir: &Path, file: &str, name: &str, link: bool) -> Result<PathBuf, String> {
    // Links only ever go next to a flat copy in `run`, so a package path never passes through one.
    if !(valid_name(name) || (!link && valid_rel(name))) {
        return Err("invalid file name".into());
    }
    let data = crate::fs::read_limited(file, crate::fs::MAX_TEXT_FILE)?;
    let target = dir.join(name);
    let parent = target.parent().ok_or("invalid file name")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    // A new file under a random name (`create_new` never follows a link), then a rename, which
    // replaces a link at the target instead of writing through it.
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!(".omega-tmp-{}", hex(&id)));
    let mut out = OpenOptions::new().write(true).create_new(true).open(&tmp).map_err(|e| e.to_string())?;
    if let Err(e) = out.write_all(&data).and_then(|()| fs::rename(&tmp, &target)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if link {
        link_siblings(dir, Path::new(file), name);
    }
    Ok(target)
}

/// A language server indexes its whole folder: an earlier copy (the public class was renamed, the
/// language changed) would be a duplicate of this one. Hidden state and clangd's flags stay.
fn drop_other_sources(dir: &Path, keep: &str) {
    drop_sources_in(dir, &dir.join(keep), true);
}

fn drop_sources_in(dir: &Path, keep: &Path, top: bool) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name();
        if name.as_encoded_bytes().first() == Some(&b'.') {
            continue;
        }
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() {
            drop_sources_in(&e.path(), keep, false);
            let _ = fs::remove_dir(e.path()); // only if it's empty now
        } else if kind.is_file() && e.path() != keep && !(top && (name == "compile_flags.txt" || name == "project.scala")) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// The private folder for `file` (`part`: "run", "bin" or "lsp").
#[tauri::command]
pub async fn lang_workdir(window: tauri::WebviewWindow, file: String, part: String) -> Result<String, String> {
    // A file on an SSH server builds in a folder on that server (#314).
    if let Some(r) = crate::remote::of(&file) {
        let id = hex(&Sha256::digest(file.as_bytes())[..12]);
        return crate::remote::procs::work_dir(window.label(), &r, &id, part_name(&part)?).await;
    }
    Ok(norm(file_dir(&base()?.join(window.label()), &file, part_name(&part)?)?))
}

/// Copies `file` as `name` into its private folder and returns the copy's path. With `link`, what
/// lies next to the file is linked beside the copy.
#[tauri::command]
pub async fn lang_copy(window: tauri::WebviewWindow, file: String, part: String, name: String, link: bool) -> Result<String, String> {
    if let Some(r) = crate::remote::of(&file) {
        if !valid_rel(&name) {
            return Err("invalid name".into());
        }
        let id = hex(&Sha256::digest(file.as_bytes())[..12]);
        let dir = crate::remote::procs::work_dir(window.label(), &r, &id, part_name(&part)?).await?;
        let to = format!("{dir}/{name}");
        let bytes = r.call_bytes(omega_core::proto::Op::ReadView { path: r.path.clone() }).await?;
        let dest = crate::remote::of(&to).ok_or("invalid folder")?;
        dest.call::<()>(omega_core::proto::Op::WriteFile { path: dest.path.clone(), data: omega_core::proto::Bytes(bytes) }).await?;
        return Ok(to);
    }
    let dir = file_dir(&base()?.join(window.label()), &file, part_name(&part)?)?;
    let copy = copy_into(&dir, &file, &name, link)?;
    if part == "lsp" {
        drop_other_sources(&dir, &name);
    }
    Ok(norm(copy))
}

/// Moves a window's folder out of the way at once, so its next page starts with a fresh one. The
/// caller deletes the returned folder after ending the processes that work in it.
fn detach_in(base: &Path, owner: &str) -> Option<PathBuf> {
    let from = base.join(owner);
    from.symlink_metadata().ok()?;
    let mut id = [0u8; 8];
    getrandom::fill(&mut id).ok()?;
    let to = base.join(format!(".gone-{}", hex(&id)));
    fs::rename(from, &to).ok()?;
    Some(to)
}

/// The window closes or reloads: takes its private folder away (see `detach_in`).
pub fn detach_window(owner: &str) -> Option<PathBuf> {
    let slot = BASE.lock().ok()?;
    detach_in(&slot.as_ref()?.0, owner)
}

pub fn cleanup() {
    if let Ok(mut slot) = BASE.lock() {
        if let Some((dir, _lock)) = slot.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_only_loses_its_own_copies() {
        let base = tempfile::tempdir().unwrap();
        let source = base.path().join("prog");
        fs::write(&source, "x").unwrap();
        let file = source.to_str().unwrap();
        let a = file_dir(&base.path().join("main"), file, "lsp").unwrap();
        let b = file_dir(&base.path().join("w-b"), file, "lsp").unwrap();
        assert_ne!(a, b, "the same file in two windows has two folders");
        fs::write(a.join("copy"), "a").unwrap();
        fs::write(b.join("copy"), "b").unwrap();
        let gone = detach_in(base.path(), "main").unwrap();
        assert!(!a.exists());
        assert_eq!(fs::read_to_string(b.join("copy")).unwrap(), "b");
        // The reloaded page gets a clean folder, while the old one waits for its processes to end.
        let again = file_dir(&base.path().join("main"), file, "lsp").unwrap();
        assert!(!again.join("copy").exists());
        assert!(gone.is_dir());
        assert!(detach_in(base.path(), "w-none").is_none());
    }

    #[test]
    fn names_cannot_leave_the_folder_or_read_as_options() {
        for bad in ["", "../x", "a/b", "a\\b", ".hidden", "-rf", "a b", "a;b", "a\nb"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
        for ok in ["OmegaMain.java", "omega_main.ts", "main.sc"] {
            assert!(valid_name(ok));
        }
    }

    #[test]
    fn a_new_base_is_private_and_never_an_existing_folder() {
        let parent = tempfile::tempdir().unwrap();
        let (a, b) = (new_base(parent.path()).unwrap(), new_base(parent.path()).unwrap());
        assert_ne!(a, b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn a_copy_replaces_a_planted_link_instead_of_writing_through_it() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("prog");
        fs::write(&source, "new").unwrap();
        let dir = root.path().join("work");
        fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        {
            let victim = root.path().join("victim");
            fs::write(&victim, "keep").unwrap();
            std::os::unix::fs::symlink(&victim, dir.join("main.ts")).unwrap();
            let copy = copy_into(&dir, source.to_str().unwrap(), "main.ts", false).unwrap();
            assert_eq!(fs::read_to_string(copy).unwrap(), "new");
            assert_eq!(fs::read_to_string(victim).unwrap(), "keep");
        }
    }

    #[cfg(unix)]
    #[test]
    fn siblings_are_linked_and_stale_links_go() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("prog"), "x").unwrap();
        fs::write(src.join("helper.ts"), "y").unwrap();
        let dir = root.path().join("work");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(root.path().join("gone"), dir.join("stale")).unwrap();
        copy_into(&dir, src.join("prog").to_str().unwrap(), "omega_main.ts", true).unwrap();
        assert_eq!(fs::read_to_string(dir.join("helper.ts")).unwrap(), "y");
        assert!(dir.join("stale").symlink_metadata().is_err());
        assert!(dir.join("prog").symlink_metadata().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_temp_name_is_not_written_through() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("prog"), "new").unwrap();
        let victim = root.path().join("bashrc");
        fs::write(&victim, "keep").unwrap();
        // What a repository could ship next to the file, and what the old temp name was.
        std::os::unix::fs::symlink(&victim, src.join(".omega_main.js.tmp")).unwrap();
        let dir = root.path().join("work");
        fs::create_dir(&dir).unwrap();
        for _ in 0..2 {
            copy_into(&dir, src.join("prog").to_str().unwrap(), "omega_main.js", true).unwrap();
        }
        std::os::unix::fs::symlink(&victim, dir.join(".omega_main.js.tmp")).unwrap();
        copy_into(&dir, src.join("prog").to_str().unwrap(), "omega_main.js", true).unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep");
        assert_eq!(fs::read_to_string(dir.join("omega_main.js")).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn hidden_neighbours_are_not_linked() {
        let root = tempfile::tempdir().unwrap();
        let src = root.path().join("src");
        fs::create_dir_all(src.join(".scala-build")).unwrap();
        fs::write(src.join("prog"), "x").unwrap();
        let dir = root.path().join("work");
        fs::create_dir(&dir).unwrap();
        copy_into(&dir, src.join("prog").to_str().unwrap(), "omega_main.sc", true).unwrap();
        assert!(dir.join(".scala-build").symlink_metadata().is_err());
    }

    #[test]
    fn an_earlier_server_copy_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        for n in ["Old.java", "New.java", "compile_flags.txt", ".bsp"] {
            fs::write(dir.path().join(n), "").unwrap();
        }
        drop_other_sources(dir.path(), "New.java");
        assert!(!dir.path().join("Old.java").exists());
        for n in ["New.java", "compile_flags.txt", ".bsp"] {
            assert!(dir.path().join(n).exists());
        }
    }

    #[test]
    fn a_java_copy_sits_in_its_package_path_and_replaces_the_old_one() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("prog");
        fs::write(&source, "x").unwrap();
        let dir = root.path().join("lsp");
        fs::create_dir(&dir).unwrap();
        fs::create_dir_all(dir.join("old/pkg")).unwrap();
        fs::write(dir.join("old/pkg/Old.java"), "").unwrap();
        let copy = copy_into(&dir, source.to_str().unwrap(), "demo/app/Hello.java", false).unwrap();
        drop_other_sources(&dir, "demo/app/Hello.java");
        assert_eq!(copy, dir.join("demo/app/Hello.java"));
        assert!(copy.exists());
        assert!(!dir.join("old").exists());
    }

    #[test]
    fn a_package_path_cannot_leave_the_folder() {
        for bad in ["../x/A.java", "a/../../A.java", "/etc/A.java", "a//A.java", "a/.hidden/A.java", "a/-x/A.java"] {
            assert!(!valid_rel(bad), "{bad:?}");
        }
        assert!(valid_rel("demo/app/Hello.java"));
    }

    #[test]
    fn a_run_copy_stays_flat() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("prog");
        fs::write(&source, "x").unwrap();
        assert!(copy_into(root.path(), source.to_str().unwrap(), "a/B.java", true).is_err());
        let huge = root.path().join("source.java");
        fs::File::create(&huge).unwrap().set_len(crate::fs::MAX_TEXT_FILE + 1).unwrap();
        assert_eq!(copy_into(root.path(), huge.to_str().unwrap(), "Huge.java", false).unwrap_err(), "fs:too_large");
        assert!(!root.path().join("Huge.java").exists());
    }

    #[cfg(unix)]
    mod sweep {
        use super::*;
        const ID: &str = "0123456789abcdef0123456789abcdef";

        fn base_in(parent: &Path, id: &str) -> PathBuf {
            let dir = parent.join(format!("omega-lang-{id}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(LOCK), "").unwrap();
            dir
        }

        #[test]
        fn a_crashed_processes_folder_goes_without_following_its_links() {
            let parent = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            fs::write(outside.path().join("keep"), "x").unwrap();
            let dir = base_in(parent.path(), ID);
            std::os::unix::fs::symlink(outside.path(), dir.join("link")).unwrap();
            sweep_in(parent.path(), Duration::ZERO);
            assert!(!dir.exists());
            assert!(outside.path().join("keep").exists());
        }

        #[test]
        fn a_folder_in_use_stays() {
            let parent = tempfile::tempdir().unwrap();
            let dir = base_in(parent.path(), ID);
            let held = File::open(dir.join(LOCK)).unwrap();
            held.try_lock().unwrap();
            sweep_in(parent.path(), Duration::ZERO);
            assert!(dir.join(LOCK).exists());
        }

        #[test]
        fn a_young_lock_or_young_folder_without_one_counts_as_in_use() {
            let parent = tempfile::tempdir().unwrap();
            let young = base_in(parent.path(), ID);
            let unlocked = parent.path().join("omega-lang-fedcba9876543210fedcba9876543210");
            fs::create_dir(&unlocked).unwrap();
            sweep_in(parent.path(), Duration::from_secs(3600));
            assert!(young.exists());
            assert!(unlocked.exists());
        }

        #[test]
        fn an_old_folder_whose_lock_went_at_exit_is_removed() {
            let parent = tempfile::tempdir().unwrap();
            let left = parent.path().join("omega-lang-fedcba9876543210fedcba9876543210");
            fs::create_dir(&left).unwrap();
            sweep_in(parent.path(), Duration::ZERO);
            assert!(!left.exists());
        }

        #[test]
        fn other_names_links_and_files_stay() {
            let parent = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let target = base_in(outside.path(), ID);
            std::os::unix::fs::symlink(&target, parent.path().join("omega-lang-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")).unwrap();
            fs::write(parent.path().join("omega-lang-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"), "file").unwrap();
            for name in ["omega-lang-short", "omega-lang-0123456789ABCDEF0123456789ABCDEF", "xomega-lang-0123456789abcdef0123456789abcdef"] {
                fs::create_dir(parent.path().join(name)).unwrap();
                fs::write(parent.path().join(name).join(LOCK), "").unwrap();
            }
            sweep_in(parent.path(), Duration::ZERO);
            assert!(target.join(LOCK).exists());
            assert_eq!(fs::read_dir(parent.path()).unwrap().count(), 5);
        }

        #[test]
        fn a_lock_that_is_a_link_is_not_touched() {
            let parent = tempfile::tempdir().unwrap();
            let other = tempfile::NamedTempFile::new().unwrap();
            let dir = parent.path().join(format!("omega-lang-{ID}"));
            fs::create_dir(&dir).unwrap();
            std::os::unix::fs::symlink(other.path(), dir.join(LOCK)).unwrap();
            sweep_in(parent.path(), Duration::ZERO);
            assert!(dir.exists());
        }
    }
}
