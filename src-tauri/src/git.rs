//! Thin git wrapper: runs the git CLI (uses the user's own config, SSH keys and credential helper).
//! The work is in `omega_core::git`; a repository on an SSH server is handled by its agent (#314).
pub use omega_core::git::*;
use std::path::{Path, PathBuf};
use std::process::Command;

/// git with Omega's PATH and process setup.
fn mk(program: &str) -> Command {
    crate::env::which(program).map(crate::env::command).unwrap_or_else(|| crate::env::command(program))
}

/// The repository's effective hooks folder (honours `core.hooksPath`). `Ok(None)`: not a repository.
/// `Err`: it can't be determined, e.g. a broken config, which callers must treat as unsafe.
pub(crate) fn hooks_dir(root: &str) -> Result<Option<PathBuf>, ()> {
    let out = omega_core::git::git_cmd(&mk, root).args(["-c", "core.fsmonitor=false", "rev-parse", "--git-path", "hooks"]).output().map_err(|_| ())?;
    if out.status.success() {
        let dir = String::from_utf8_lossy(&out.stdout).trim_end_matches(['\r', '\n']).to_string();
        return if dir.is_empty() { Err(()) } else { Ok(Some(Path::new(root).join(dir))) };
    }
    if String::from_utf8_lossy(&out.stderr).contains("not a git repository") {
        return Ok(None);
    }
    Err(())
}

/// The files the repository's local config is read from: those with settings, and everything an
/// `include.path` / `includeIf.*.path` names (also when its condition doesn't apply right now, or
/// the file is empty). A guest who could edit one could set `core.hooksPath` or `core.sshCommand`.
pub(crate) fn config_include_files(root: &str) -> Result<Vec<PathBuf>, ()> {
    let out = omega_core::git::git_cmd(&mk, root).args(["-c", "core.fsmonitor=false", "config", "--local", "--includes", "--list", "--show-origin", "-z"]).output().map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    Ok(parse_config_includes(Path::new(root), &String::from_utf8_lossy(&out.stdout), std::env::var_os("HOME").map(PathBuf::from)))
}

/// `git config --list --show-origin -z`: `file:<path>` NUL `<key>` LF `<value>` NUL, and so on.
fn parse_config_includes(root: &Path, text: &str, home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut parts = text.split('\0');
    while let (Some(origin), Some(entry)) = (parts.next(), parts.next()) {
        let Some(origin) = origin.strip_prefix("file:") else { continue };
        let file = root.join(origin);
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        let key = key.to_ascii_lowercase();
        if !value.is_empty() && (key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path"))) {
            let named = match (value.strip_prefix("~/"), &home) {
                (Some(rest), Some(home)) => home.join(rest),
                _ => file.parent().unwrap_or(root).join(value),
            };
            files.push(named);
        }
        files.push(file);
    }
    files.sort();
    files.dedup();
    files
}


/// Whether a new project at `path` would end up inside a bare repository (see `inside_bare_repo`).
#[tauri::command]
pub async fn git_in_bare_repo(path: String) -> bool {
    match crate::remote::of(&path) {
        // The agent's walk up the folders would need a round trip per folder; git refuses there itself.
        Some(_) => false,
        None => inside_bare_repo(Path::new(&path)),
    }
}

/// Runs `git <args>` in `root`. `git init` is refused in a bare repository: it would put a nested
/// `.git` into it, because `safe.bareRepository=explicit` makes git not see the repository.
#[tauri::command]
pub async fn git(root: String, args: Vec<String>) -> Result<GitOut, String> {
    if let Some(r) = crate::remote::of(&root) {
        return r.call(omega_core::proto::Op::Git { root: r.path.clone(), args }).await;
    }
    tauri::async_runtime::spawn_blocking(move || omega_core::git::git(&mk, &root, args)).await.map_err(|e| e.to_string())?
}

