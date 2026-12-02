//! Programs on the server (#314): one-shot runs (builds, git), long-running ones with framed or
//! line output (language servers, debug adapters), TCP connections to debug adapters, terminals.
//! They get the environment of the user's login shell, like a terminal on the server would.

use omega_core::proto::{self, Bytes, Captured, Message};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, LazyLock, Mutex};

// ------------------------------------------------------------------ environment

/// The login shell's environment, read once. A non-interactive `ssh` command doesn't read the
/// profile, so `~/.local/bin`, nvm, cargo etc. would be missing from PATH otherwise.
pub fn login_env() -> Arc<HashMap<String, String>> {
    if let Some(e) = ENV.lock().unwrap().clone() {
        return e;
    }
    // Read outside the lock: the profile can take seconds.
    let e = Arc::new(read_login_env().unwrap_or_else(|| std::env::vars().collect()));
    ENV.lock().unwrap().get_or_insert(e).clone()
}

static ENV: Mutex<Option<Arc<HashMap<String, String>>>> = Mutex::new(None);

/// Reads the login environment again (a tool was just installed into a new PATH folder).
pub fn refresh_env() {
    let e = Arc::new(read_login_env().unwrap_or_else(|| std::env::vars().collect()));
    *ENV.lock().unwrap() = Some(e);
}

#[cfg(unix)]
fn read_login_env() -> Option<HashMap<String, String>> {
    let shell = login_shell();
    let exe = std::env::current_exe().ok()?;
    let exe = exe.to_str()?;
    if exe.contains('\'') {
        return None;
    }
    // The agent prints the environment it inherits from the login shell, as JSON.
    let mut child = Command::new(&shell)
        .args(["-l", "-c", &format!("'{exe}' --print-env")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        let _ = tx.send(s);
    });
    // A profile that waits for input must not hold up the agent.
    let text = rx.recv_timeout(std::time::Duration::from_secs(8)).ok();
    let _ = child.kill();
    let _ = child.wait();
    let text = text?;
    let start = text.find("\u{1}OMEGA-ENV")? + "\u{1}OMEGA-ENV".len();
    let env: HashMap<String, String> = serde_json::from_str(text[start..].trim()).ok()?;
    env.contains_key("PATH").then_some(env)
}

#[cfg(not(unix))]
fn read_login_env() -> Option<HashMap<String, String>> {
    None
}

/// `--print-env`: the environment as JSON after a marker (profiles may print before).
pub fn print_env() {
    let env: HashMap<String, String> = std::env::vars().collect();
    println!("\u{1}OMEGA-ENV{}", serde_json::to_string(&env).unwrap_or_default());
}

#[cfg(unix)]
pub fn login_shell() -> String {
    std::env::var("SHELL").ok().filter(|s| Path::new(s).is_file()).unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh".into() } else if Path::new("/bin/bash").is_file() { "/bin/bash".into() } else { "/bin/sh".into() })
}

fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// A program on the login PATH (with the Windows extensions).
pub fn which(cmd: &str) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let env = login_env();
    let exts: Vec<String> = if cfg!(windows) {
        env.get("PATHEXT").or(env.get("Pathext")).map(|s| s.split(';').map(|e| e.to_lowercase()).collect()).unwrap_or_else(|| vec![".exe".into(), ".cmd".into(), ".bat".into()])
    } else {
        Vec::new()
    };
    let try_file = |p: PathBuf| -> Option<PathBuf> {
        if cfg!(windows) {
            if p.extension().is_some() && p.is_file() {
                return Some(p);
            }
            exts.iter().map(|e| PathBuf::from(format!("{}{e}", p.display()))).find(|c| c.is_file())
        } else {
            is_executable(&p).then_some(p)
        }
    };
    if cmd.contains('/') || cmd.contains('\\') {
        return try_file(PathBuf::from(cmd));
    }
    let path = env.get("PATH").or(env.get("Path")).cloned().unwrap_or_default();
    std::env::split_paths(&path).find_map(|d| try_file(d.join(cmd)))
}

