//! SSH remote projects (#312). A remote folder has the path `ssh://<connection-id>/<server path>`
//! (a Windows server: `ssh://<id>/C:/x`). File commands hand such paths to `Remote`, which sends
//! them to the omega-agent running on the server over the connection's `ssh` process.

mod agents;
pub mod askpass;
mod conn;
pub mod procs;
mod ssh;
mod store;

pub use conn::WatchHandle;
use omega_core::proto::Op;
use serde::de::DeserializeOwned;
use serde::Serialize;
use tauri::{AppHandle, Emitter};

pub const SCHEME: &str = "ssh://";

/// A remote path taken apart: the connection and the path on the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Remote {
    pub conn: String,
    pub path: String,
}

/// Splits `ssh://<id>/<rest>` into the connection id and the server path ("/home/x" or "C:/x").
pub fn split(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix(SCHEME)?;
    let (conn, server) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if conn.is_empty() || !conn.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    let b = server.as_bytes();
    // "/C:" or "/C:/…" is a Windows drive.
    let server = if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' && (b.len() == 3 || b[3] == b'/') {
        let d = &server[1..];
        if d.len() == 2 { format!("{d}/") } else { d.to_string() }
    } else {
        server.to_string()
    };
    Some((conn.to_string(), server))
}

/// The path as the frontend knows it, for a server path of connection `conn`.
pub fn local_path(conn: &str, server: &str) -> String {
    if server.starts_with('/') { format!("{SCHEME}{conn}{server}") } else { format!("{SCHEME}{conn}/{server}") }
}

/// A remote path, if `path` is one.
pub fn of(path: &str) -> Option<Remote> {
    split(path).map(|(conn, path)| Remote { conn, path })
}

/// The longest any request may take before the frontend gets `ssh:timeout`.
pub(crate) const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

impl Remote {
    /// Sends `op` to the agent and decodes its answer.
    pub async fn call<T: DeserializeOwned>(&self, op: Op) -> Result<T, String> {
        let v = conn::get(&self.conn)?.request(op, TIMEOUT).await?;
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    /// `call` for an answer that is binary data.
    pub async fn call_bytes(&self, op: Op) -> Result<Vec<u8>, String> {
        let b: omega_core::proto::Bytes = self.call(op).await?;
        Ok(b.0)
    }

    /// A server path of this connection as the frontend knows it.
    pub fn local(&self, server: &str) -> String {
        local_path(&self.conn, server)
    }

    /// Watches this folder on the server; changes arrive as `fs-changed` in window `owner`.
    pub async fn watch(&self, app: AppHandle, owner: String) -> Result<WatchHandle, String> {
        conn::get(&self.conn)?.watch(app, owner, self.path.clone()).await
    }
}

/// What the frontend gets after connecting.
#[derive(Serialize, Clone)]
pub struct RemoteInfo {
    pub id: String,
    /// The home folder as a remote path (`ssh://<id>/home/me`).
    pub home: String,
    pub os: String,
}

#[derive(Serialize, Clone)]
struct StateEvent {
    id: String,
    /// "connecting", "connected" or "disconnected".
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Tells every window how a connection is doing.
fn emit_state(app: &AppHandle, id: &str, state: &'static str, error: Option<String>) {
    let _ = app.emit("ssh-state", StateEvent { id: id.into(), state, error });
}

// ------------------------------------------------------------------ commands

#[tauri::command]
pub fn ssh_connections(app: AppHandle) -> Result<Vec<store::SshConn>, String> {
    store::load(&app)
}

/// Saves a new (empty `id`) or changed connection; returns it with its id.
#[tauri::command]
pub fn ssh_save(app: AppHandle, conn: store::SshConn) -> Result<store::SshConn, String> {
    let saved = store::save(&app, conn)?;
    let _ = app.emit("ssh-connections-changed", ());
    Ok(saved)
}

#[tauri::command]
pub fn ssh_delete(app: AppHandle, id: String) -> Result<(), String> {
    conn::disconnect(&id);
    store::delete(&app, &id)?;
    let _ = app.emit("ssh-connections-changed", ());
    Ok(())
}

/// Hosts from `~/.ssh/config`, to add as connections.
#[tauri::command]
pub fn ssh_config_hosts() -> Vec<store::ConfigHost> {
    store::config_hosts()
}

/// Ids of the connections that are up.
#[tauri::command]
pub fn ssh_connected() -> Vec<String> {
    conn::connected()
}

/// Connects (or returns the existing connection). Prompts for passwords and unknown host keys go
/// to `window` as `ssh-askpass`.
#[tauri::command]
pub async fn ssh_connect(app: AppHandle, window: tauri::WebviewWindow, id: String) -> Result<RemoteInfo, String> {
    if let Ok(c) = conn::get(&id) {
        return Ok(c.info());
    }
    let saved = store::load(&app)?.into_iter().find(|c| c.id == id).ok_or("ssh:unknown")?;
    // One connect at a time per connection: a second window waits and then shares it.
    let lock = conn::connect_lock(&id);
    let _guard = lock.lock().await;
    if let Ok(c) = conn::get(&id) {
        return Ok(c.info());
    }
    emit_state(&app, &id, "connecting", None);
    let owner = window.label().to_string();
    let app2 = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || ssh::connect(&app2, &owner, &saved)).await.map_err(|e| e.to_string())?;
    match res {
        Ok(c) => {
            let info = c.info();
            conn::insert(c, app.clone());
            emit_state(&app, &id, "connected", None);
            Ok(info)
        }
        Err(e) => {
            emit_state(&app, &id, "disconnected", Some(e.clone()));
            Err(e)
        }
    }
}

#[tauri::command]
pub fn ssh_disconnect(id: String) {
    conn::disconnect(&id);
}

/// The answer to an `ssh-askpass` prompt; `None` cancels.
#[tauri::command]
pub fn ssh_askpass_reply(req: u64, answer: Option<String>) {
    askpass::reply(req, answer);
}

/// Closes every connection when Omega quits.
pub fn cleanup() {
    conn::disconnect_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_split_into_connection_and_server_path() {
        assert_eq!(split("ssh://box1/home/me/p"), Some(("box1".into(), "/home/me/p".into())));
        assert_eq!(split("ssh://box1"), Some(("box1".into(), "/".into())));
        assert_eq!(split("ssh://box1/"), Some(("box1".into(), "/".into())));
        assert_eq!(split("ssh://w/C:/Users/me"), Some(("w".into(), "C:/Users/me".into())));
        assert_eq!(split("ssh://w/C:"), Some(("w".into(), "C:/".into())));
        assert_eq!(split("ssh://w/Cx/y"), Some(("w".into(), "/Cx/y".into())));
        assert_eq!(split("/home/me"), None);
        assert_eq!(split("collab:a.txt"), None);
        assert_eq!(split("ssh:///x"), None);
        assert_eq!(split("ssh://a.b/x"), None);
    }

    #[test]
    fn server_paths_map_back_to_remote_paths() {
        assert_eq!(local_path("box1", "/home/me"), "ssh://box1/home/me");
        assert_eq!(local_path("w", "C:/Users"), "ssh://w/C:/Users");
        for p in ["ssh://box1/home/me/p", "ssh://w/C:/Users/me"] {
            let (c, s) = split(p).unwrap();
            assert_eq!(local_path(&c, &s), p);
        }
    }
}
