//! Starting a connection with the system `ssh`: find out the server's OS and CPU, start the
//! matching omega-agent (uploading it first if this version isn't there yet), shake hands.
//!
//! The system client is used on purpose: it reads `~/.ssh/config`, uses the ssh-agent, keys,
//! ProxyJump and `known_hosts` exactly like a terminal would. Passwords and host-key questions
//! come back to Omega through `SSH_ASKPASS` (see `askpass`).

use super::agents;
use super::askpass::Session;
use super::conn::Conn;
use super::store::SshConn;
use omega_core::proto::{self, Hello, Message, Op, Request};
use std::io::{BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tauri::AppHandle;

/// Where the agent lives on the server, below the home folder.
const AGENT_HOME: &str = ".omega-server";

#[derive(Debug, Clone, PartialEq)]
pub enum Os {
    Posix,
    Windows,
}

/// What the probe found out about the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub os: Os,
    pub triple: &'static str,
}

pub fn connect(app: &AppHandle, owner: &str, c: &SshConn) -> Result<Arc<Conn>, String> {
    let session = Session::new(app.clone(), owner.to_string(), c.label());
    let target = probe(c, &session)?;
    let agent = agents::find(app, target.triple)?;
    let dir = format!("{}-{}", env!("CARGO_PKG_VERSION"), short_hash(&agent));
    match start(c, &session, &target, &dir)? {
        Some(conn) => Ok(conn),
        None => {
            upload(c, &session, &target, &dir, &agent)?;
            start(c, &session, &target, &dir)?.ok_or_else(|| "ssh:agent_failed".to_string())
        }
    }
}

fn short_hash(data: &[u8]) -> String {
    use sha2::Digest;
    let h = sha2::Sha256::digest(data);
    h.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// The system `ssh` client.
pub fn program() -> Result<std::path::PathBuf, String> {
    if let Some(p) = crate::env::which("ssh") {
        return Ok(p);
    }
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let p = std::path::PathBuf::from(root).join("System32").join("OpenSSH").join("ssh.exe");
        if p.is_file() {
            return Ok(p);
        }
    }
    Err("ssh:no_client".into())
}

/// The `ssh` invocation for `c` running `remote_cmd` on the server.
pub fn ssh_args(c: &SshConn, remote_cmd: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-T", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4", "-o", "ConnectTimeout=20"].iter().map(|s| s.to_string()).collect();
    if let Some(p) = c.port {
        a.extend(["-p".into(), p.to_string()]);
    }
    if let Some(u) = c.user.as_deref().filter(|u| !u.is_empty()) {
        a.extend(["-l".into(), u.to_string()]);
    }
    if let Some(i) = c.identity.as_deref().filter(|i| !i.is_empty()) {
        a.extend(["-i".into(), i.to_string()]);
    }
    a.push(c.host.clone());
    a.push(remote_cmd.to_string());
    a
}

fn ssh(c: &SshConn, session: &Session, remote_cmd: &str) -> Result<Command, String> {
    let mut cmd = crate::env::command(program()?);
    cmd.args(ssh_args(c, remote_cmd));
    cmd.envs(session.env());
    Ok(cmd)
}

/// ssh's own errors, without its chatter about adding host keys.
fn ssh_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added")).collect();
    lines.join("\n")
}

// ------------------------------------------------------------------ probe

const PROBE_POSIX: &str = "sh -c 'uname -sm; echo \"$HOME\"'";

const PROBE_WINDOWS: &str = r#"$a = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
[Console]::Out.WriteLine('OMEGA-WINDOWS ' + $a)
[Console]::Out.WriteLine($env:USERPROFILE)"#;

/// A PowerShell script as one command line that cmd.exe and PowerShell (either can be the
/// default shell of Windows' OpenSSH server) pass on unchanged.
fn powershell(script: &str) -> String {
    use base64::Engine;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    format!("powershell -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -EncodedCommand {}", base64::engine::general_purpose::STANDARD.encode(utf16))
}

/// ssh exits with 255 when it couldn't connect (or log in) at all.
const SSH_FAILED: i32 = 255;

fn probe(c: &SshConn, session: &Session) -> Result<Target, String> {
    let out = ssh(c, session, PROBE_POSIX)?.stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.code() == Some(SSH_FAILED) {
        return Err(ssh_error(&out.stderr));
    }
    if out.status.success() {
        if let Some(t) = parse_posix_probe(&String::from_utf8_lossy(&out.stdout))? {
            return Ok(t);
        }
    }
    // No POSIX shell (or Git's sh on Windows): ask PowerShell.
    let out = ssh(c, session, &powershell(PROBE_WINDOWS))?.stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    if out.status.code() == Some(SSH_FAILED) {
        return Err(ssh_error(&out.stderr));
    }
    parse_windows_probe(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| "ssh:unsupported_os".to_string())
}