#[cfg(unix)]
fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// A `Command` for a program on the server: login environment, `cwd` (home if missing).
pub fn command(cmd: &str, args: &[String], cwd: Option<&str>, env: &[(String, String)]) -> Result<Command, String> {
    let exe = which(cmd).ok_or_else(|| format!("proc:not_found:{cmd}"))?;
    let mut c = Command::new(exe);
    c.env_clear().envs(login_env().iter()).envs(env.iter().cloned()).args(args);
    c.current_dir(cwd.map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(home));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    Ok(c)
}

/// A program by its path, with the login environment.
pub fn at(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.env_clear().envs(login_env().iter());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

/// Compiles a LaTeX document like Omega does locally, in `~/.omega-server/latex/<root hash>`.
pub fn latex(path: &str, content: &str) -> Result<omega_core::latex::CompileResult, String> {
    use std::hash::{Hash, Hasher};
    let started = std::time::Instant::now();
    let tectonic = which("tectonic").ok_or("TECTONIC_MISSING")?;
    let src = PathBuf::from(path);
    let root = omega_core::latex::find_root(&src, content);
    let root_dir = root.parent().map(Path::to_path_buf).unwrap_or_else(home);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    root.hash(&mut h);
    let build = home().join(".omega-server").join("latex").join(format!("{:x}", h.finish()));
    std::fs::create_dir_all(&build).map_err(|e| e.to_string())?;
    let name = omega_core::latex::prepare_build(&build, &root, &root_dir, &src, content)?;
    omega_core::latex::run_and_collect(&at, &tectonic, &build, &root_dir, &name, started, &mut |mut c, _| c.output())
}

/// git and other helpers by name, with the login environment.
pub fn plain(program: &str) -> Command {
    let mut c = Command::new(which(program).unwrap_or_else(|| PathBuf::from(program)));
    c.env_clear().envs(login_env().iter());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    c
}

// ------------------------------------------------------------------ running programs

enum Entry {
    /// A process with its stdin (framed writes go there), killed as a whole group on Unix.
    Child { child: Child, stdin: Option<Box<dyn Write + Send>> },
    /// A TCP connection to a debug adapter.
    Tcp(std::net::TcpStream),
}

static PROCS: LazyLock<Mutex<HashMap<u64, Entry>>> = LazyLock::new(Default::default);

fn group(c: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(c, 0);
    let _ = c;
}

fn kill_child(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        // The process leads its own group: end what it started too.
        libc::killpg(child.id() as i32, libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn kill(proc: u64) {
    let e = PROCS.lock().unwrap().remove(&proc);
    match e {
        Some(Entry::Child { mut child, .. }) => kill_child(&mut child),
        Some(Entry::Tcp(s)) => {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        None => {}
    }
}

pub fn kill_all() {
    let all: Vec<u64> = PROCS.lock().unwrap().keys().copied().collect();
    for p in all {
        kill(p);
    }
}

fn drain(pipe: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = BufReader::new(pipe).read_to_end(&mut bytes);
        let _ = tx.send(String::from_utf8_lossy(&bytes).to_string());
    });
    rx
}

/// `Op::Run`: to the end, or until `Kill` / the time limit.
#[allow(clippy::too_many_arguments)]
pub fn run(proc: Option<u64>, cmd: &str, args: &[String], cwd: Option<&str>, env: &[(String, String)], stdin: Option<Bytes>, timeout_ms: Option<u64>) -> Result<Captured, String> {
    let mut c = command(cmd, args, cwd, env)?;
    group(&mut c);
    let mut child = c.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{cmd}: {e}"))?;
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data.0);
        });
    }
    let out = drain(child.stdout.take().unwrap());
    let err = drain(child.stderr.take().unwrap());
    let deadline = timeout_ms.map(|t| std::time::Instant::now() + std::time::Duration::from_millis(t));
    let key = id_key(proc);
    PROCS.lock().unwrap().insert(key, Entry::Child { child, stdin: None });
    let code = loop {
        {
            let mut map = PROCS.lock().unwrap();
            match map.get_mut(&key) {
                // Killed by `Kill`.
                None => break None,
                Some(Entry::Child { child, .. }) => {
                    if let Ok(Some(st)) = child.try_wait() {
                        map.remove(&key);
                        break Some(st.code().unwrap_or(-1));
                    }
                }
                Some(Entry::Tcp(_)) => break None,
            }
        }
        if deadline.is_some_and(|d| std::time::Instant::now() > d) {
            kill(key);
            return Err("proc:timeout".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    };
    let wait = std::time::Duration::from_millis(if code.is_some() { 2000 } else { 0 });
    Ok(Captured { code: code.unwrap_or(-1), stdout: out.recv_timeout(wait).unwrap_or_default(), stderr: err.recv_timeout(wait).unwrap_or_default() })
}

/// Runs without a `proc` id get a private key no `Kill` can name.
fn id_key(proc: Option<u64>) -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 62);
    proc.unwrap_or_else(|| NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| e.to_string())
}

