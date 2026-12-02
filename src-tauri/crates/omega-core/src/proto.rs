//! The protocol between Omega and omega-agent on an SSH server: length-prefixed JSON frames over
//! the stdio of one `ssh` process. Omega sends `Request`s; the agent answers each with a
//! `Message::Reply` carrying the same id, and sends `Message::Changed` for watched folders.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Bumped whenever a message changes incompatibly. Omega refuses an agent that speaks another one.
pub const PROTOCOL: u32 = 2;

/// Written by the agent before its first frame. Anything a login script prints on stdout comes
/// before it and is skipped (or shown as the error if the agent never starts).
pub const MAGIC: &[u8] = b"\0OMEGA-AGENT-READY\0";

/// Largest frame either side accepts: a 64 MiB file as base64 plus headroom.
pub const MAX_FRAME: usize = 96 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub id: u64,
    pub op: Op,
}

/// Paths are the server's own (POSIX "/home/x" or Windows "C:/x"), always with "/" separators.
/// `root` is the project folder open in the window, for the symlink check of new entries.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Op {
    Hello,
    ListDir { path: String },
    ReadFile { path: String },
    ReadHead { path: String },
    ReadLarge { path: String },
    ReadView { path: String },
    ReadRange { path: String, offset: u64, length: u64, size: u64, modified: u64 },
    FileInfo { path: String },
    WriteFile { path: String, data: Bytes },
    CreateFile { root: Option<String>, path: String },
    CreateDir { root: Option<String>, path: String },
    Rename { root: Option<String>, from: String, to: String },
    CopyInto { root: Option<String>, sources: Vec<String>, dir: String },
    CreateFileBytes { root: Option<String>, dir: String, name: String, data: Bytes },
    Delete { path: String },
    Exists { path: String },
    ListFiles { root: String },
    Watch { watch: u64, path: String },
    Unwatch { watch: u64 },
    // ---- Processes (#314). `proc` and `pty` ids are picked by Omega, unique per connection.
    /// The full path of a program on the server's PATH (the login shell's), or null.
    Which { cmd: String },
    /// Reads the login shell's environment again (after installing a tool).
    RefreshEnv,
    /// Runs a program to its end. With `proc` set, `Kill` can stop it early.
    Run { proc: Option<u64>, cmd: String, args: Vec<String>, cwd: Option<String>, env: Vec<(String, String)>, stdin: Option<Bytes>, timeout_ms: Option<u64> },
    /// Starts a program and keeps it running. `framed`: stdout carries `Content-Length` messages
    /// (language servers, debug adapters), sent as `ProcMsg`; otherwise stdout and stderr lines
    /// come as `ProcLine`. `tcp`: `{port}` in `args` becomes a free port, which the reply returns.
    Spawn { proc: u64, cmd: String, args: Vec<String>, cwd: Option<String>, env: Vec<(String, String)>, framed: bool, tcp: bool },
    /// Opens a `Content-Length` framed TCP connection to a port on the server (debug adapters).
    Connect { proc: u64, port: u16 },
    /// Writes one framed message to a `Spawn`ed (framed) program or a `Connect`ion.
    Send { proc: u64, msg: String },
    Kill { proc: u64 },
    /// A terminal: the login shell, or `command` run by it, in `cwd`.
    /// `guest`: a shell granted to a Code Together guest: output is paced and at most 64 KiB of
    /// input may wait (#316).
    PtySpawn { pty: u64, cwd: Option<String>, cols: u16, rows: u16, command: Option<String>, env: Vec<(String, String)>, #[serde(default)] guest: bool },
    /// The arguments of the terminal's foreground process (null if unknown), to tell a shell
    /// waiting for commands from a running program.
    PtyForeground { pty: u64 },
    PtyWrite { pty: u64, data: Bytes },
    PtyResize { pty: u64, cols: u16, rows: u16 },
    PtyKill { pty: u64 },
    // ---- Git and search, run by the agent with the same code as locally.
    Git { root: String, args: Vec<String> },
    GitStatus { root: String },
    GitHeadFile { root: String, path: String },
    GitBlame { root: String, path: String, contents: Option<String>, no_textconv: bool },
    /// Streams `SearchHits`; the reply is the `Summary` (null if cancelled).
    Search { search: u64, root: String, opts: crate::search::SearchOptions },
    SearchCancel { search: u64 },
    SearchFiles { root: String, opts: crate::search::SearchOptions },
    /// Compiles a LaTeX document with the server's Tectonic (`content`: the editor's text of `path`).
    LatexCompile { path: String, content: String },
    // ---- Code Together on a host's project on this server (#316): the host's guest checks, run here.
    GuestPathOk { root: String, path: String },
    GuestReadBounded { root: String, path: String, max: u64 },
    GuestTreeHasGit { path: String },
    GuestHooksCheck { root: String, paths: Vec<String> },
    GuestSearch { token: u64, root: String, query: crate::guest::GuestQuery },
    GuestMatching { token: u64, root: String, query: crate::guest::GuestQuery },
    GuestList { token: u64, root: String },
    GuestCancel { token: u64 },
    GuestReadText { root: String, rel: String },
    GuestWriteCheck { root: String, rel: String },
    GuestWriteText { root: String, rel: String, expected: String, content: String },
    GuestImage { root: String, rel: String },
    GuestLatex { job: String, root: Option<String>, file: Option<String>, content: String, overlays: Vec<crate::guest_latex::Overlay> },
    GuestLatexCancel { job: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Message {
    /// `err` is set on failure (the same `fs:<code>` strings as local file commands), else `ok`.
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        err: Option<String>,
    },
    /// A debounced batch of changes below a watched folder, like the local `fs-changed` event.
    Changed { watch: u64, dirs: Vec<String>, files: Vec<String> },
    ProcMsg { proc: u64, msg: String },
    ProcLine { proc: u64, err: bool, line: String },
    ProcExit { proc: u64, code: Option<i32> },
    PtyData { pty: u64, data: Bytes },
    PtyExit { pty: u64, code: Option<i32> },
    SearchHits { search: u64, hits: Vec<crate::search::Hit> },
}

/// Output of `Op::Run` (and of git commands).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Captured {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Reads one `Content-Length` framed message body (LSP/DAP). `None` at the end of the stream or a
/// read error. Other headers are ignored, blank lines before the header block skipped.
pub fn read_lsp_message<R: io::BufRead>(reader: &mut R) -> Option<Vec<u8>> {
    let mut len = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return None,
            Ok(_) => {}
        }
        let line = line.trim_end();
        if line.is_empty() {
            if len.is_some() {
                break;
            }
            continue;
        }
        if let Some(v) = line.strip_prefix("Content-Length:") {
            len = v.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0u8; len?];
    reader.read_exact(&mut body).ok()?;
    Some(body)
}

