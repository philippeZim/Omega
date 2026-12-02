//! Programs, terminals and searches on an SSH server (#314). `pty.rs`, `proc.rs` and `search.rs`
//! hand over when the working folder is a remote path; the window gets the same events as for
//! local ones (`pty-data`, `proc-msg`, `search-hits` …).

use super::conn::{self, Sink, SinkKind};
use super::Remote;
use omega_core::proto::{Captured, Op};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tauri::AppHandle;

/// No limit for programs that run as long as the user wants (builds, a test run).
const LONG: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// (kind, window, frontend id) → (connection, id on the agent).
static RUNNING: LazyLock<Mutex<HashMap<(char, String, String), (String, u64)>>> = LazyLock::new(Default::default);
/// Ports of debug adapters started on a server, per window: `proc_connect` connects there.
static PORTS: LazyLock<Mutex<HashMap<(String, u16), String>>> = LazyLock::new(Default::default);

fn letter(kind: SinkKind) -> char {
    match kind {
        SinkKind::Proc => 'p',
        SinkKind::Pty => 't',
        SinkKind::Search => 's',
    }
}

fn target(kind: SinkKind, owner: &str, id: &str) -> Option<(Arc<conn::Conn>, u64)> {
    let (c, n) = RUNNING.lock().ok()?.get(&(letter(kind), owner.to_string(), id.to_string())).cloned()?;
    Some((conn::get(&c).ok()?, n))
}

/// Something ended: it no longer answers to its frontend id.
pub fn forget(s: &Sink) {
    if let Ok(mut r) = RUNNING.lock() {
        r.remove(&(letter(s.kind), s.owner.clone(), s.id.clone()));
    }
    if s.kind == SinkKind::Pty {
        if let Ok(mut k) = PTY_KINDS.lock() {
            k.remove(&(s.owner.clone(), s.id.clone()));
        }
    }
}

/// Replaces this connection's remote paths in a command line or argument by server paths
/// (`ssh://id/home/x` → `/home/x`, `ssh://id/C:/x` → `C:/x`).
pub fn strip(conn: &str, text: &str) -> String {
    let prefix = format!("{}{conn}/", super::SCHEME);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(&prefix) {
        out.push_str(&rest[..i]);
        let after = &rest[i + prefix.len()..];
        let b = after.as_bytes();
        // A Windows drive follows the slash directly.
        if !(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') {
            out.push('/');
        }
        rest = after;
    }
    out.push_str(rest);
    // "ssh://id" alone (the server's root).
    let bare = format!("{}{conn}", super::SCHEME);
    if out == bare { "/".into() } else { out }
}

fn env_pairs(conn: &str, env: Option<HashMap<String, String>>) -> Vec<(String, String)> {
    env.unwrap_or_default().into_iter().map(|(k, v)| (k, strip(conn, &v))).collect()
}

fn start(c: &Arc<conn::Conn>, app: &AppHandle, owner: &str, id: &str, kind: SinkKind) -> u64 {
    let n = c.register(Sink { app: app.clone(), owner: owner.into(), id: id.into(), kind });
    // A new program under an id that is still taken replaces the old one.
    let old = RUNNING.lock().unwrap().insert((letter(kind), owner.into(), id.into()), (c.id.clone(), n));
    if let Some((oc, on)) = old {
        if let Ok(oc) = conn::get(&oc) {
            oc.unregister(on);
            oc.notify(if kind == SinkKind::Pty { Op::PtyKill { pty: on } } else { Op::Kill { proc: on } });
        }
    }
    n
}

fn failed(c: &Arc<conn::Conn>, kind: SinkKind, owner: &str, id: &str, n: u64) {
    c.unregister(n);
    if let Ok(mut r) = RUNNING.lock() {
        r.remove(&(letter(kind), owner.into(), id.into()));
    }
}

// ------------------------------------------------------------------ terminals

/// What a terminal on a server is, for what a Code Together guest may type into it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PtyKind {
    Shell,
    /// A Build/Run command.
    Command,
    /// A shell granted to a guest.
    Guest,
}

static PTY_KINDS: LazyLock<Mutex<HashMap<(String, String), PtyKind>>> = LazyLock::new(Default::default);

