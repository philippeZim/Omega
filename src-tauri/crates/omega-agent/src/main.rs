//! omega-agent: started by Omega over SSH on the server, it answers file requests on stdin/stdout
//! (see `omega_core::proto`). It opens no port and ends when Omega closes the connection.

mod procs;

use omega_core::fs;
use omega_core::proto::{self, Bytes, Hello, Message, Op, Request};
use std::sync::atomic::{AtomicBool, Ordering};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

type Watchers = Arc<Mutex<HashMap<u64, notify::RecommendedWatcher>>>;

/// Cancel flags of guests' searches (by token) and LaTeX jobs (by job id).
static GUEST_RUNS: std::sync::LazyLock<Mutex<HashMap<u64, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);
static GUEST_JOBS: std::sync::LazyLock<Mutex<HashMap<String, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);

/// Runs `f` with a cancel flag registered under `token`, removed afterwards.
fn guest_run<T>(token: u64, f: impl FnOnce(&dyn Fn() -> bool) -> T) -> T {
    let flag = GUEST_RUNS.lock().unwrap().entry(token).or_default().clone();
    let r = f(&|| flag.load(Ordering::SeqCst));
    GUEST_RUNS.lock().unwrap().remove(&token);
    r
}

/// Cancel flags of running searches.
static SEARCHES: std::sync::LazyLock<Mutex<HashMap<u64, Arc<AtomicBool>>>> = std::sync::LazyLock::new(Default::default);

fn main() {
    // Run by the login shell to report its environment (see `procs::login_env`).
    if std::env::args().nth(1).as_deref() == Some("--print-env") {
        procs::print_env();
        return;
    }
    // Read in the background right away: the first program start shouldn't wait for the profile.
    std::thread::spawn(|| {
        procs::login_env();
    });
    let (tx, rx) = mpsc::channel::<Message>();
    // One writer, so frames of parallel replies never interleave.
    let writer = std::thread::spawn(move || {
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        if std::io::Write::write_all(&mut out, proto::MAGIC).and_then(|_| std::io::Write::flush(&mut out)).is_err() {
            return;
        }
        for msg in rx {
            if proto::write_frame(&mut out, &msg).is_err() {
                break;
            }
        }
    });
    let watchers: Watchers = Default::default();
    let mut input = std::io::BufReader::new(std::io::stdin().lock());
    loop {
        let raw: Value = match proto::read_frame(&mut input) {
            Ok(Some(r)) => r,
            // Omega closed the connection, or the stream broke.
            Ok(None) | Err(_) => break,
        };
        let req: Request = match serde_json::from_value(raw.clone()) {
            Ok(r) => r,
            // A request this agent doesn't know (another version): answer it instead of ending.
            Err(_) => {
                let id = raw.get("id").and_then(Value::as_u64).unwrap_or(0);
                let _ = tx.send(Message::Reply { id, ok: None, err: Some("agent:unsupported".into()) });
                continue;
            }
        };
        let tx = tx.clone();
        let watchers = watchers.clone();
        // Each request on its own thread: a slow walk or big read never holds up the others.
        std::thread::spawn(move || {
            let id = req.id;
            let reply = match handle(req.op, &tx, &watchers) {
                Ok(v) => Message::Reply { id, ok: Some(v), err: None },
                Err(e) => Message::Reply { id, ok: None, err: Some(e) },
            };
            let _ = tx.send(reply);
        });
    }
    drop(tx);
    // Omega is gone: nothing it started may keep running on the server.
    procs::kill_all();
    procs::pty_kill_all();
    // Watchers hold senders too; exit instead of waiting for them.
    let _ = writer;
    std::process::exit(0);
}

fn root(r: &Option<String>) -> Option<PathBuf> {
    r.as_ref().map(PathBuf::from)
}

fn bytes(b: Vec<u8>) -> Value {
    serde_json::to_value(Bytes(b)).unwrap_or(Value::Null)
}

fn to<T: serde::Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