/// Writes one `Content-Length` framed message.
pub fn write_lsp_message<W: Write>(w: &mut W, msg: &str) -> io::Result<()> {
    write!(w, "Content-Length: {}\r\n\r\n{}", msg.len(), msg)?;
    w.flush()
}

/// The agent's answer to `Op::Hello`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Hello {
    pub protocol: u32,
    pub version: String,
    /// "linux", "macos", "windows" …
    pub os: String,
    pub arch: String,
    /// Home folder with "/" separators.
    pub home: String,
}

/// Binary data, sent as base64 inside the JSON.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Bytes(pub Vec<u8>);

impl Serialize for Bytes {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use base64::Engine;
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Bytes {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use base64::Engine;
        let s = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD.decode(s).map(Bytes).map_err(serde::de::Error::custom)
    }
}

/// Writes one frame: a 4-byte big-endian length, then the JSON.
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> io::Result<()> {
    let body = serde_json::to_vec(msg).map_err(io::Error::other)?;
    if body.len() > MAX_FRAME {
        return Err(io::Error::other("frame too large"));
    }
    w.write_all(&(body.len() as u32).to_be_bytes())?;
    w.write_all(&body)?;
    w.flush()
}

/// Reads one frame; `None` at a clean end of the stream.
pub fn read_frame<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<Option<T>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::other("frame too large"));
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)?;
    serde_json::from_slice(&body).map(Some).map_err(io::Error::other)
}

/// Reads up to and including `MAGIC`; returns what came before it (login-script output). Gives up
/// after 64 KiB of other output or at the end of the stream, returning the text as the error.
pub fn skip_to_magic<R: Read>(r: &mut R) -> Result<String, String> {
    let mut seen = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match r.read(&mut byte) {
            Ok(0) => return Err(String::from_utf8_lossy(&seen).trim().to_string()),
            Ok(_) => seen.push(byte[0]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        }
        if seen.ends_with(MAGIC) {
            seen.truncate(seen.len() - MAGIC.len());
            return Ok(String::from_utf8_lossy(&seen).to_string());
        }
        if seen.len() > 64 * 1024 {
            return Err(String::from_utf8_lossy(&seen[..4096]).trim().to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_with_binary_data() {
        let req = Request { id: 7, op: Op::WriteFile { path: "/a b/c".into(), data: Bytes(vec![0, 1, 255]) } };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        write_frame(&mut buf, &Message::Changed { watch: 1, dirs: vec!["/x".into()], files: vec![] }).unwrap();
        let mut r = &buf[..];
        let back: Request = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(back.id, 7);
        assert_eq!(back.op, req.op);
        let m: Message = read_frame(&mut r).unwrap().unwrap();
        assert_eq!(m, Message::Changed { watch: 1, dirs: vec!["/x".into()], files: vec![] });
        assert!(read_frame::<_, Message>(&mut r).unwrap().is_none());
    }

    #[test]
    fn login_noise_before_the_magic_is_skipped() {
        let mut data = b"Welcome to box\n".to_vec();
        data.extend_from_slice(MAGIC);
        write_frame(&mut data, &Message::Reply { id: 1, ok: Some(serde_json::json!(true)), err: None }).unwrap();
        let mut r = &data[..];
        assert_eq!(skip_to_magic(&mut r).unwrap(), "Welcome to box\n");
        let m: Message = read_frame(&mut r).unwrap().unwrap();
        assert!(matches!(m, Message::Reply { id: 1, .. }));
    }

    #[test]
    fn a_stream_without_magic_is_the_error_text() {
        let mut r = &b"OMEGA-NEED\n"[..];
        assert_eq!(skip_to_magic(&mut r).unwrap_err(), "OMEGA-NEED");
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut data = ((MAX_FRAME + 1) as u32).to_be_bytes().to_vec();
        data.extend_from_slice(b"{}");
        assert!(read_frame::<_, Message>(&mut &data[..]).is_err());
    }
}
