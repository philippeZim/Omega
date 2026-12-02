//! Saved SSH connections (no secrets: passwords are asked when connecting) and the hosts of
//! `~/.ssh/config` to pick from.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshConn {
    /// Empty for a new connection; `save` gives it one.
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// A host name, an address, or a `Host` alias of `~/.ssh/config`.
    pub host: String,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// A private key file; otherwise ssh's defaults and the ssh-agent.
    #[serde(default)]
    pub identity: Option<String>,
    /// The folder opened last on this server (server path).
    #[serde(default)]
    pub folder: Option<String>,
}

impl SshConn {
    /// How the connection is called in prompts.
    pub fn label(&self) -> String {
        if self.name.trim().is_empty() { self.host.clone() } else { self.name.clone() }
    }
}

/// One `Host` entry of `~/.ssh/config`.
#[derive(Serialize, Clone, Debug, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConfigHost {
    pub alias: String,
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
}

static LOCK: Mutex<()> = Mutex::new(());

fn file(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(match crate::instance::name() {
        Some(n) => dir.join("instances").join(n).join("ssh-connections.json"),
        None => dir.join("ssh-connections.json"),
    })
}

pub fn load(app: &AppHandle) -> Result<Vec<SshConn>, String> {
    let _g = LOCK.lock().map_err(|e| e.to_string())?;
    read(&file(app)?)
}

fn read(path: &PathBuf) -> Result<Vec<SshConn>, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn write(path: &PathBuf, all: &[SshConn]) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, serde_json::to_vec_pretty(all).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

/// Refuses values ssh would read as options or that can't be a host or user.
pub fn validate(c: &SshConn) -> Result<(), String> {
    let bad = |s: &str| s.starts_with('-') || s.chars().any(|ch| ch.is_whitespace() || ch.is_control());
    if c.host.trim().is_empty() || bad(&c.host) {
        return Err("ssh:bad_host".into());
    }
    if c.user.as_deref().is_some_and(|u| !u.is_empty() && (bad(u) || u.contains('@'))) {
        return Err("ssh:bad_user".into());
    }
    if c.identity.as_deref().is_some_and(|i| i.starts_with('-') || i.chars().any(char::is_control)) {
        return Err("ssh:bad_identity".into());
    }
    if c.port == Some(0) {
        return Err("ssh:bad_port".into());
    }
    Ok(())
}

fn new_id() -> Result<String, String> {
    const ABC: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| e.to_string())?;
    Ok(raw.iter().map(|b| ABC[*b as usize % ABC.len()] as char).collect())
}

pub fn save(app: &AppHandle, mut c: SshConn) -> Result<SshConn, String> {
    c.host = c.host.trim().to_string();
    c.name = c.name.trim().to_string();
    c.user = c.user.map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    c.identity = c.identity.map(|i| i.trim().to_string()).filter(|i| !i.is_empty());
    validate(&c)?;
    let _g = LOCK.lock().map_err(|e| e.to_string())?;
    let path = file(app)?;
    let mut all = read(&path)?;
    if c.id.is_empty() {
        c.id = new_id()?;
        all.push(c.clone());
    } else if let Some(x) = all.iter_mut().find(|x| x.id == c.id) {
        *x = c.clone();
    } else {
        all.push(c.clone());
    }
    write(&path, &all)?;
    Ok(c)
}

pub fn delete(app: &AppHandle, id: &str) -> Result<(), String> {
    let _g = LOCK.lock().map_err(|e| e.to_string())?;
    let path = file(app)?;
    let mut all = read(&path)?;
    all.retain(|c| c.id != id);
    write(&path, &all)
}

pub fn config_hosts() -> Vec<ConfigHost> {
    let path = crate::env::home().join(".ssh").join("config");
    std::fs::read_to_string(path).map(|s| parse_config(&s)).unwrap_or_default()
}

/// The concrete `Host` aliases (no patterns) with their HostName, User and Port.
pub fn parse_config(text: &str) -> Vec<ConfigHost> {
    let mut out: Vec<ConfigHost> = Vec::new();
    // Indices in `out` the current block applies to; empty inside `Match` or pattern-only blocks.
    let mut current: Vec<usize> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = match line.split_once(|c: char| c.is_whitespace() || c == '=') {
            Some((k, v)) => (k.to_ascii_lowercase(), v.trim_start_matches(|c: char| c.is_whitespace() || c == '=').trim().trim_matches('"')),
            None => continue,
        };
        match key.as_str() {
            "host" => {
                current.clear();
                for alias in value.split_whitespace() {
                    if alias.contains(['*', '?', '!']) || out.iter().any(|h| h.alias == alias) {
                        continue;
                    }
                    out.push(ConfigHost { alias: alias.to_string(), ..Default::default() });
                    current.push(out.len() - 1);
                }
            }
            "match" => current.clear(),
            "hostname" => current.iter().for_each(|&i| out[i].host_name = out[i].host_name.clone().or(Some(value.to_string()))),
            "user" => current.iter().for_each(|&i| out[i].user = out[i].user.clone().or(Some(value.to_string()))),
            "port" => current.iter().for_each(|&i| out[i].port = out[i].port.or(value.parse().ok())),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(host: &str) -> SshConn {
        SshConn { id: String::new(), name: String::new(), host: host.into(), user: None, port: None, identity: None, folder: None }
    }

    #[test]
    fn hosts_and_users_that_look_like_options_are_refused() {
        assert!(validate(&conn("box.example")).is_ok());
        assert!(validate(&conn("-oProxyCommand=x")).is_err());
        assert!(validate(&conn("a b")).is_err());
        assert!(validate(&conn("")).is_err());
        let mut c = conn("box");
        c.user = Some("-l".into());
        assert!(validate(&c).is_err());
        c.user = Some("me".into());
        c.port = Some(0);
        assert!(validate(&c).is_err());
    }

    #[test]
    fn ssh_config_hosts_without_patterns() {
        let cfg = "# comment\nHost *\n  User everyone\nHost work work2\n  HostName 10.0.0.5\n  User=me\n  Port 2222\n\nHost pi\n  Hostname pi.local\nMatch host x\n  User nobody\nHost *.corp\n  User c\n";
        let h = parse_config(cfg);
        assert_eq!(h.iter().map(|h| h.alias.as_str()).collect::<Vec<_>>(), ["work", "work2", "pi"]);
        assert_eq!(h[0], ConfigHost { alias: "work".into(), host_name: Some("10.0.0.5".into()), user: Some("me".into()), port: Some(2222) });
        assert_eq!(h[2].host_name.as_deref(), Some("pi.local"));
        assert_eq!(h[2].user, None);
    }
}
