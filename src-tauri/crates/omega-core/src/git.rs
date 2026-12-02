//! Git for Omega and omega-agent: runs the git CLI (the user's own config, keys and credential
//! helper) and parses its output. `MakeCmd` builds the process, so Omega can give it its own
//! environment and the agent the server's.
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

pub use crate::proto::Captured as GitOut;

/// Builds a `Command` for a program name (`git`), with the caller's PATH and environment.
pub type MakeCmd = dyn Fn(&str) -> Command + Sync;

pub fn git_cmd(mk: &MakeCmd, root: &str) -> Command {
    let mut c = mk("git");
    c.current_dir(root)
        // Never block on an interactive prompt (no TTY here): fail with a readable message instead.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_MERGE_AUTOEDIT", "no")
        // Untranslated messages: the toasts look for "fatal:"/"error:" (LC_ALL beats LANG/LC_MESSAGES).
        .env("LANG", "C")
        .env("LC_ALL", "C");
    c
}

/// Turns git's hooks off. On Windows git reads `/dev/null` as `<drive>:\dev\null`, a real folder
/// that can hold a `pre-commit` program (a project in `C:\dev`, say), and runs it. `//./NUL` is the
/// null device there, so nothing can exist below it.
pub const NO_HOOKS: &str = if cfg!(windows) { "core.hooksPath=//./NUL" } else { "core.hooksPath=/dev/null" };

/// The frontend's guard (`GIT_GUARD`) is the same on every platform; the value is settled here.
/// Only in git's own options before the command, so a commit message with this text stays as it is.
pub fn with_no_hooks(mut args: Vec<String>) -> Vec<String> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        if args[i] == "-c" {
            if let Some(value) = args.get_mut(i + 1).filter(|v| *v == "core.hooksPath=/dev/null") {
                *value = NO_HOOKS.to_string();
            }
            i += 1;
        }
        i += 1;
    }
    args
}

/// For what Omega runs on its own (status poll, gutter, blame): never a hook or fsmonitor program.
/// A Code Together guest can edit tracked files, and `core.hooksPath` may point at them.
pub fn quiet_git_cmd(mk: &MakeCmd, root: &str) -> Command {
    let mut c = git_cmd(mk, root);
    c.args(["-c", NO_HOOKS, "-c", "core.fsmonitor=false"]);
    c
}

/// `stderr` of a refused `git init`; the frontend shows its own translated text for it.
pub const INIT_IN_BARE: &str = "omega:init_in_bare_repository";

/// Whether `path` holds a valid HEAD as git understands it. Only reads the file, and only if it is
/// a regular one (a FIFO would block).
pub fn valid_head(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else { return false };
    if meta.file_type().is_symlink() {
        return std::fs::read_link(path).is_ok_and(|target| target.starts_with("refs/"));
    }
    if !meta.is_file() {
        return false;
    }
    let mut bytes = Vec::new();
    let Ok(file) = std::fs::File::open(path) else { return false };
    if file.take(128).read_to_end(&mut bytes).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_end();
    text.strip_prefix("ref:").is_some_and(|r| r.trim_start().starts_with("refs/")) || (matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether a folder has the layout of a bare repository. Purely structural: its `config` is never
/// read and git isn't asked, because a planted config can run commands.
pub fn looks_bare(dir: &Path) -> bool {
    valid_head(&dir.join("HEAD")) && dir.join("objects").is_dir() && dir.join("refs").is_dir()
}

/// Whether `path` (which may not exist yet) is a bare repository or inside one. A `.git` on the way
/// up means a normal repository owns that folder.
pub fn inside_bare_repo(path: &Path) -> bool {
    let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    for dir in real.ancestors() {
        if dir.join(".git").symlink_metadata().is_ok() {
            return false;
        }
        if looks_bare(dir) {
            return true;
        }
    }
    false
}

/// Whether a `-c` / `--config-env` value defines a git alias (section names ignore case).
pub fn defines_alias(setting: &str) -> bool {
    setting.get(..6).is_some_and(|s| s.eq_ignore_ascii_case("alias."))
}

/// The folders a `git <args>` run in `root` could initialize; empty if it can't. That is `init`, its
/// synonym `init-db`, and any command when the arguments define an alias, since it may expand to
/// init. Every plain argument after the command counts, so an option's value can only make the
/// check stricter.
pub fn init_targets(root: &str, args: &[String]) -> Vec<PathBuf> {
    let mut cwd = PathBuf::from(root);
    let mut named = Vec::new();
    let mut alias = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-C" => {
                if let Some(dir) = it.next() {
                    cwd = cwd.join(dir);
                }
            }
            "--git-dir" | "--work-tree" => named.extend(it.next().cloned()),
            "-c" | "--config-env" => alias |= it.next().is_some_and(|v| defines_alias(v)),
            "--namespace" | "--attr-source" => {
                it.next();
            }
            other if other.starts_with("--config-env=") => alias |= defines_alias(&other["--config-env=".len()..]),
            other if other.starts_with("--git-dir=") || other.starts_with("--work-tree=") => {
                named.extend(other.split_once('=').map(|(_, dir)| dir.to_string()));
            }
            other if other.starts_with('-') => {}
            command => {
                if !alias && command != "init" && command != "init-db" {
                    return Vec::new();
                }
                named.extend(it.filter(|a| !a.starts_with('-')).cloned());
                let mut targets = vec![cwd.clone()];
                targets.extend(named.iter().map(|dir| cwd.join(dir)));
                return targets;
            }
        }
    }
    Vec::new()
}