/// `uname -sm` (then the home folder, unused here). `Ok(None)`: a Windows-like system, ask
/// PowerShell instead; `Err`: a system without an agent build.
pub fn parse_posix_probe(out: &str) -> Result<Option<Target>, String> {
    // Login scripts may print before; uname's line is the second to last.
    let lines: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let Some(uname) = lines.len().checked_sub(2).map(|i| lines[i]) else { return Ok(None) };
    let mut parts = uname.split_whitespace();
    let (Some(sys), Some(arch)) = (parts.next(), parts.next()) else { return Ok(None) };
    let triple = match (sys, arch) {
        ("Linux", "x86_64" | "amd64") => "x86_64-unknown-linux-musl",
        ("Linux", "aarch64" | "arm64") => "aarch64-unknown-linux-musl",
        ("Darwin", "x86_64") => "x86_64-apple-darwin",
        ("Darwin", "arm64" | "aarch64") => "aarch64-apple-darwin",
        (s, _) if ["MINGW", "MSYS", "CYGWIN", "Windows"].iter().any(|w| s.starts_with(w)) => return Ok(None),
        _ => return Err(format!("ssh:unsupported_os:{uname}")),
    };
    Ok(Some(Target { os: Os::Posix, triple }))
}

pub fn parse_windows_probe(out: &str) -> Option<Target> {
    let line = out.lines().map(str::trim).find(|l| l.starts_with("OMEGA-WINDOWS "))?;
    let triple = match line["OMEGA-WINDOWS ".len()..].trim() {
        "AMD64" | "x64" => "x86_64-pc-windows-msvc",
        "ARM64" => "aarch64-pc-windows-msvc",
        _ => return None,
    };
    Some(Target { os: Os::Windows, triple })
}

// ------------------------------------------------------------------ start and upload

fn start_cmd(t: &Target, dir: &str) -> String {
    match t.os {
        Os::Posix => format!("sh -c 'f=\"$HOME/{AGENT_HOME}/{dir}/omega-agent\"; if [ -x \"$f\" ]; then exec \"$f\"; else echo OMEGA-NEED; exit 3; fi'"),
        // A child started without redirection inherits sshd's pipes, so the bytes pass untouched.
        Os::Windows => powershell(&format!(
            r#"$f = Join-Path $env:USERPROFILE '{AGENT_HOME}\{dir}\omega-agent.exe'
if (-not (Test-Path -LiteralPath $f)) {{ [Console]::Out.WriteLine('OMEGA-NEED'); exit 3 }}
$p = New-Object System.Diagnostics.Process
$p.StartInfo.FileName = $f
$p.StartInfo.UseShellExecute = $false
[void]$p.Start()
$p.WaitForExit()
exit $p.ExitCode"#
        )),
    }
}

fn upload_cmd(t: &Target, dir: &str) -> String {
    match t.os {
        Os::Posix => format!(
            "sh -c 'd=\"$HOME/{AGENT_HOME}/{dir}\"; mkdir -p \"$d\" && cat > \"$d/omega-agent.part\" && chmod 700 \"$d/omega-agent.part\" && mv -f \"$d/omega-agent.part\" \"$d/omega-agent\" && echo OMEGA-OK'"
        ),
        Os::Windows => powershell(&format!(
            r#"$d = Join-Path $env:USERPROFILE '{AGENT_HOME}\{dir}'
New-Item -ItemType Directory -Force -Path $d | Out-Null
$t = Join-Path $d 'omega-agent.part'
$in = [Console]::OpenStandardInput()
$o = [IO.File]::Create($t)
$in.CopyTo($o)
$o.Close()
Move-Item -Force -LiteralPath $t -Destination (Join-Path $d 'omega-agent.exe')
[Console]::Out.WriteLine('OMEGA-OK')"#
        )),
    }
}

fn upload(c: &SshConn, session: &Session, t: &Target, dir: &str, agent: &[u8]) -> Result<(), String> {
    let mut child = ssh(c, session, &upload_cmd(t, dir))?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("ssh:agent_failed")?;
    let data = agent.to_vec();
    // Written on its own thread: a full stdout pipe must not block the upload, nor the other way round.
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let written = writer.join().map_err(|_| "ssh:agent_failed".to_string())?;
    if out.status.code() == Some(SSH_FAILED) {
        return Err(ssh_error(&out.stderr));
    }
    if written.is_err() || !String::from_utf8_lossy(&out.stdout).contains("OMEGA-OK") {
        let e = ssh_error(&out.stderr);
        return Err(if e.is_empty() { "ssh:upload_failed".into() } else { e });
    }
    Ok(())
}