fn handle(op: Op, tx: &Sender<Message>, watchers: &Watchers) -> Result<Value, String> {
    match op {
        Op::Hello => to(Hello {
            protocol: proto::PROTOCOL,
            version: env!("CARGO_PKG_VERSION").into(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            home: home().map(fs::norm).unwrap_or_default(),
        }),
        Op::ListDir { path } => to(fs::list_dir(&path)?),
        Op::ReadFile { path } => to(fs::read_file(&path)?),
        Op::ReadHead { path } => to(fs::read_file_head(&path)?),
        Op::ReadLarge { path } => Ok(bytes(fs::read_large(&path)?)),
        Op::ReadView { path } => Ok(bytes(fs::read_view(&path, fs::MAX_VIEW_FILE)?)),
        Op::ReadRange { path, offset, length, size, modified } => Ok(bytes(fs::read_range(&path, offset, length, fs::MAX_RANGE_READ, size, modified)?)),
        Op::FileInfo { path } => to(fs::file_info(&path)?),
        Op::WriteFile { path, data } => to(fs::write_file(&path, &data.0)?),
        Op::CreateFile { root: r, path } => to(fs::create_file_in(root(&r).as_deref(), &path)?),
        Op::CreateDir { root: r, path } => to(fs::create_dir_in(root(&r).as_deref(), &path)?),
        Op::Rename { root: r, from, to: dest } => to(fs::rename_in(root(&r).as_deref(), &from, &dest)?),
        Op::CopyInto { root: r, sources, dir } => to(fs::copy_into_in(root(&r).as_deref(), sources, &dir)?),
        Op::CreateFileBytes { root: r, dir, name, data } => to(fs::create_file_bytes_in(root(&r).as_deref(), &dir, &name, &data.0)?),
        Op::Delete { path } => to(fs::delete_path(&path)?),
        Op::Exists { path } => to(fs::path_exists(&path)),
        Op::ListFiles { root } => to(fs::collect_files(&root, 50_000)),
        Op::Watch { watch, path } => {
            let w = watch_dir(watch, &path, tx.clone())?;
            watchers.lock().map_err(|e| e.to_string())?.insert(watch, w);
            Ok(json!(null))
        }
        Op::Unwatch { watch } => {
            watchers.lock().map_err(|e| e.to_string())?.remove(&watch);
            Ok(json!(null))
        }
        Op::Which { cmd } => to(procs::which(&cmd).map(fs::norm)),
        Op::RefreshEnv => {
            procs::refresh_env();
            Ok(json!(null))
        }
        Op::Run { proc, cmd, args, cwd, env, stdin, timeout_ms } => to(procs::run(proc, &cmd, &args, cwd.as_deref(), &env, stdin, timeout_ms)?),
        Op::Spawn { proc, cmd, args, cwd, env, framed, tcp } => to(procs::spawn(proc, &cmd, &args, cwd.as_deref(), &env, framed, tcp, tx)?),
        Op::Connect { proc, port } => to(procs::connect(proc, port, tx)?),
        Op::Send { proc, msg } => to(procs::send(proc, &msg)?),
        Op::Kill { proc } => {
            procs::kill(proc);
            Ok(json!(null))
        }
        Op::PtySpawn { pty, cwd, cols, rows, command, env, guest } => to(procs::pty_spawn(pty, cwd.as_deref(), cols, rows, command.as_deref(), &env, guest, tx)?),
        Op::PtyForeground { pty } => to(procs::pty_foreground(pty)),
        Op::PtyWrite { pty, data } => to(procs::pty_write(pty, &data.0)?),
        Op::PtyResize { pty, cols, rows } => to(procs::pty_resize(pty, cols, rows)?),
        Op::PtyKill { pty } => {
            procs::pty_kill(pty);
            Ok(json!(null))
        }
        Op::Git { root, args } => to(omega_core::git::git(&procs::plain, &root, args)?),
        Op::GitStatus { root } => to(omega_core::git::status(&procs::plain, &root)?),
        Op::GitHeadFile { root, path } => to(omega_core::git::head_file(&procs::plain, &root, path, fs::MAX_TEXT_FILE)?),
        Op::GitBlame { root, path, contents, no_textconv } => to(omega_core::git::blame(&procs::plain, root, path, contents, no_textconv)?),
        Op::Search { search, root, opts } => {
            let flag = Arc::new(AtomicBool::new(false));
            SEARCHES.lock().map_err(|e| e.to_string())?.insert(search, flag.clone());
            let cancelled = || flag.load(Ordering::SeqCst);
            let mut emit = |hits: Vec<omega_core::search::Hit>| {
                let _ = tx.send(Message::SearchHits { search, hits });
            };
            let sum = omega_core::search::search_streaming(&root, &opts, &cancelled, &mut emit);
            SEARCHES.lock().map_err(|e| e.to_string())?.remove(&search);
            to(sum)
        }
        Op::SearchCancel { search } => {
            if let Some(f) = SEARCHES.lock().map_err(|e| e.to_string())?.get(&search) {
                f.store(true, Ordering::SeqCst);
            }
            Ok(json!(null))
        }
        Op::SearchFiles { root, opts } => to(omega_core::search::matching_files(&root, &opts)?),
        Op::LatexCompile { path, content } => to(procs::latex(&path, &content)?),
        Op::GuestPathOk { root, path } => to(omega_core::guest::guest_path_ok(Path::new(&root), Path::new(&path))),
        Op::GuestReadBounded { root, path, max } => {
            let ok = omega_core::guest::guest_path_ok(Path::new(&root), Path::new(&path));
            to(if ok { omega_core::guest::read_bounded_text(Path::new(&path), max) } else { omega_core::guest::BoundedRead::Missing })
        }
        Op::GuestTreeHasGit { path } => to(omega_core::guest::tree_has_git(Path::new(&path), omega_core::guest::GIT_SCAN_LIMIT)),
        Op::GuestHooksCheck { root, paths } => to(omega_core::guest::hooks_check(&procs::plain, &root, &paths)),
        Op::GuestSearch { token, root, query } => to(guest_run(token, |stopped| omega_core::guest::run_guest_search(&root, &query, stopped))?),
        Op::GuestMatching { token, root, query } => to(guest_run(token, |stopped| omega_core::guest::run_guest_matching(&root, &query, stopped))?),
        Op::GuestList { token, root } => to(guest_run(token, |stopped| omega_core::guest::run_guest_list(&root, stopped))?),
        Op::GuestCancel { token } => {
            GUEST_RUNS.lock().map_err(|e| e.to_string())?.entry(token).or_default().store(true, Ordering::SeqCst);
            Ok(json!(null))
        }
        Op::GuestReadText { root, rel } => to(omega_core::guest::read_guest_file(&root, &rel)),
        Op::GuestWriteCheck { root, rel } => to(omega_core::guest::check_guest_write(&root, &rel)?),
        Op::GuestWriteText { root, rel, expected, content } => to(omega_core::guest::write_guest_file(&root, &rel, &expected, &content)?),
        Op::GuestImage { root, rel } => to(omega_core::guest_latex::read_image(Path::new(&root), &rel).map_err(str::to_string)?),
        Op::GuestLatex { job, root, file, content, overlays } => {
            let tectonic = procs::which("tectonic").ok_or("tectonic_missing")?;
            let cache = home().map(|h| h.join(".omega-server").join("latex-guest")).ok_or("compile_failed")?;
            let cancel = GUEST_JOBS.lock().map_err(|e| e.to_string())?.entry(job.clone()).or_default().clone();
            let req = omega_core::guest_latex::Request { root: root.as_deref().map(Path::new), file: file.as_deref(), content: &content, overlays: &overlays };
            let r = omega_core::guest_latex::compile_job(&procs::at, &tectonic, &cache, &req, &cancel, &|_| {});
            GUEST_JOBS.lock().map_err(|e| e.to_string())?.remove(&job);
            to(r.map_err(str::to_string)?)
        }
        Op::GuestLatexCancel { job } => {
            GUEST_JOBS.lock().map_err(|e| e.to_string())?.entry(job).or_default().store(true, Ordering::SeqCst);
            Ok(json!(null))
        }
    }
}

fn home() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from)
}

