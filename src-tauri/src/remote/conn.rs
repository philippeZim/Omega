//! A live connection: the `ssh` process running omega-agent, a writer thread feeding its stdin,
//! a reader thread matching replies to requests and turning watch batches into `fs-changed`.

use super::{RemoteInfo, emit_state, local_path};
use omega_core::proto::{self, Hello, Message, Op, Request};
use serde_json::Value;
use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, ChildStdin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use tauri::AppHandle;
use tokio::sync::oneshot;

type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>;

pub struct Conn {
    pub id: String,
    hello: Hello,
    to_agent: mpsc::Sender<Request>,
    pending: Pending,
    next: AtomicU64,
    /// Watch id → (app, window) that gets the `fs-changed` batches.
    watches: Mutex<HashMap<u64, (AppHandle, String)>>,
    /// Process, terminal and search ids → where their output goes.
    sinks: Mutex<HashMap<u64, Sink>>,
    child: Mutex<Child>,
    reader: Mutex<Option<Box<dyn Read + Send>>>,
    /// The end of ssh's stderr, for the message when the connection drops.
    stderr: Arc<Mutex<String>>,
    /// Set by `disconnect`, so the drop isn't reported as an error.
    closing: AtomicBool,
}

static CONNS: LazyLock<Mutex<HashMap<String, Arc<Conn>>>> = LazyLock::new(Default::default);
static CONNECTING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

pub fn get(id: &str) -> Result<Arc<Conn>, String> {
    CONNS.lock().map_err(|e| e.to_string())?.get(id).cloned().ok_or_else(|| "ssh:disconnected".to_string())
}

pub fn connected() -> Vec<String> {
    CONNS.lock().map(|c| c.keys().cloned().collect()).unwrap_or_default()
}

pub fn connect_lock(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    CONNECTING.lock().unwrap().entry(id.to_string()).or_default().clone()
}

impl Conn {
    /// Wraps an `ssh` process whose agent already answered `Hello`. `reader` is its stdout, past
    /// the agent's magic and the hello reply.
    pub fn new(id: String, hello: Hello, child: Child, stdin: ChildStdin, reader: Box<dyn Read + Send>, stderr: Arc<Mutex<String>>) -> Arc<Conn> {
        let (to_agent, rx) = mpsc::channel::<Request>();
        std::thread::spawn(move || {
            let mut w = std::io::BufWriter::new(stdin);
            for req in rx {
                if proto::write_frame(&mut w, &req).is_err() {
                    break;
                }
            }
        });
        Arc::new(Conn {
            id,
            hello,
            to_agent,
            pending: Default::default(),
            next: AtomicU64::new(1),
            watches: Default::default(),
            sinks: Default::default(),
            child: Mutex::new(child),
            reader: Mutex::new(Some(reader)),
            stderr,
            closing: AtomicBool::new(false),
        })
    }

    pub fn info(&self) -> RemoteInfo {
        RemoteInfo { id: self.id.clone(), home: local_path(&self.id, &self.hello.home), os: self.hello.os.clone() }
    }