/// `Op::Spawn`. Returns the port that replaced `{port}` (0 without `tcp`).
#[allow(clippy::too_many_arguments)]
pub fn spawn(proc: u64, cmd: &str, args: &[String], cwd: Option<&str>, env: &[(String, String)], framed: bool, tcp: bool, tx: &Sender<Message>) -> Result<u16, String> {
    let port = if tcp { free_port()? } else { 0 };
    let args: Vec<String> = args.iter().map(|a| if tcp { a.replace("{port}", &port.to_string()) } else { a.clone() }).collect();
    let mut c = command(cmd, &args, cwd, env)?;
    group(&mut c);
    let mut child = c
        .stdin(if tcp { Stdio::null() } else { Stdio::piped() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    let stdin = child.stdin.take().map(|s| Box::new(s) as Box<dyn Write + Send>);
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    PROCS.lock().unwrap().insert(proc, Entry::Child { child, stdin });
    lines(proc, true, stderr, tx.clone());
    if framed {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stdout);
            while let Some(body) = proto::read_lsp_message(&mut r) {
                if tx.send(Message::ProcMsg { proc, msg: String::from_utf8_lossy(&body).into() }).is_err() {
                    return;
                }
            }
            finished(proc, &tx);
        });
    } else {
        let tx2 = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx2.send(Message::ProcLine { proc, err: false, line }).is_err() {
                    return;
                }
            }
            finished(proc, &tx2);
        });
    }
    Ok(port)
}

fn lines(proc: u64, err: bool, pipe: impl Read + Send + 'static, tx: Sender<Message>) {
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if tx.send(Message::ProcLine { proc, err, line }).is_err() {
                return;
            }
        }
    });
}

/// The output ended: report the exit code (None if `Kill` already removed it).
fn finished(proc: u64, tx: &Sender<Message>) {
    let entry = PROCS.lock().unwrap().remove(&proc);
    let code = match entry {
        Some(Entry::Child { mut child, .. }) => child.wait().ok().and_then(|s| s.code()),
        _ => None,
    };
    let _ = tx.send(Message::ProcExit { proc, code });
}

/// `Op::Connect`: retries for 10 s, like Omega's local `proc_connect`.
pub fn connect(proc: u64, port: u16, tx: &Sender<Message>) -> Result<(), String> {
    let mut last = String::new();
    let mut stream = None;
    for _ in 0..100 {
        match std::net::TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let stream = stream.ok_or_else(|| format!("proc:connect_failed:{port}: {last}"))?;
    let reader = stream.try_clone().map_err(|e| e.to_string())?;
    PROCS.lock().unwrap().insert(proc, Entry::Tcp(stream));
    let tx = tx.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(reader);
        while let Some(body) = proto::read_lsp_message(&mut r) {
            if tx.send(Message::ProcMsg { proc, msg: String::from_utf8_lossy(&body).into() }).is_err() {
                return;
            }
        }
        PROCS.lock().unwrap().remove(&proc);
        let _ = tx.send(Message::ProcExit { proc, code: None });
    });
    Ok(())
}