/// Watches `path` recursively and sends debounced `Changed` batches, like Omega's local `watch_dir`.
fn watch_dir(watch: u64, path: &str, tx: Sender<Message>) -> Result<notify::RecommendedWatcher, String> {
    use notify::EventKind;
    use std::collections::BTreeSet;
    use std::time::Duration;

    let (ev_tx, ev_rx) = mpsc::channel::<(PathBuf, bool)>();
    let root = PathBuf::from(path);
    let watcher = fs::watch_tree(Path::new(path), move |res: notify::Result<notify::Event>| {
        let Ok(ev) = res else { return };
        let structural = matches!(ev.kind, EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(notify::event::ModifyKind::Name(_)));
        if !structural && !matches!(ev.kind, EventKind::Modify(_)) {
            return;
        }
        for p in ev.paths {
            if !fs::hidden_below(&root, &p) {
                let _ = ev_tx.send((p, structural));
            }
        }
    })?;
    std::thread::spawn(move || {
        // Ends when the watcher (the sender) is dropped by `Unwatch`.
        while let Ok(first) = ev_rx.recv() {
            let (mut dirs, mut files) = (BTreeSet::new(), BTreeSet::new());
            let mut add = |(p, structural): (PathBuf, bool)| {
                if structural {
                    if let Some(parent) = p.parent() {
                        dirs.insert(fs::norm(parent));
                    }
                }
                files.insert(fs::norm(&p));
            };
            add(first);
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(1) {
                match ev_rx.recv_timeout(Duration::from_millis(250)) {
                    Ok(x) => add(x),
                    Err(_) => break,
                }
            }
            if tx.send(Message::Changed { watch, dirs: dirs.into_iter().collect(), files: files.into_iter().collect() }).is_err() {
                break;
            }
        }
    });
    Ok(watcher)
}