/// Whether a new project at `path` would end up inside a bare repository (see `inside_bare_repo`).


/// Runs `git <args>` in `root`. `git init` is refused in a bare repository: it would put a nested
/// `.git` into it, because `safe.bareRepository=explicit` makes git not see the repository.
pub fn git(mk: &MakeCmd, root: &str, args: Vec<String>) -> Result<GitOut, String> {
    let args = with_no_hooks(args);
    if init_targets(root, &args).iter().any(|dir| inside_bare_repo(dir)) {
        return Ok(GitOut { code: 128, stdout: String::new(), stderr: INIT_IN_BARE.into() });
    }
    let out = git_cmd(mk, root).args(&args).output().map_err(|e| format!("git: {e}"))?;
    Ok(GitOut {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into(),
        stderr: String::from_utf8_lossy(&out.stderr).into(),
    })
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Change {
    pub path: String,
    /// Porcelain XY codes (index, worktree)
    pub x: String,
    pub y: String,
    pub orig: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Status {
    pub repo: bool,
    pub top: String,
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub changes: Vec<Change>,
    /// "rebase" or "merge" while one is in progress (e.g. stopped at a conflict), else None.
    pub operation: Option<String>,
}

/// Repository status (branch, ahead/behind, changed files). `repo: false` outside a repository.
pub fn status(mk: &MakeCmd, root: &str) -> Result<Status, String> {
    {
        let top = quiet_git_cmd(mk, root).args(["rev-parse", "--show-toplevel"]).output().map_err(|e| e.to_string())?;
        if !top.status.success() {
            return Ok(Status { repo: false, top: String::new(), branch: String::new(), upstream: None, ahead: 0, behind: 0, changes: vec![], operation: None });
        }
        let top = String::from_utf8_lossy(&top.stdout).trim().to_string();
        let out = quiet_git_cmd(mk, &top).args(["status", "--porcelain=v1", "-b", "-z", "--untracked-files=all"]).output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let mut s = Status { top: top.clone(), ..parse_status(&text) };
        let git_dir = quiet_git_cmd(mk, &top).args(["rev-parse", "--absolute-git-dir"]).output().map_err(|e| e.to_string())?;
        if git_dir.status.success() {
            let (operation, branch) = operation_in(std::path::Path::new(String::from_utf8_lossy(&git_dir.stdout).trim()));
            s.operation = operation;
            // A rebase detaches HEAD ("HEAD (no branch)"); show the branch being rebased instead.
            if let Some(b) = branch {
                s.branch = b;
            }
        }
        Ok(s)
    }
}

/// Rebase/merge in progress in `git_dir`: ("rebase" | "rebase-apply" | "merge", branch being rebased).
/// "rebase-apply" is the older apply backend (`--continue` only, no manual commit in between);
/// a `git am` session also lives in rebase-apply/ (marked by "applying") and is not reported.
pub fn operation_in(git_dir: &std::path::Path) -> (Option<String>, Option<String>) {
    for d in ["rebase-merge", "rebase-apply"] {
        let dir = git_dir.join(d);
        if dir.is_dir() {
            if dir.join("applying").exists() {
                return (None, None);
            }
            let head = std::fs::read_to_string(dir.join("head-name")).ok();
            let branch = head.map(|h| h.trim().trim_start_matches("refs/heads/").to_string()).filter(|h| !h.is_empty() && h != "detached HEAD");
            return (Some(if d == "rebase-merge" { "rebase" } else { "rebase-apply" }.into()), branch);
        }
    }
    if git_dir.join("MERGE_HEAD").is_file() {
        return (Some("merge".into()), None);
    }
    (None, None)
}

/// Parses `git status --porcelain=v1 -b -z` output (`top` is left empty).
pub fn parse_status(text: &str) -> Status {
    let mut parts = text.split('\0').filter(|s| !s.is_empty());
    let (mut branch, mut upstream, mut ahead, mut behind) = (String::new(), None, 0, 0);
    let mut changes = Vec::new();
    while let Some(p) = parts.next() {
        if let Some(h) = p.strip_prefix("## ") {
            // "main...origin/main [ahead 1, behind 2]" or "No commits yet on main"
            let h = h.trim_start_matches("No commits yet on ").to_string();
            let (head, rest) = h.split_once(" [").map(|(a, b)| (a.to_string(), b.trim_end_matches(']').to_string())).unwrap_or((h.clone(), String::new()));
            if let Some((b, u)) = head.split_once("...") {
                branch = b.into();
                upstream = Some(u.into());
            } else {
                branch = head;
            }
            for piece in rest.split(", ") {
                if let Some(n) = piece.strip_prefix("ahead ") { ahead = n.parse().unwrap_or(0); }
                if let Some(n) = piece.strip_prefix("behind ") { behind = n.parse().unwrap_or(0); }
            }
            continue;
        }
        if p.len() < 4 {
            continue;
        }
        let (x, y, path) = (p[0..1].to_string(), p[1..2].to_string(), p[3..].to_string());
        let orig = if x == "R" || x == "C" { parts.next().map(|s| s.to_string()) } else { None };
        changes.push(Change { path, x, y, orig });
    }
    Status { repo: true, top: String::new(), branch, upstream, ahead, behind, changes, operation: None }
}

/// File content at HEAD (None if the file is new / not in HEAD).
pub fn head_file(mk: &MakeCmd, root: &str, path: String, max: u64) -> Result<Option<String>, String> {
    {
        let top = quiet_git_cmd(mk, root).args(["rev-parse", "--show-toplevel"]).output().map_err(|e| e.to_string())?;
        if !top.status.success() {
            return Ok(None);
        }
        let top = String::from_utf8_lossy(&top.stdout).trim().to_string();
        let rel = std::path::Path::new(&path).strip_prefix(&top).map(|p| p.to_string_lossy().to_string()).unwrap_or(path);
        // The committed version can be huge even if the file isn't anymore (#174).
        let size = quiet_git_cmd(mk, &top).args(["cat-file", "-s", &format!("HEAD:{rel}")]).output().map_err(|e| e.to_string())?;
        if String::from_utf8_lossy(&size.stdout).trim().parse::<u64>().is_ok_and(|n| n > max) {
            return Err("fs:too_large".to_string());
        }
        let out = quiet_git_cmd(mk, &top).args(["show", &format!("HEAD:{rel}")]).output().map_err(|e| e.to_string())?;
        Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string()))
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct BlameCommit {
    pub hash: String,
    pub author: String,
    pub mail: String,
    /// Unix seconds (author time).
    pub time: i64,
    pub summary: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    /// One entry per line: index into `commits`, or -1 for not yet committed lines.
    pub lines: Vec<i32>,
}

/// `git blame` of a file. With `contents` the (unsaved) editor buffer is blamed instead of the
/// file on disk, so line numbers always match the editor. None outside a repository / untracked.
/// `no_textconv` is set for Code Together guests: they can edit `.gitattributes`, which picks the
/// helper a blame would run.
pub fn blame(mk: &MakeCmd, root: String, path: String, contents: Option<String>, no_textconv: bool) -> Result<Option<Blame>, String> {
    use std::io::Write;
    use std::process::Stdio;
    {
        // Resolve the repository from the file's own folder (it may live outside the project).
        let dir = std::path::Path::new(&path).parent().filter(|d| d.is_dir()).map(|d| d.to_string_lossy().to_string()).unwrap_or(root);
        let top = quiet_git_cmd(mk, &dir).args(["rev-parse", "--show-toplevel"]).output().map_err(|e| e.to_string())?;
        if !top.status.success() {
            return Ok(None);
        }
        let top = String::from_utf8_lossy(&top.stdout).trim().to_string();
        let rel = std::path::Path::new(&path).strip_prefix(&top).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or(path);
        let mut cmd = quiet_git_cmd(mk, &top);
        cmd.args(["blame", "--porcelain"]);
        if no_textconv {
            cmd.arg("--no-textconv");
        }
        if contents.is_some() {
            cmd.args(["--contents", "-"]);
        }
        cmd.args(["--", &rel]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| format!("git: {e}"))?;
        if let (Some(text), Some(mut stdin)) = (contents, child.stdin.take()) {
            // Write from a thread: a large file could otherwise deadlock against a full stdout pipe.
            std::thread::spawn(move || {
                let _ = stdin.write_all(text.as_bytes());
            });
        } else {
            drop(child.stdin.take());
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(parse_blame(&String::from_utf8_lossy(&out.stdout))))
    }
}

pub fn parse_blame(s: &str) -> Blame {
    let mut commits: Vec<BlameCommit> = Vec::new();
    let mut index = std::collections::HashMap::<String, usize>::new();
    let mut lines: Vec<(usize, i32)> = Vec::new();
    let mut cur: Option<usize> = None;
    let mut final_line = 0usize;
    for l in s.lines() {
        if l.starts_with('\t') {
            if let Some(c) = cur {
                let i = if commits[c].hash.bytes().all(|b| b == b'0') { -1 } else { c as i32 };
                lines.push((final_line, i));
            }
            continue;
        }
        let mut parts = l.split(' ');
        let first = parts.next().unwrap_or("");
        if first.len() == 40 && first.bytes().all(|b| b.is_ascii_hexdigit()) {
            final_line = parts.nth(1).and_then(|n| n.parse().ok()).unwrap_or(0);
            let c = *index.entry(first.to_string()).or_insert_with(|| {
                commits.push(BlameCommit { hash: first.to_string(), author: String::new(), mail: String::new(), time: 0, summary: String::new() });
                commits.len() - 1
            });
            cur = Some(c);
            continue;
        }
        let Some(c) = cur else { continue };
        let rest = l.get(first.len() + 1..).unwrap_or("").to_string();
        match first {
            "author" => commits[c].author = rest,
            "author-mail" => commits[c].mail = rest.trim_matches(|ch| ch == '<' || ch == '>').to_string(),
            "author-time" => commits[c].time = rest.parse().unwrap_or(0),
            "summary" => commits[c].summary = rest,
            _ => {}
        }
    }
    let n = lines.iter().map(|(l, _)| *l).max().unwrap_or(0);
    let mut out = vec![-1; n];
    for (l, i) in lines {
        if l >= 1 {
            out[l - 1] = i;
        }
    }
    Blame { commits, lines: out }
}


/// The repository's effective hooks folder (honours `core.hooksPath`). `Ok(None)`: not a repository.
/// `Err`: it can't be determined, e.g. a broken config, which callers must treat as unsafe.
pub fn hooks_dir(mk: &MakeCmd, root: &str) -> Result<Option<PathBuf>, ()> {
    let out = git_cmd(mk, root).args(["-c", "core.fsmonitor=false", "rev-parse", "--git-path", "hooks"]).output().map_err(|_| ())?;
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
pub fn config_include_files(mk: &MakeCmd, root: &str) -> Result<Vec<PathBuf>, ()> {
    let out = git_cmd(mk, root).args(["-c", "core.fsmonitor=false", "config", "--local", "--includes", "--list", "--show-origin", "-z"]).output().map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    Ok(parse_config_includes(Path::new(root), &String::from_utf8_lossy(&out.stdout), std::env::var_os("HOME").map(PathBuf::from)))
}

/// `git config --list --show-origin -z`: `file:<path>` NUL `<key>` LF `<value>` NUL, and so on.
pub fn parse_config_includes(root: &Path, text: &str, home: Option<PathBuf>) -> Vec<PathBuf> {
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