/// `Op::Send`: one framed message.
pub fn send(proc: u64, msg: &str) -> Result<(), String> {
    let mut map = PROCS.lock().unwrap();
    match map.get_mut(&proc) {
        Some(Entry::Child { stdin: Some(w), .. }) => proto::write_lsp_message(w, msg).map_err(|e| e.to_string()),
        Some(Entry::Tcp(s)) => proto::write_lsp_message(s, msg).map_err(|e| e.to_string()),
        _ => Err("proc:not_connected".into()),
    }
}

// ------------------------------------------------------------------ terminals

struct Pty {
    master: Box<dyn portable_pty::MasterPty + Send>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    guest: bool,
    /// Input not yet taken by the program (bounded for guests).
    queued: Arc<std::sync::atomic::AtomicUsize>,
}

/// Input a guest may queue for a program that stops reading, like Omega's local limit.
const GUEST_QUEUE_BYTES: usize = 64 * 1024;
/// A guest's shell output reaches Omega at most this fast (Omega's local pacing).
const GUEST_OUTPUT_BYTES_PER_SEC: f64 = 1024.0 * 1024.0;
const GUEST_OUTPUT_BURST: f64 = 128.0 * 1024.0;

static PTYS: LazyLock<Mutex<HashMap<u64, Pty>>> = LazyLock::new(Default::default);

fn pty_command(cwd: &str, command: Option<&str>) -> portable_pty::CommandBuilder {
    use portable_pty::CommandBuilder;
    #[cfg(unix)]
    let mut c = {
        let shell = login_shell();
        let mut c = CommandBuilder::new(&shell);
        match command {
            Some(cmd) => {
                // A login shell that doesn't speak POSIX (fish) runs commands through /bin/sh.
                let posix = shell.rsplit('/').next().is_some_and(|n| matches!(n, "bash" | "zsh" | "sh" | "dash" | "ksh" | "mksh"));
                if !posix {
                    c = CommandBuilder::new("/bin/sh");
                }
                c.args(["-l", "-c", cmd]);
            }
            None => c.arg("-l"),
        }
        c
    };
    #[cfg(windows)]
    let mut c = {
        match command {
            Some(cmd) => {
                let mut c = CommandBuilder::new("cmd.exe");
                c.args(["/D", "/V:OFF", "/C", cmd]);
                c
            }
            None => {
                let ps = which("pwsh").map(|p| p.display().to_string()).unwrap_or_else(|| "powershell.exe".into());
                let mut c = CommandBuilder::new(ps);
                c.arg("-NoLogo");
                c
            }
        }
    };
    c.env_clear();
    for (k, v) in login_env().iter() {
        c.env(k, v);
    }
    c.cwd(cwd);
    c
}

#[allow(clippy::too_many_arguments)]
pub fn pty_spawn(pty: u64, cwd: Option<&str>, cols: u16, rows: u16, command: Option<&str>, env: &[(String, String)], guest: bool, tx: &Sender<Message>) -> Result<(), String> {
    use portable_pty::{PtySize, native_pty_system};
    let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    let dir = cwd.map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(home);
    let mut cmd = pty_command(&dir.to_string_lossy(), command);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "Omega");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    PTYS.lock().unwrap().insert(pty, Pty { master: pair.master, writer: Arc::new(Mutex::new(writer)), child, guest, queued: Default::default() });
    let tx = tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        let (mut tokens, mut last) = (GUEST_OUTPUT_BURST, std::time::Instant::now());
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(Message::PtyData { pty, data: Bytes(buf[..n].to_vec()) }).is_err() {
                        return;
                    }
                    if guest {
                        // The reader waits, so the PTY holds the program back (`yes`).
                        let now = std::time::Instant::now();
                        tokens = (tokens + now.duration_since(last).as_secs_f64() * GUEST_OUTPUT_BYTES_PER_SEC).min(GUEST_OUTPUT_BURST) - n as f64;
                        last = now;
                        if tokens < 0.0 {
                            std::thread::sleep(std::time::Duration::from_secs_f64(-tokens / GUEST_OUTPUT_BYTES_PER_SEC));
                        }
                    }
                }
            }
        }
        let ended = PTYS.lock().unwrap().remove(&pty);
        let code = ended.and_then(|mut p| p.child.wait().ok().map(|s| s.exit_code() as i32));
        let _ = tx.send(Message::PtyExit { pty, code });
    });
    Ok(())
}