#[allow(clippy::too_many_arguments)]
pub async fn pty_spawn(app: AppHandle, owner: String, id: String, r: Remote, cols: u16, rows: u16, command: Option<String>, kind: PtyKind) -> Result<(), String> {
    let c = conn::get(&r.conn)?;
    let n = start(&c, &app, &owner, &id, SinkKind::Pty);
    PTY_KINDS.lock().unwrap().insert((owner.clone(), id.clone()), kind);
    let command = command.map(|cmd| strip(&r.conn, &cmd));
    let res = c.request(Op::PtySpawn { pty: n, cwd: Some(r.path.clone()), cols, rows, command, env: vec![], guest: kind == PtyKind::Guest }, super::TIMEOUT).await;
    if let Err(e) = res {
        failed(&c, SinkKind::Pty, &owner, &id, n);
        return Err(e);
    }
    Ok(())
}

/// `None` if `id` isn't a terminal on a server.
pub fn pty_write(owner: &str, id: &str, data: Vec<u8>) -> Option<Result<(), String>> {
    let (c, n) = target(SinkKind::Pty, owner, id)?;
    c.notify(Op::PtyWrite { pty: n, data: omega_core::proto::Bytes(data) });
    Some(Ok(()))
}

pub fn pty_resize(owner: &str, id: &str, cols: u16, rows: u16) -> bool {
    match target(SinkKind::Pty, owner, id) {
        Some((c, n)) => {
            c.notify(Op::PtyResize { pty: n, cols, rows });
            true
        }
        None => false,
    }
}

/// Input from a Code Together guest into a terminal on a server (see `pty::pty_write_guest`).
/// `None` if `id` isn't one. `shell_waits`: whether these foreground arguments are a shell at its prompt.
pub async fn pty_write_guest(owner: &str, id: &str, data: Vec<u8>, to: &str, shell_waits: fn(&[String]) -> bool) -> Option<Result<(), String>> {
    let (c, n) = target(SinkKind::Pty, owner, id)?;
    let kind = PTY_KINDS.lock().ok()?.get(&(owner.to_string(), id.to_string())).copied()?;
    let allowed = match to {
        "shell" => kind == PtyKind::Guest,
        "task" => {
            // Unknown counts as a shell, like locally.
            let fg: Option<Vec<String>> = c.request(Op::PtyForeground { pty: n }, super::TIMEOUT).await.ok().and_then(|v| serde_json::from_value(v).ok()).flatten();
            kind == PtyKind::Command && fg.is_some_and(|a: Vec<String>| !shell_waits(&a))
        }
        _ => false,
    };
    if !allowed {
        return Some(Err("pty:ended".into()));
    }
    Some(c.request(Op::PtyWrite { pty: n, data: omega_core::proto::Bytes(data) }, super::TIMEOUT).await.map(|_| ()))
}

pub fn pty_kill(owner: &str, id: &str) -> bool {
    match target(SinkKind::Pty, owner, id) {
        Some((c, n)) => {
            // No exit event for a killed terminal, like a local one.
            c.unregister(n);
            RUNNING.lock().unwrap().remove(&('t', owner.into(), id.into()));
            c.notify(Op::PtyKill { pty: n });
            true
        }
        None => false,
    }
}


// ------------------------------------------------------------------ processes

/// A language server or debug adapter on the server (framed stdio), or a TCP debug adapter
/// (`tcp`: returns the server port that replaced `{port}`).
#[allow(clippy::too_many_arguments)]
pub async fn spawn(app: AppHandle, owner: String, id: String, r: Remote, cmd: String, args: Vec<String>, env: Option<HashMap<String, String>>, tcp: bool) -> Result<u16, String> {
    let c = conn::get(&r.conn)?;
    let n = start(&c, &app, &owner, &id, SinkKind::Proc);
    let args = args.iter().map(|a| strip(&r.conn, a)).collect();
    let op = Op::Spawn { proc: n, cmd: strip(&r.conn, &cmd), args, cwd: Some(r.path.clone()), env: env_pairs(&r.conn, env), framed: !tcp, tcp };
    match c.request(op, super::TIMEOUT).await {
        Ok(v) => {
            let port: u16 = serde_json::from_value(v).unwrap_or(0);
            if tcp {
                PORTS.lock().unwrap().insert((owner, port), r.conn.clone());
            }
            Ok(port)
        }
        Err(e) => {
            failed(&c, SinkKind::Proc, &owner, &id, n);
            Err(e)
        }
    }
}

/// Connects to a port a debug adapter on a server listens on. `None`: the port isn't remote.
pub async fn connect(app: AppHandle, owner: String, id: String, port: u16) -> Option<Result<(), String>> {
    let conn_id = PORTS.lock().ok()?.get(&(owner.clone(), port)).cloned()?;
    let res = async {
        let c = conn::get(&conn_id)?;
        let n = start(&c, &app, &owner, &id, SinkKind::Proc);
        if let Err(e) = c.request(Op::Connect { proc: n, port }, super::TIMEOUT).await {
            failed(&c, SinkKind::Proc, &owner, &id, n);
            return Err(e);
        }
        Ok(())
    };
    Some(res.await)
}

