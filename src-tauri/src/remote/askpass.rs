//! Passwords, passphrases and host-key questions of `ssh`, asked in Omega instead of a terminal.
//!
//! Omega starts `ssh` with `SSH_ASKPASS` pointing at its own executable and `OMEGA_ASKPASS`
//! saying how to reach this process. `ssh` then runs `omega "<prompt>"`; `main` hands that to
//! `client_main`, which sends the prompt over a token-protected localhost socket. The window that
//! connects gets an `ssh-askpass` event and answers with `ssh_askpass_reply`.
//!
//! A connect runs `ssh` up to four times (probe, start, upload, start). A password typed for the
//! first run is reused for the next ones, but never twice in the same run: if `ssh` asks again
//! within one run, the password was wrong and the user is asked.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock, mpsc};
use std::time::Duration;
use tauri::AppHandle;

const ENV: &str = "OMEGA_ASKPASS";
/// How long a prompt waits for the user.
const WAIT: Duration = Duration::from_secs(300);

struct SessionData {
    app: AppHandle,
    owner: String,
    label: String,
    /// Prompt → (answer, run it was last used in).
    cache: HashMap<String, (String, u64)>,
}

static SESSIONS: LazyLock<Mutex<HashMap<u64, SessionData>>> = LazyLock::new(Default::default);
static REPLIES: LazyLock<Mutex<HashMap<u64, mpsc::Sender<Option<String>>>>> = LazyLock::new(Default::default);
static NEXT: AtomicU64 = AtomicU64::new(1);
/// Port and token of the prompt socket, started on first use.
static SERVER: OnceLock<Result<(u16, String), String>> = OnceLock::new();

/// The prompts of one connect attempt. Dropping it forgets the typed passwords.
pub struct Session {
    id: u64,
}

impl Session {
    pub fn new(app: AppHandle, owner: String, label: String) -> Session {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        SESSIONS.lock().unwrap().insert(id, SessionData { app, owner, label, cache: HashMap::new() });
        Session { id }
    }

    /// Environment for one `ssh` run of this session.
    pub fn env(&self) -> Vec<(String, String)> {
        let run = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut env = Vec::new();
        let (Ok((port, token)), Ok(exe)) = (server(), std::env::current_exe()) else { return env };
        env.push((ENV.into(), format!("{port}:{token}:{}:{run}", self.id)));
        env.push(("SSH_ASKPASS".into(), exe.to_string_lossy().to_string()));
        // Use the askpass even when Omega was started from a terminal.
        env.push(("SSH_ASKPASS_REQUIRE".into(), "force".into()));
        // ssh before 8.4 only uses SSH_ASKPASS with a DISPLAY set.
        if std::env::var_os("DISPLAY").is_none() {
            env.push(("DISPLAY".into(), ":0".into()));
        }
        env
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut s) = SESSIONS.lock() {
            s.remove(&self.id);
        }
    }
}

fn server() -> Result<(u16, String), String> {
    SERVER
        .get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            let mut raw = [0u8; 16];
            getrandom::fill(&mut raw).map_err(|e| e.to_string())?;
            let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            let expected = token.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let expected = expected.clone();
                    std::thread::spawn(move || {
                        let _ = handle(stream, &expected);
                    });
                }
            });
            Ok((port, token))
        })
        .clone()
}

#[derive(Serialize, Deserialize)]
struct Ask {
    token: String,
    session: u64,
    run: u64,
    prompt: String,
    /// `SSH_ASKPASS_PROMPT`: "confirm" (yes/no), "none" (just a notice) or empty (a secret).
    #[serde(default)]
    kind: String,
}

#[derive(Serialize, Deserialize)]
struct Answer {
    answer: Option<String>,
}

#[derive(Serialize, Clone)]
struct PromptEvent {
    req: u64,
    /// The connection's name.
    conn: String,
    prompt: String,
    /// A yes/no question (unknown host key) rather than a secret.
    confirm: bool,
    /// ssh asks again in the same run: the last answer was wrong.
    retry: bool,
}