pub fn pty_write(pty: u64, data: &[u8]) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let (w, guest, queued) = PTYS.lock().unwrap().get(&pty).map(|p| (p.writer.clone(), p.guest, p.queued.clone())).ok_or("terminal does not exist")?;
    if guest && queued.load(Ordering::SeqCst) + data.len() > GUEST_QUEUE_BYTES {
        return Err("pty:busy".into());
    }
    queued.fetch_add(data.len(), Ordering::SeqCst);
    // Written outside the map's lock: a full PTY buffer blocks only this terminal.
    let res = {
        let mut w = w.lock().unwrap();
        w.write_all(data).and_then(|_| w.flush()).map_err(|e| e.to_string())
    };
    queued.fetch_sub(data.len(), Ordering::SeqCst);
    res
}

/// The foreground process's arguments, for Omega's check whether a shell waits for commands.
pub fn pty_foreground(pty: u64) -> Option<Vec<String>> {
    #[cfg(unix)]
    {
        let leader = PTYS.lock().unwrap().get(&pty)?.master.process_group_leader()?;
        return process_args(leader);
    }
    #[cfg(not(unix))]
    {
        let _ = pty;
        None
    }
}

#[cfg(target_os = "linux")]
fn process_args(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let args: Vec<String> = raw.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    (!args.is_empty()).then_some(args)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn process_args(pid: i32) -> Option<Vec<String>> {
    let out = Command::new("/bin/ps").args(["-ww", "-o", "args=", "-p", &pid.to_string()]).output().ok()?;
    let args: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
    (out.status.success() && !args.is_empty()).then_some(args)
}

pub fn pty_resize(pty: u64, cols: u16, rows: u16) -> Result<(), String> {
    if let Some(p) = PTYS.lock().unwrap().get(&pty) {
        p.master.resize(portable_pty::PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn pty_kill(pty: u64) {
    let p = PTYS.lock().unwrap().remove(&pty);
    if let Some(mut p) = p {
        // The shell leads its own session: end what runs in it too (background jobs, `nohup`).
        #[cfg(unix)]
        if let Some(pid) = p.child.process_id().map(|x| x as i32).filter(|x| *x > 1) {
            if matches!(p.child.try_wait(), Ok(None)) {
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            #[cfg(target_os = "linux")]
            for _ in 0..3 {
                let left = session_members(pid);
                if left.is_empty() {
                    break;
                }
                for m in left {
                    unsafe { libc::kill(m, libc::SIGKILL) };
                }
            }
        }
        let _ = p.child.kill();
    }
}

/// Process ids in the terminal session led by `sid`.
#[cfg(target_os = "linux")]
fn session_members(sid: i32) -> Vec<i32> {
    let Ok(dir) = std::fs::read_dir("/proc") else { return vec![] };
    dir.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return false };
            stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(3)?.parse::<i32>().ok()) == Some(sid)
        })
        .collect()
}

pub fn pty_kill_all() {
    let all: Vec<u64> = PTYS.lock().unwrap().keys().copied().collect();
    for p in all {
        pty_kill(p);
    }
}