pub fn send(owner: &str, id: &str, msg: String) -> Option<Result<(), String>> {
    let (c, n) = target(SinkKind::Proc, owner, id)?;
    c.notify(Op::Send { proc: n, msg });
    Some(Ok(()))
}

pub fn kill(owner: &str, id: &str) -> bool {
    match target(SinkKind::Proc, owner, id) {
        Some((c, n)) => {
            c.unregister(n);
            RUNNING.lock().unwrap().remove(&('p', owner.into(), id.into()));
            c.notify(Op::Kill { proc: n });
            true
        }
        None => false,
    }
}

/// A program run to its end on the server. `killable`: (window, id) that `proc_kill` can stop.
pub async fn run(r: Remote, cmd: String, args: Vec<String>, killable: Option<(AppHandle, String, String)>) -> Result<Captured, String> {
    let c = conn::get(&r.conn)?;
    let n = killable.as_ref().map(|(app, owner, id)| start(&c, app, owner, id, SinkKind::Proc));
    let args = args.iter().map(|a| strip(&r.conn, a)).collect();
    let op = Op::Run { proc: n, cmd: strip(&r.conn, &cmd), args, cwd: Some(r.path.clone()), env: vec![], stdin: None, timeout_ms: None };
    let res = c.request(op, LONG).await;
    if let (Some(n), Some((_, owner, id))) = (n, &killable) {
        c.unregister(n);
        let mut running = RUNNING.lock().unwrap();
        if running.get(&('p', owner.clone(), id.clone())).is_some_and(|x| x.1 == n) {
            running.remove(&('p', owner.clone(), id.clone()));
        }
    }
    let mut out: Captured = serde_json::from_value(res?).map_err(|e| e.to_string())?;
    // Paths in messages point at the server; keep them as they are, but say which server.
    out.stdout = out.stdout.replace('\r', "");
    Ok(out)
}

/// Where a program is on the server's PATH (as a remote path), or None.
pub async fn which(r: &Remote, cmd: &str) -> Result<Option<String>, String> {
    let found: Option<String> = r.call(Op::Which { cmd: strip(&r.conn, cmd) }).await?;
    Ok(found.map(|p| r.local(&p)))
}

/// The window closed: end its terminals and programs on every server.
pub fn kill_window(owner: &str) {
    let mine: Vec<((char, String, String), (String, u64))> = RUNNING.lock().map(|r| r.iter().filter(|(k, _)| k.1 == owner).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    for ((kind, _, _), (c, n)) in mine {
        if let Ok(c) = conn::get(&c) {
            c.unregister(n);
            c.notify(match kind {
                't' => Op::PtyKill { pty: n },
                's' => Op::SearchCancel { search: n },
                _ => Op::Kill { proc: n },
            });
        }
    }
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|k, _| k.1 != owner);
    }
    if let Ok(mut p) = PORTS.lock() {
        p.retain(|k, _| k.0 != owner);
    }
}

// ------------------------------------------------------------------ search

/// Streams a search on the server into the window like a local one. `slot` holds the window's
/// current search id; a newer search or `search_cancel` changes it and this one stops.
pub fn search_text(app: AppHandle, owner: String, id: u64, r: Remote, mut opts: omega_core::search::SearchOptions, slot: Arc<std::sync::atomic::AtomicU64>) {
    use std::sync::atomic::Ordering;
    cancel_search(&owner);
    let Ok(c) = conn::get(&r.conn) else {
        crate::windows::emit(&app, &owner, "search-done", crate::search::Done { id, files: 0, hits: 0, truncated: false, error: Some("ssh:disconnected".into()) });
        return;
    };
    opts.files = opts.files.iter().filter_map(|f| super::of(f).filter(|x| x.conn == r.conn).map(|x| x.path)).collect();
    let n = start(&c, &app, &owner, &id.to_string(), SinkKind::Search);
    tauri::async_runtime::spawn(async move {
        let res = c.request(Op::Search { search: n, root: r.path.clone(), opts }, LONG).await;
        c.unregister(n);
        {
            let mut running = RUNNING.lock().unwrap();
            if running.get(&('s', owner.clone(), id.to_string())).is_some_and(|x| x.1 == n) {
                running.remove(&('s', owner.clone(), id.to_string()));
            }
        }
        if slot.load(Ordering::SeqCst) != id {
            return;
        }
        let done = match res.map(serde_json::from_value::<Option<omega_core::search::Summary>>) {
            Ok(Ok(Some(s))) => crate::search::Done { id, files: s.files, hits: s.hits, truncated: s.truncated, error: s.error },
            Ok(Ok(None)) => return,
            Ok(Err(e)) => crate::search::Done { id, files: 0, hits: 0, truncated: false, error: Some(e.to_string()) },
            Err(e) => crate::search::Done { id, files: 0, hits: 0, truncated: false, error: Some(e) },
        };
        crate::windows::emit(&app, &owner, "search-done", done);
    });
}