/// Starts the agent. `Ok(None)`: this version isn't on the server yet.
fn start(c: &SshConn, session: &Session, t: &Target, dir: &str) -> Result<Option<Arc<Conn>>, String> {
    let mut child = ssh(c, session, &start_cmd(t, dir))?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("ssh:agent_failed")?;
    let stdout = child.stdout.take().ok_or("ssh:agent_failed")?;
    let stderr = child.stderr.take().ok_or("ssh:agent_failed")?;
    let tail = Arc::new(Mutex::new(String::new()));
    let err_reader = {
        let tail = tail.clone();
        std::thread::spawn(move || {
            let mut r = BufReader::new(stderr);
            let mut buf = [0u8; 4096];
            while let Ok(n) = r.read(&mut buf) {
                if n == 0 {
                    break;
                }
                if let Ok(mut t) = tail.lock() {
                    t.push_str(&String::from_utf8_lossy(&buf[..n]));
                    // Only the end matters for an error message.
                    if t.len() > 4096 {
                        let cut = t.len() - 4096;
                        let cut = (cut..t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(t.len());
                        t.drain(..cut);
                    }
                }
            }
        })
    };
    let mut reader = BufReader::new(stdout);
    if let Err(text) = proto::skip_to_magic(&mut reader) {
        let status = child.wait().ok().and_then(|s| s.code());
        let _ = err_reader.join();
        if text.lines().any(|l| l.trim() == "OMEGA-NEED") {
            return Ok(None);
        }
        let e = tail.lock().map(|t| ssh_error(t.as_bytes())).unwrap_or_default();
        return Err(match (status, e.is_empty()) {
            (Some(SSH_FAILED), false) => e,
            (_, false) => format!("ssh:agent_failed:{e}"),
            (_, true) if !text.is_empty() => format!("ssh:agent_failed:{text}"),
            _ => "ssh:agent_failed".into(),
        });
    }
    proto::write_frame(&mut stdin, &Request { id: 0, op: Op::Hello }).map_err(|e| e.to_string())?;
    let hello = match proto::read_frame::<_, Message>(&mut reader) {
        Ok(Some(Message::Reply { id: 0, ok: Some(v), .. })) => serde_json::from_value::<Hello>(v).map_err(|e| e.to_string())?,
        _ => {
            let _ = child.kill();
            return Err("ssh:agent_failed".into());
        }
    };
    if hello.protocol != proto::PROTOCOL {
        let _ = child.kill();
        return Err("ssh:agent_mismatch".into());
    }
    Ok(Some(Conn::new(c.id.clone(), hello, child, stdin, Box::new(reader), tail)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_probe_picks_the_agent_build() {
        let t = |s: &str| parse_posix_probe(s).unwrap().map(|t| t.triple);
        assert_eq!(t("Linux x86_64\n/home/me\n"), Some("x86_64-unknown-linux-musl"));
        assert_eq!(t("Welcome!\n\nLinux aarch64\n/home/me\n"), Some("aarch64-unknown-linux-musl"));
        assert_eq!(t("Darwin arm64\n/Users/me\n"), Some("aarch64-apple-darwin"));
        assert_eq!(t("Darwin x86_64\n/Users/me\n"), Some("x86_64-apple-darwin"));
        // Git's sh on a Windows server: ask PowerShell instead.
        assert_eq!(t("MINGW64_NT-10.0-19045 x86_64\n/c/Users/me\n"), None);
        assert_eq!(t(""), None);
        assert!(parse_posix_probe("FreeBSD amd64\n/home/me\n").unwrap_err().starts_with("ssh:unsupported_os"));
    }

    #[test]
    fn windows_probe_reads_the_architecture() {
        assert_eq!(parse_windows_probe("OMEGA-WINDOWS AMD64\r\nC:\\Users\\me\r\n").map(|t| t.triple), Some("x86_64-pc-windows-msvc"));
        assert_eq!(parse_windows_probe("OMEGA-WINDOWS ARM64\r\n").map(|t| (t.triple, t.os)), Some(("aarch64-pc-windows-msvc", Os::Windows)));
        assert_eq!(parse_windows_probe("'powershell' is not recognized"), None);
    }

    #[test]
    fn ssh_gets_the_saved_settings_and_one_command_string() {
        let c = SshConn { id: "a".into(), name: "Box".into(), host: "box.example".into(), user: Some("me".into()), port: Some(2222), identity: Some("/k/id".into()), folder: None };
        let a = ssh_args(&c, "uname -sm");
        let n = a.len();
        assert_eq!(&a[n - 2..], ["box.example", "uname -sm"]);
        let s = a.join(" ");
        assert!(s.contains("-p 2222") && s.contains("-l me") && s.contains("-i /k/id") && s.starts_with("-T "));
    }

    #[test]
    fn powershell_scripts_survive_any_default_shell() {
        let cmd = powershell("[Console]::Out.WriteLine('x $y \"z\"')");
        let b64 = cmd.rsplit(' ').next().unwrap();
        // Only base64 characters reach the shell.
        assert!(b64.chars().all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)));
    }

    #[test]
    fn posix_scripts_have_no_inner_single_quotes() {
        let t = Target { os: Os::Posix, triple: "x86_64-unknown-linux-musl" };
        for s in [start_cmd(&t, "0.2.2-abcdef"), upload_cmd(&t, "0.2.2-abcdef"), PROBE_POSIX.to_string()] {
            let inner = s.strip_prefix("sh -c '").and_then(|s| s.strip_suffix('\'')).unwrap();
            assert!(!inner.contains('\'') && !inner.contains('\\'), "{s}");
        }
    }
}