/// Whether ssh asks a yes/no question rather than for a secret.
pub fn is_confirm(prompt: &str, kind: &str) -> bool {
    kind == "confirm" || prompt.contains("(yes/no")
}

fn handle(stream: TcpStream, token: &str) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line)?;
    let ask: Ask = serde_json::from_str(&line).map_err(std::io::Error::other)?;
    let answer = if ask.token.len() == token.len() && ask.token.bytes().zip(token.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0 {
        answer(&ask)
    } else {
        None
    };
    let mut w = &stream;
    w.write_all(serde_json::to_string(&Answer { answer })?.as_bytes())?;
    w.write_all(b"\n")
}

fn answer(ask: &Ask) -> Option<String> {
    if ask.kind == "none" {
        return Some(String::new());
    }
    let confirm = is_confirm(&ask.prompt, &ask.kind);
    let (app, owner, label, retry) = {
        let mut sessions = SESSIONS.lock().ok()?;
        let s = sessions.get_mut(&ask.session)?;
        let mut retry = false;
        if !confirm {
            if let Some((a, used)) = s.cache.get_mut(&ask.prompt) {
                if *used != ask.run {
                    *used = ask.run;
                    return Some(a.clone());
                }
                retry = true;
            }
        }
        (s.app.clone(), s.owner.clone(), s.label.clone(), retry)
    };
    let req = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    REPLIES.lock().ok()?.insert(req, tx);
    crate::windows::emit(&app, &owner, "ssh-askpass", PromptEvent { req, conn: label, prompt: ask.prompt.clone(), confirm, retry });
    let reply = rx.recv_timeout(WAIT).ok().flatten();
    REPLIES.lock().ok()?.remove(&req);
    let reply = reply?;
    if confirm {
        return Some("yes".into());
    }
    if let Some(s) = SESSIONS.lock().ok()?.get_mut(&ask.session) {
        s.cache.insert(ask.prompt.clone(), (reply.clone(), ask.run));
    }
    Some(reply)
}

pub fn reply(req: u64, answer: Option<String>) {
    let tx = REPLIES.lock().ok().and_then(|mut r| r.remove(&req));
    if let Some(tx) = tx {
        let _ = tx.send(answer);
    }
}

/// Runs as `ssh`'s askpass when `OMEGA_ASKPASS` is set: prints the answer, or exits with 1 to
/// cancel. Returns `None` in a normal start.
pub fn client_main() -> Option<i32> {
    let spec = std::env::var(ENV).ok()?;
    Some(client(&spec).unwrap_or(1))
}

fn client(spec: &str) -> Option<i32> {
    let mut parts = spec.split(':');
    let port: u16 = parts.next()?.parse().ok()?;
    let token = parts.next()?.to_string();
    let session: u64 = parts.next()?.parse().ok()?;
    let run: u64 = parts.next()?.parse().ok()?;
    let prompt = std::env::args().nth(1).unwrap_or_default();
    let kind = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let ask = Ask { token, session, run, prompt, kind };
    stream.write_all(serde_json::to_string(&ask).ok()?.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).ok()?;
    let a: Answer = serde_json::from_str(&line).ok()?;
    let answer = a.answer?;
    let mut out = std::io::stdout();
    out.write_all(answer.as_bytes()).ok()?;
    out.write_all(b"\n").ok()?;
    out.flush().ok()?;
    Some(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_key_questions_are_confirmations() {
        assert!(is_confirm("The authenticity of host 'x' can't be established.\nAre you sure you want to continue connecting (yes/no/[fingerprint])? ", ""));
        assert!(is_confirm("Allow use of key?", "confirm"));
        assert!(!is_confirm("me@box's password: ", ""));
        assert!(!is_confirm("Enter passphrase for key '/home/me/.ssh/id_ed25519': ", ""));
    }
}