/// Stops the window's search on a server, if one runs.
pub fn cancel_search(owner: &str) {
    let mine: Vec<((char, String, String), (String, u64))> = RUNNING.lock().map(|r| r.iter().filter(|(k, _)| k.0 == 's' && k.1 == owner).map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    for (k, (c, n)) in mine {
        if let Ok(c) = conn::get(&c) {
            c.unregister(n);
            c.notify(Op::SearchCancel { search: n });
        }
        RUNNING.lock().unwrap().remove(&k);
    }
}

pub async fn search_files(r: Remote, mut opts: omega_core::search::SearchOptions) -> Result<Vec<String>, String> {
    opts.files = opts.files.iter().filter_map(|f| super::of(f).filter(|x| x.conn == r.conn).map(|x| x.path)).collect();
    let files: Vec<String> = r.call(Op::SearchFiles { root: r.path.clone(), opts }).await?;
    Ok(files.iter().map(|f| r.local(f)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_in_commands_become_server_paths() {
        assert_eq!(strip("b1", "uv run ssh://b1/srv/app/main.py"), "uv run /srv/app/main.py");
        assert_eq!(strip("b1", "'ssh://b1/a b/x.py' ssh://b1/y"), "'/a b/x.py' /y");
        assert_eq!(strip("w", "python ssh://w/C:/Users/me/x.py"), "python C:/Users/me/x.py");
        assert_eq!(strip("b1", "ssh://b1"), "/");
        // Another connection's paths stay as they are.
        assert_eq!(strip("b1", "cat ssh://b2/x"), "cat ssh://b2/x");
        assert_eq!(strip("b1", "no paths"), "no paths");
    }
}

/// A private folder on the server for building or copying `file` (see `lang_shadow`):
/// `~/.omega-server/work/<window>/<hash>/<part>`. Returns it as a remote path.
pub async fn work_dir(owner: &str, r: &Remote, hash: &str, part: &str) -> Result<String, String> {
    let c = conn::get(&r.conn)?;
    let home = c.info().home;
    let home = super::of(&home).map(|h| h.path).unwrap_or_else(|| "/".into());
    let dir = format!("{}/.omega-server/work/{}/{hash}/{part}", home.trim_end_matches('/'), owner.replace(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-', "_"));
    r.call::<()>(Op::CreateDir { root: None, path: dir.clone() }).await?;
    Ok(r.local(&dir))
}

/// Omega's tools folder on the server, `~/.omega-server/tools`, as a remote path.
pub async fn tools_dir(r: &Remote) -> Result<String, String> {
    let c = conn::get(&r.conn)?;
    let home = super::of(&c.info().home).map(|h| h.path).unwrap_or_else(|| "/".into());
    let dir = format!("{}/.omega-server/tools", home.trim_end_matches('/'));
    r.call::<()>(Op::CreateDir { root: None, path: dir.clone() }).await?;
    Ok(r.local(&dir))
}

/// Compiles a LaTeX document on its server; the PDF and the files of messages are remote paths.
pub async fn latex(r: Remote, content: String) -> Result<omega_core::latex::CompileResult, String> {
    let c = conn::get(&r.conn)?;
    // The first run fetches the LaTeX format and packages, which can take minutes.
    let v = c.request(Op::LatexCompile { path: r.path.clone(), content }, std::time::Duration::from_secs(900)).await?;
    let mut res: omega_core::latex::CompileResult = serde_json::from_value(v).map_err(|e| e.to_string())?;
    let map = |p: &str| if p.is_empty() { String::new() } else { r.local(p) };
    res.pdf = res.pdf.as_deref().map(map);
    for d in &mut res.diagnostics {
        d.file = map(&d.file);
    }
    for b in &mut res.sync {
        b.file = map(&b.file);
    }
    Ok(res)
}