    pub async fn request(&self, op: Op, timeout: std::time::Duration) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().map_err(|e| e.to_string())?.insert(id, tx);
        if self.to_agent.send(Request { id, op }).is_err() {
            self.pending.lock().map_err(|e| e.to_string())?.remove(&id);
            return Err("ssh:disconnected".into());
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("ssh:disconnected".into()),
            Err(_) => {
                self.pending.lock().map_err(|e| e.to_string())?.remove(&id);
                Err("ssh:timeout".into())
            }
        }
    }

    /// A new id for a process, terminal or search, with the window its output goes to.
    pub fn register(&self, sink: Sink) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.sinks.lock().unwrap().insert(id, sink);
        id
    }

    pub fn unregister(&self, id: u64) {
        self.sinks.lock().unwrap().remove(&id);
    }

    /// Sends `op` without waiting for its reply.
    pub fn notify(&self, op: Op) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let _ = self.to_agent.send(Request { id, op });
    }

    pub async fn watch(self: Arc<Self>, app: AppHandle, owner: String, path: String) -> Result<WatchHandle, String> {
        let watch = self.next.fetch_add(1, Ordering::Relaxed);
        self.watches.lock().map_err(|e| e.to_string())?.insert(watch, (app, owner));
        if let Err(e) = self.request(Op::Watch { watch, path }, super::TIMEOUT).await {
            self.watches.lock().map_err(|e| e.to_string())?.remove(&watch);
            return Err(e);
        }
        Ok(WatchHandle { conn: Arc::downgrade(&self), watch })
    }

    fn fail_pending(&self) {
        if let Ok(mut p) = self.pending.lock() {
            for (_, tx) in p.drain() {
                let _ = tx.send(Err("ssh:disconnected".into()));
            }
        }
    }

    fn kill(&self) {
        if let Ok(mut c) = self.child.lock() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Where output of something running on the server goes: a window and the id it knows it by.
#[derive(Clone)]
pub struct Sink {
    pub app: AppHandle,
    pub owner: String,
    pub id: String,
    pub kind: SinkKind,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SinkKind {
    Proc,
    Pty,
    /// The frontend's search id is `Sink::id`.
    Search,
}

#[derive(serde::Serialize, Clone)]
struct ProcText {
    id: String,
    msg: String,
}

#[derive(serde::Serialize, Clone)]
struct PtyData {
    id: String,
    data: String,
}

#[derive(serde::Serialize, Clone)]
struct PtyExit {
    id: String,
    code: Option<i32>,
}

impl Conn {
    fn sink(&self, id: u64) -> Option<Sink> {
        self.sinks.lock().ok()?.get(&id).cloned()
    }

    fn deliver(&self, msg: Message) {
        use base64::Engine;
        match msg {
            Message::ProcMsg { proc, msg } => {
                if let Some(s) = self.sink(proc) {
                    crate::windows::emit(&s.app, &s.owner, "proc-msg", ProcText { id: s.id, msg });
                }
            }
            Message::ProcLine { proc, line, .. } => {
                if let Some(s) = self.sink(proc) {
                    crate::windows::emit(&s.app, &s.owner, "proc-stderr", ProcText { id: s.id, msg: line });
                }
            }
            Message::ProcExit { proc, .. } => {
                let s = self.sinks.lock().ok().and_then(|mut m| m.remove(&proc));
                if let Some(s) = s {
                    crate::windows::emit(&s.app, &s.owner, "proc-exit", s.id.clone());
                    super::procs::forget(&s);
                }
            }
            Message::PtyData { pty, data } => {
                if let Some(s) = self.sink(pty) {
                    crate::windows::emit(&s.app, &s.owner, "pty-data", PtyData { id: s.id, data: base64::engine::general_purpose::STANDARD.encode(&data.0) });
                }
            }
            Message::PtyExit { pty, code } => {
                let s = self.sinks.lock().ok().and_then(|mut m| m.remove(&pty));
                if let Some(s) = s {
                    super::procs::forget(&s);
                    crate::windows::emit(&s.app, &s.owner, "pty-exit", PtyExit { id: s.id, code });
                }
            }
            Message::SearchHits { search, hits } => {
                if let Some(s) = self.sink(search) {
                    let hits = hits.into_iter().map(|h| omega_core::search::Hit { file: local_path(&self.id, &h.file), ..h }).collect();
                    let id = s.id.parse().unwrap_or(0);
                    crate::windows::emit(&s.app, &s.owner, "search-hits", crate::search::Batch { id, hits });
                }
            }
            Message::Reply { .. } | Message::Changed { .. } => {}
        }
    }

    /// The connection is gone: everything that ran on the server ends for its window.
    fn end_sinks(&self) {
        let all: Vec<(u64, Sink)> = self.sinks.lock().map(|mut m| m.drain().collect()).unwrap_or_default();
        for (_, s) in all {
            super::procs::forget(&s);
            match s.kind {
                SinkKind::Proc => crate::windows::emit(&s.app, &s.owner, "proc-exit", s.id.clone()),
                SinkKind::Pty => crate::windows::emit(&s.app, &s.owner, "pty-exit", PtyExit { id: s.id.clone(), code: None }),
                SinkKind::Search => {}
            }
        }
    }
}

/// Stops a watch on the agent when dropped (the window watches another folder or closed).
pub struct WatchHandle {
    conn: std::sync::Weak<Conn>,
    watch: u64,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        if let Some(c) = self.conn.upgrade() {
            if let Ok(mut w) = c.watches.lock() {
                w.remove(&self.watch);
            }
            c.notify(Op::Unwatch { watch: self.watch });
        }
    }
}

/// Makes a connection live: starts its reader and lists it under its id.
pub fn insert(c: Arc<Conn>, app: AppHandle) {
    let reader = c.reader.lock().unwrap().take();
    if let Ok(mut conns) = CONNS.lock() {
        if let Some(old) = conns.insert(c.id.clone(), c.clone()) {
            old.closing.store(true, Ordering::Relaxed);
            old.kill();
        }
    }
    let Some(mut reader) = reader else { return };
    let weak = Arc::downgrade(&c);
    std::thread::spawn(move || {
        loop {
            let msg: Message = match proto::read_frame(&mut reader) {
                Ok(Some(m)) => m,
                Ok(None) | Err(_) => break,
            };
            let Some(c) = weak.upgrade() else { break };
            match msg {
                Message::Reply { id, ok, err } => {
                    let tx = c.pending.lock().ok().and_then(|mut p| p.remove(&id));
                    if let Some(tx) = tx {
                        let _ = tx.send(match err {
                            Some(e) => Err(e),
                            None => Ok(ok.unwrap_or(Value::Null)),
                        });
                    }
                }
                Message::Changed { watch, dirs, files } => {
                    let target = c.watches.lock().ok().and_then(|w| w.get(&watch).cloned());
                    if let Some((app, owner)) = target {
                        let map = |v: Vec<String>| v.iter().map(|p| local_path(&c.id, p)).collect();
                        crate::windows::emit(&app, &owner, "fs-changed", crate::fs::FsChanged { dirs: map(dirs), files: map(files) });
                    }
                }
                other => c.deliver(other),
            }
        }
        // The ssh process ended (network gone, server rebooted, or we disconnected).
        let Some(c) = weak.upgrade() else { return };
        if let Ok(mut conns) = CONNS.lock() {
            if conns.get(&c.id).is_some_and(|x| Arc::ptr_eq(x, &c)) {
                conns.remove(&c.id);
            }
        }
        c.fail_pending();
        c.end_sinks();
        c.kill();
        let error = if c.closing.load(Ordering::Relaxed) {
            None
        } else {
            let tail = c.stderr.lock().map(|s| s.trim().to_string()).unwrap_or_default();
            Some(if tail.is_empty() { "ssh:lost".to_string() } else { tail })
        };
        emit_state(&app, &c.id, "disconnected", error);
    });
}

pub fn disconnect(id: &str) {
    let c = CONNS.lock().ok().and_then(|mut c| c.remove(id));
    if let Some(c) = c {
        c.closing.store(true, Ordering::Relaxed);
        c.kill();
    }
}

pub fn disconnect_all() {
    let all: Vec<_> = CONNS.lock().map(|mut c| c.drain().map(|(_, v)| v).collect()).unwrap_or_default();
    for c in all {
        c.closing.store(true, Ordering::Relaxed);
        c.kill();
    }
}