/// Repository status (branch, ahead/behind, changed files). `repo: false` outside a repository.
#[tauri::command]
pub async fn git_status(root: String) -> Result<Status, String> {
    if let Some(r) = crate::remote::of(&root) {
        let mut s: Status = r.call(omega_core::proto::Op::GitStatus { root: r.path.clone() }).await?;
        if s.repo {
            s.top = r.local(&s.top);
        }
        return Ok(s);
    }
    tauri::async_runtime::spawn_blocking(move || status(&mk, &root)).await.map_err(|e| e.to_string())?
}

/// File content at HEAD (None if the file is new / not in HEAD).
#[tauri::command]
pub async fn git_head_file(root: String, path: String) -> Result<Option<String>, String> {
    if let Some(r) = crate::remote::of(&root) {
        let path = crate::remote::of(&path).map(|p| p.path).unwrap_or(path);
        return r.call(omega_core::proto::Op::GitHeadFile { root: r.path.clone(), path }).await;
    }
    tauri::async_runtime::spawn_blocking(move || head_file(&mk, &root, path, crate::fs::MAX_TEXT_FILE)).await.map_err(|e| e.to_string())?
}

/// `git blame` of a file. With `contents` the (unsaved) editor buffer is blamed instead of the
/// file on disk, so line numbers always match the editor. None outside a repository / untracked.
/// `no_textconv` is set for Code Together guests: they can edit `.gitattributes`, which picks the
/// helper a blame would run.
#[tauri::command]
pub async fn git_blame(root: String, path: String, contents: Option<String>, no_textconv: Option<bool>) -> Result<Option<Blame>, String> {
    let no_textconv = no_textconv.unwrap_or(false);
    if let Some(r) = crate::remote::of(&root) {
        let path = crate::remote::of(&path).map(|p| p.path).unwrap_or(path);
        return r.call(omega_core::proto::Op::GitBlame { root: r.path.clone(), path, contents, no_textconv }).await;
    }
    tauri::async_runtime::spawn_blocking(move || blame(&mk, root, path, contents, no_textconv)).await.map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git_cmd(root: &str) -> Command {
        omega_core::git::git_cmd(&mk, root)
    }
    fn quiet_git_cmd(root: &str) -> Command {
        omega_core::git::quiet_git_cmd(&mk, root)
    }

    #[test]
    fn operation_detects_rebase_and_merge() {
        let dir = std::env::temp_dir().join(format!("omega-git-op-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(operation_in(&dir), (None, None));
        std::fs::write(dir.join("MERGE_HEAD"), "abc\n").unwrap();
        assert_eq!(operation_in(&dir), (Some("merge".into()), None));
        std::fs::create_dir(dir.join("rebase-merge")).unwrap();
        std::fs::write(dir.join("rebase-merge/head-name"), "refs/heads/feature/x\n").unwrap();
        assert_eq!(operation_in(&dir), (Some("rebase".into()), Some("feature/x".into())));
        std::fs::remove_dir_all(dir.join("rebase-merge")).unwrap();
        std::fs::remove_file(dir.join("MERGE_HEAD")).unwrap();
        std::fs::create_dir(dir.join("rebase-apply")).unwrap();
        std::fs::write(dir.join("rebase-apply/head-name"), "refs/heads/main\n").unwrap();
        assert_eq!(operation_in(&dir), (Some("rebase-apply".into()), Some("main".into())));
        // `git am` uses rebase-apply/ too: not a rebase, nothing to continue from the branch menu.
        std::fs::write(dir.join("rebase-apply/applying"), "").unwrap();
        assert_eq!(operation_in(&dir), (None, None));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_status_poll_runs_no_hook() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("status-hook");
        run_git(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run_git(&dir, &["add", "a.txt"]);
        run_git(&dir, &["commit", "-q", "-m", "one"]);
        let hooks = dir.join("hooks");
        std::fs::create_dir(&hooks).unwrap();
        let marker = dir.join("hook-ran");
        let hook = hooks.join("post-index-change");
        crate::env::write_test_script(&hook, &format!("#!/bin/sh\ntouch '{}'\n", marker.display()));
        run_git(&dir, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        // A newer mtime makes `git status` refresh and rewrite the index, which fires this hook.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        tauri::async_runtime::block_on(git_status(dir.to_string_lossy().into())).unwrap();
        assert!(!marker.exists(), "the status poll ran a hook");
        // The same status without the guard does fire it, so this test can tell the difference.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git_cmd(dir.to_str().unwrap()).args(["status", "--porcelain"]).output().unwrap();
        assert!(marker.exists(), "plain status should have fired the hook");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn config_includes_are_listed_with_their_origin() {
        let text = "file:.git/config\0core.bare\nfalse\0file:.git/config\0include.path\n../shared.cfg\0file:.git/../shared.cfg\0include.path\nnested.cfg\0file:.git/config\0includeif.gitdir:/x/.path\n~/h.cfg\0command line:\0x.y\nz\0";
        let files = parse_config_includes(Path::new("/r"), text, Some(PathBuf::from("/home/u")));
        for want in ["/r/.git/config", "/r/.git/../shared.cfg", "/r/.git/../nested.cfg", "/home/u/h.cfg"] {
            assert!(files.contains(&PathBuf::from(want)), "{want} in {files:?}");
        }
        assert_eq!(files.len(), 4);
    }

    #[test]
    fn hooks_dir_follows_config_and_fails_closed() {
        let dir = scratch("hooks-dir");
        let root = dir.to_str().unwrap();
        assert_eq!(hooks_dir(root), Ok(None));
        run_git(&dir, &["init", "-q"]);
        assert!(hooks_dir(root).unwrap().unwrap().ends_with(".git/hooks"));
        run_git(&dir, &["config", "core.hooksPath", ".husky"]);
        assert!(hooks_dir(root).unwrap().unwrap().ends_with(".husky"));
        let config = dir.join(".git/config");
        let good = std::fs::read(&config).unwrap();
        std::fs::write(&config, "[broken").unwrap();
        assert_eq!(hooks_dir(root), Err(()));
        std::fs::write(&config, good).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn blame_for_guests_runs_no_textconv_helper() {
        let dir = scratch("blame-textconv");
        let root = dir.to_str().unwrap().to_string();
        run_git(&dir, &["init", "-q"]);
        let marker = dir.join("helper-ran");
        let helper = dir.join("conv.sh");
        let script = format!("#!/bin/sh\ntouch '{}'\ncat \"$1\"\n", marker.display());
        #[cfg(unix)]
        crate::env::write_test_script(&helper, &script);
        #[cfg(not(unix))]
        std::fs::write(&helper, script).unwrap();
        run_git(&dir, &["config", "diff.x.textconv", helper.to_str().unwrap()]);
        std::fs::write(dir.join(".gitattributes"), "*.txt diff=x\n").unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        run_git(&dir, &["add", "a.txt", ".gitattributes"]);
        run_git(&dir, &["commit", "-q", "-m", "one"]);
        let file = dir.join("a.txt").to_str().unwrap().to_string();
        let blame = tauri::async_runtime::block_on(git_blame(root, file, Some("one\n".into()), Some(true))).unwrap();
        assert_eq!(blame.map(|b| b.lines.len()), Some(1));
        assert!(!marker.exists(), "the textconv helper ran");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("omega-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // As the frontend passes it: git can't create folders below a `\\?\` path.
        PathBuf::from(crate::env::norm(dir.canonicalize().unwrap()))
    }

    #[test]
    fn the_hook_guard_names_a_path_that_cannot_hold_a_hook() {
        let text = "core.hooksPath=/dev/null";
        let args = with_no_hooks(["--no-pager", "-c", text, "commit", "-m", text].map(String::from).to_vec());
        assert_eq!(args[2], if cfg!(windows) { "core.hooksPath=//./NUL" } else { text });
        assert_eq!(args[5], text, "a commit message is not an option");
    }

    fn run_git(dir: &std::path::Path, args: &[&str]) {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", "-c", "protocol.file.allow=always"];
        let out = git_cmd(dir.to_str().unwrap()).args(id).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn status_of(dir: &std::path::Path) -> Status {
        tauri::async_runtime::block_on(git_status(dir.to_string_lossy().into())).unwrap()
    }

    fn new_repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        run_git(dir, &["add", "a.txt"]);
        run_git(dir, &["commit", "-qm", "a"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_bare_repository_never_runs_its_config() {
        use tauri::async_runtime::block_on;
        let tmp = scratch("planted");
        let (dir, marker) = (tmp.join("proj"), tmp.join("EXECUTED"));
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        std::fs::create_dir_all(dir.join("refs")).unwrap();
        std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        let hook = format!("touch {}; false", marker.display());
        std::fs::write(dir.join("config"), format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = \"{hook}\"\n")).unwrap();
        let root = dir.to_string_lossy().to_string();
        let file = dir.join("a.txt").to_string_lossy().to_string();

        // Every way Omega reaches git: status poll, generic command, gutter, blame, run_capture.
        assert!(!status_of(&dir).repo);
        let direct = block_on(git(root.clone(), vec!["status".into()])).unwrap();
        assert_eq!(direct.code, 128);
        assert!(direct.stderr.contains("safe.bareRepository"), "{}", direct.stderr);
        assert_eq!(block_on(git_head_file(root.clone(), file.clone())).unwrap(), None);
        assert!(block_on(git_blame(root.clone(), file, Some("a\n".into()), None)).unwrap().is_none());
        let captured = block_on(crate::proc::run_capture("git".into(), vec!["status".into()], Some(root))).unwrap();
        assert_eq!(serde_json::to_value(&captured).unwrap()["code"], 128);
        assert!(!marker.exists(), "the planted core.fsmonitor ran");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn normal_repositories_worktrees_and_submodules_keep_working() {
        let tmp = scratch("layouts");
        let main = tmp.join("main");
        new_repo(&main);
        assert!(status_of(&main).repo);

        run_git(&main, &["worktree", "add", "-q", "../wt", "-b", "wt"]);
        assert!(tmp.join("wt/.git").is_file());
        let wt = status_of(&tmp.join("wt"));
        assert!(wt.repo);
        assert_eq!(wt.branch, "wt");

        new_repo(&tmp.join("lib"));
        run_git(&main, &["submodule", "add", "-q", "../lib", "mod"]);
        assert!(main.join("mod/.git").is_file());
        assert!(status_of(&main.join("mod")).repo);

        // A worktree of a bare repository is opened through its `.git` file, not discovered.
        run_git(&tmp, &["clone", "-q", "--bare", "main", "bare.git"]);
        let barewt = tmp.join("barewt");
        run_git(&tmp, &["--git-dir=bare.git", "worktree", "add", "-q", barewt.to_str().unwrap(), "-b", "bw"]);
        assert!(status_of(&barewt).repo);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_deliberately_opened_bare_repository_fails_cleanly() {
        use tauri::async_runtime::block_on;
        let tmp = scratch("bare");
        new_repo(&tmp.join("src"));
        run_git(&tmp, &["clone", "-q", "--bare", "src", "bare.git"]);
        let bare = tmp.join("bare.git");
        let s = status_of(&bare);
        assert!(!s.repo && s.changes.is_empty());
        let log = block_on(git(bare.to_string_lossy().into(), vec!["log".into()])).unwrap();
        assert_eq!(log.code, 128);
        assert!(log.stderr.starts_with("fatal:"), "{}", log.stderr);
        // Explicitly addressing it still works.
        run_git(&tmp, &["--git-dir=bare.git", "log", "-1"]);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn init_via_omega(root: &std::path::Path, args: &[&str]) -> GitOut {
        let args = args.iter().map(|a| a.to_string()).collect();
        tauri::async_runtime::block_on(git(root.to_string_lossy().into(), args)).unwrap()
    }

    fn plant_bare(dir: &std::path::Path, marker: &std::path::Path) {
        std::fs::create_dir_all(dir.join("objects")).unwrap();
        std::fs::create_dir_all(dir.join("refs")).unwrap();
        std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(dir.join("config"), format!("[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tworktree = .\n\tfsmonitor = \"touch {}; false\"\n", marker.display())).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn head_file_refuses_a_huge_blob() {
        let t = tempfile::tempdir().unwrap();
        // macOS temp folders sit behind a symlink, git reports the real path.
        let real = t.path().canonicalize().unwrap();
        let root = real.to_string_lossy().to_string();
        let run = |args: &[&str]| assert!(quiet_git_cmd(&root).args(args).output().unwrap().status.success());
        run(&["init", "-q"]);
        let (big, small) = (real.join("big.log"), real.join("small.txt"));
        std::fs::File::create(&big).unwrap().set_len(crate::fs::MAX_TEXT_FILE + 1).unwrap();
        std::fs::write(&small, "hi").unwrap();
        run(&["add", "."]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"]);
        let head = |f: &std::path::Path| tauri::async_runtime::block_on(git_head_file(root.clone(), f.to_string_lossy().to_string()));
        assert_eq!(head(&big).unwrap_err(), "fs:too_large");
        assert_eq!(head(&small).unwrap().as_deref(), Some("hi"));
    }

    #[cfg(unix)]
    #[test]
    fn init_is_refused_in_a_bare_repository() {
        let tmp = scratch("init-bare");
        let (planted, marker) = (tmp.join("planted"), tmp.join("EXECUTED"));
        plant_bare(&planted, &marker);
        std::fs::create_dir_all(planted.join("sub")).unwrap();
        new_repo(&tmp.join("src"));
        run_git(&tmp, &["clone", "-q", "--bare", "src", "real.git"]);
        std::os::unix::fs::symlink(&planted, tmp.join("link")).unwrap();

        let refused: [(std::path::PathBuf, &[&str]); 16] = [
            (planted.clone(), &["init", "-q"]),
            (tmp.join("real.git"), &["init", "-q"]),
            (tmp.join("link"), &["init"]),
            (planted.join("sub"), &["init"]),
            (tmp.clone(), &["-C", "planted", "init"]),
            (tmp.clone(), &["-c", "a.b=c", "-C", "planted", "init", "-q"]),
            (tmp.clone(), &["init", "-q", "planted"]),
            (tmp.clone(), &["--git-dir=planted", "init"]),
            (tmp.clone(), &["--git-dir", "planted", "init"]),
            (planted.clone(), &["init-db", "-q"]),
            (planted.clone(), &["-c", "alias.i=init", "i"]),
            (planted.clone(), &["-c", "ALIAS.i=init", "i", "-q"]),
            (planted.clone(), &["-c", "alias.i=!git init", "i"]),
            (planted.clone(), &["--config-env=alias.i=SOME_VAR", "i"]),
            (planted.clone(), &["--config-env", "alias.i=SOME_VAR", "i"]),
            (tmp.clone(), &["-C", "planted", "-c", "alias.i=init", "i"]),
        ];
        for (root, args) in &refused {
            let out = init_via_omega(root, args);
            assert_eq!((out.code, out.stderr.as_str()), (128, INIT_IN_BARE), "{root:?} {args:?}");
        }
        for dir in [&planted, &planted.join("sub"), &tmp.join("real.git")] {
            assert!(!dir.join(".git").exists(), "{dir:?}");
        }
        assert!(!marker.exists(), "the planted core.fsmonitor ran");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn init_still_works_in_ordinary_folders() {
        let tmp = scratch("init-ok");
        let ok = |name: &str, setup: &dyn Fn(&std::path::Path)| {
            let dir = tmp.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            setup(&dir);
            let out = init_via_omega(&dir, &["init", "-q"]);
            assert_eq!(out.code, 0, "{name}: {}", out.stderr);
            assert!(dir.join(".git").is_dir(), "{name}");
            assert!(status_of(&dir).repo, "{name}");
        };
        ok("empty", &|_| {});
        ok("head-file", &|d| std::fs::write(d.join("HEAD"), "ref: refs/heads/main\n").unwrap());
        ok("head-and-objects", &|d| {
            std::fs::write(d.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            std::fs::create_dir(d.join("objects")).unwrap();
        });
        ok("not-a-head", &|d| {
            std::fs::write(d.join("HEAD"), "release notes for the next version\n").unwrap();
            std::fs::create_dir(d.join("objects")).unwrap();
            std::fs::create_dir(d.join("refs")).unwrap();
        });
        ok("head-folder", &|d| {
            std::fs::create_dir(d.join("HEAD")).unwrap();
            std::fs::create_dir(d.join("objects")).unwrap();
            std::fs::create_dir(d.join("refs")).unwrap();
        });
        // Initializing again and a repository that lives below a bare-looking folder stay possible.
        new_repo(&tmp.join("existing"));
        assert_eq!(init_via_omega(&tmp.join("existing"), &["init", "-q"]).code, 0);
        // An alias in a normal repository just runs.
        let aliased = init_via_omega(&tmp.join("existing"), &["-c", "alias.st=status --short", "st"]);
        assert_eq!((aliased.code, aliased.stderr.as_str()), (0, ""));
        let outer = tmp.join("outer");
        plant_bare(&outer, &tmp.join("EXECUTED"));
        new_repo(&outer.join("inner"));
        assert_eq!(init_via_omega(&outer.join("inner"), &["init", "-q"]).code, 0);
        assert!(!tmp.join("EXECUTED").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn only_git_init_is_checked() {
        let args = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(init_targets("/r", &args(&["status"])).is_empty());
        assert!(init_targets("/r", &args(&["commit", "-m", "init"])).is_empty());
        assert!(init_targets("/r", &args(&["-c", "init", "log"])).is_empty());
        assert!(init_targets("/r", &args(&["-c", "user.name=alias.x", "status"])).is_empty());
        assert_eq!(init_targets("/r", &args(&["-c", "alias.s=status", "s"])), [PathBuf::from("/r")]);
        assert_eq!(init_targets("/r", &args(&["-C", "a", "init", "-q", "b"])), [PathBuf::from("/r/a"), PathBuf::from("/r/a/b")]);
    }

    #[cfg(unix)]
    #[test]
    fn new_projects_inside_a_bare_repository_are_detected() {
        let tmp = scratch("init-new");
        plant_bare(&tmp.join("planted"), &tmp.join("EXECUTED"));
        assert!(inside_bare_repo(&tmp.join("planted/new-project")));
        assert!(!inside_bare_repo(&tmp.join("new-project")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn git_runs_with_untranslated_messages() {
        let c = git_cmd(".");
        let env: Vec<_> = c.get_envs().filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string()))).collect();
        assert!(env.contains(&("LC_ALL".into(), "C".into())));
    }

    const H1: &str = "1111111111111111111111111111111111111111";
    const H2: &str = "2222222222222222222222222222222222222222";
    const H0: &str = "0000000000000000000000000000000000000000";

    #[test]
    fn blame_reuses_index_for_repeated_hash() {
        let s = format!(
            "{H1} 1 1 1\nauthor Alice\nauthor-mail <alice@x.org>\nauthor-time 100\nsummary first\nfilename a.txt\n\tline1\n\
             {H2} 2 2 1\nauthor Bob\nauthor-mail <bob@x.org>\nauthor-time 200\nsummary second\nfilename a.txt\n\tline2\n\
             {H1} 3 3 1\nfilename a.txt\n\tline3\n"
        );
        let b = parse_blame(&s);
        assert_eq!(b.commits.len(), 2);
        assert_eq!(b.lines, vec![0, 1, 0]);
        assert_eq!(b.commits[0].hash, H1);
        assert_eq!(b.commits[0].author, "Alice");
        assert_eq!(b.commits[0].mail, "alice@x.org");
        assert_eq!(b.commits[0].time, 100);
        assert_eq!(b.commits[0].summary, "first");
        assert_eq!(b.commits[1].author, "Bob");
        assert_eq!(b.commits[1].mail, "bob@x.org");
        assert_eq!(b.commits[1].time, 200);
    }

    #[test]
    fn blame_uncommitted_is_minus_one() {
        let s = format!("{H0} 1 1 1\nauthor Not Committed Yet\nauthor-mail <not.committed.yet>\nsummary Version of a.txt from a.txt\n\tnew\n");
        let b = parse_blame(&s);
        assert_eq!(b.lines, vec![-1]);
        assert_eq!(b.commits.len(), 1);
        assert_eq!(b.commits[0].author, "Not Committed Yet");
        assert_eq!(b.commits[0].mail, "not.committed.yet");
    }

    #[test]
    fn blame_length_is_highest_final_line_with_gaps() {
        let s = format!("{H1} 1 2 1\nauthor A\n\tx\n{H1} 3 5 1\n\ty\n");
        let b = parse_blame(&s);
        assert_eq!(b.lines, vec![-1, 0, -1, -1, 0]);
    }

    #[test]
    fn blame_empty() {
        let b = parse_blame("");
        assert!(b.commits.is_empty());
        assert!(b.lines.is_empty());
    }

    #[test]
    fn status_branch_ahead_behind() {
        let s = parse_status("## main...origin/main [ahead 1, behind 2]\0 M src/a.rs\0");
        assert!(s.repo);
        assert_eq!(s.branch, "main");
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!((s.ahead, s.behind), (1, 2));
        assert_eq!(s.changes.len(), 1);
        let c = &s.changes[0];
        assert_eq!((c.x.as_str(), c.y.as_str(), c.path.as_str()), (" ", "M", "src/a.rs"));
        assert!(c.orig.is_none());
    }

    #[test]
    fn status_only_behind_and_no_upstream() {
        let s = parse_status("## dev...origin/dev [behind 7]\0");
        assert_eq!((s.ahead, s.behind), (0, 7));
        let s = parse_status("## feature\0");
        assert_eq!(s.branch, "feature");
        assert!(s.upstream.is_none());
        assert_eq!((s.ahead, s.behind), (0, 0));
    }

    #[test]
    fn status_no_commits_yet() {
        let s = parse_status("## No commits yet on main\0?? a.txt\0");
        assert_eq!(s.branch, "main");
        assert!(s.upstream.is_none());
        assert_eq!(s.changes.len(), 1);
    }

    #[test]
    fn status_detached_head() {
        let s = parse_status("## HEAD (no branch)\0");
        assert_eq!(s.branch, "HEAD (no branch)");
        assert!(s.upstream.is_none());
    }

    #[test]
    fn status_rename_sets_orig() {
        let s = parse_status("## main\0R  new.rs\0old.rs\0M  other.rs\0");
        assert_eq!(s.changes.len(), 2);
        assert_eq!(s.changes[0].x, "R");
        assert_eq!(s.changes[0].path, "new.rs");
        assert_eq!(s.changes[0].orig.as_deref(), Some("old.rs"));
        assert_eq!(s.changes[1].path, "other.rs");
        assert!(s.changes[1].orig.is_none());
    }

    #[test]
    fn status_untracked_with_spaces() {
        let s = parse_status("## main\0?? path with spaces/file name.txt\0");
        assert_eq!(s.changes[0].x, "?");
        assert_eq!(s.changes[0].y, "?");
        assert_eq!(s.changes[0].path, "path with spaces/file name.txt");
    }

    #[test]
    fn status_skips_short_entries() {
        let s = parse_status("## main\0M \0?? \0 M ok\0");
        assert_eq!(s.changes.len(), 1);
        assert_eq!(s.changes[0].path, "ok");
    }

    #[test]
    fn status_empty() {
        let s = parse_status("");
        assert!(s.repo);
        assert_eq!(s.branch, "");
        assert!(s.changes.is_empty());
    }
}
