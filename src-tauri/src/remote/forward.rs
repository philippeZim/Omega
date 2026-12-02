//! Port forwarding (#316): a port on the server (a dev server, Jupyter …) reachable on this
//! computer's localhost, through `ssh -N -L` with the connection's own settings and sign-in.

use super::askpass::Session;
use super::store::SshConn;
use serde::Serialize;
use std::collections::HashMap;
use std::process::{Child, Stdio};
use std::sync::{LazyLock, Mutex};
use tauri::AppHandle;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Forward {
    pub remote: u16,
    pub local: u16,
}

/// (connection, server port) → (local port, the `ssh -N` process).
static FORWARDS: LazyLock<Mutex<HashMap<(String, u16), (u16, Child)>>> = LazyLock::new(Default::default);

fn free_local(preferred: u16) -> Result<u16, String> {
    if preferred >= 1024 && std::net::TcpListener::bind(("127.0.0.1", preferred)).is_ok() {
        return Ok(preferred);
    }
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| e.to_string())
}

/// The `ssh` arguments forwarding `local` to the server's `remote` (only on 127.0.0.1 here).
pub fn forward_args(c: &SshConn, local: u16, remote: u16) -> Vec<String> {
    let mut a = super::ssh::ssh_args(c, "");
    a.pop(); // no remote command
    let host = a.pop().unwrap_or_default();
    a.extend(["-N".into(), "-o".into(), "ExitOnForwardFailure=yes".into(), "-L".into(), format!("127.0.0.1:{local}:127.0.0.1:{remote}"), host]);
    a
}

/// Forwards the server's `remote` port; returns the local port (the same if it's free).
pub fn start(app: &AppHandle, owner: &str, c: &SshConn, remote: u16) -> Result<Forward, String> {
    if let Some((local, child)) = FORWARDS.lock().unwrap().get_mut(&(c.id.clone(), remote)) {
        if matches!(child.try_wait(), Ok(None)) {
            return Ok(Forward { remote, local: *local });
        }
    }
    let local = free_local(remote)?;
    let session = Session::new(app.clone(), owner.to_string(), c.label());
    let mut cmd = crate::env::command(super::ssh::program()?);
    cmd.args(forward_args(c, local, remote)).envs(session.env()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    // ssh's messages, read as they come: also those about single connections later on.
    let log = std::sync::Arc::new(Mutex::new(String::new()));
    if let Some(mut e) = child.stderr.take() {
        let log = log.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = [0u8; 2048];
            while let Ok(n) = e.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Ok(mut l) = log.lock() {
                    if l.len() < 16 * 1024 {
                        l.push_str(&String::from_utf8_lossy(&buf[..n]));
                    }
                }
            }
        });
    }
    let messages = || {
        let text = log.lock().map(|l| l.clone()).unwrap_or_default();
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added")).collect::<Vec<_>>().join("\n")
    };
    // Ready once the local port answers; an ssh that ends first says why on stderr.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        if let Ok(Some(_)) = child.try_wait() {
            std::thread::sleep(std::time::Duration::from_millis(100));
            let err = messages();
            return Err(if err.is_empty() { "ssh:forward_failed".into() } else { err });
        }
        if std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], local).into(), std::time::Duration::from_millis(200)).is_ok() {
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ssh:forward_failed".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    drop(session);
    // A server can refuse forwarding (`AllowTcpForwarding no`) only when a connection comes: try one.
    if let Ok(probe) = std::net::TcpStream::connect(("127.0.0.1", local)) {
        std::thread::sleep(std::time::Duration::from_millis(800));
        drop(probe);
    }
    if refused(&messages()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err("ssh:forward_refused".into());
    }
    FORWARDS.lock().unwrap().insert((c.id.clone(), remote), (local, child));
    Ok(Forward { remote, local })
}

/// ssh's message when the server doesn't allow forwarding.
fn refused(log: &str) -> bool {
    log.contains("administratively prohibited")
}

pub fn list(conn: &str) -> Vec<Forward> {
    let mut f = FORWARDS.lock().unwrap();
    // Forwards whose ssh ended (the network went away) are gone.
    f.retain(|_, (_, child)| matches!(child.try_wait(), Ok(None)));
    let mut out: Vec<Forward> = f.iter().filter(|((c, _), _)| c == conn).map(|((_, remote), (local, _))| Forward { remote: *remote, local: *local }).collect();
    out.sort_by_key(|x| x.remote);
    out
}

pub fn stop(conn: &str, remote: u16) {
    let f = FORWARDS.lock().unwrap().remove(&(conn.to_string(), remote));
    if let Some((_, mut child)) = f {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Ends the forwards of one connection, or of all (`None`).
pub fn stop_all(conn: Option<&str>) {
    let ended: Vec<Child> = {
        let mut f = FORWARDS.lock().unwrap();
        let keys: Vec<(String, u16)> = f.keys().filter(|(c, _)| conn.is_none_or(|x| x == c)).cloned().collect();
        keys.into_iter().filter_map(|k| f.remove(&k).map(|(_, child)| child)).collect()
    };
    for mut child in ended {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_that_forbids_forwarding_is_recognised() {
        assert!(refused("channel 2: open failed: administratively prohibited: open failed"));
        // Nothing listening on the server port yet is fine: the dev server may start later.
        assert!(!refused("channel 2: open failed: connect failed: Connection refused"));
    }

    #[test]
    fn forwards_only_listen_on_localhost() {
        let c = SshConn { id: "a".into(), name: String::new(), host: "box".into(), user: Some("me".into()), port: Some(2222), identity: None, folder: None };
        let a = forward_args(&c, 8080, 3000);
        let s = a.join(" ");
        assert!(s.contains("-L 127.0.0.1:8080:127.0.0.1:3000"), "{s}");
        assert!(s.contains("-N") && s.contains("ExitOnForwardFailure=yes") && s.contains("-p 2222") && s.contains("-l me"));
        assert_eq!(a.last().unwrap(), "box");
    }
}
