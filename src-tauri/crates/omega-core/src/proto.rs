//! The protocol between Omega and omega-agent on an SSH server: length-prefixed JSON frames over
//! the stdio of one `ssh` process. Omega sends `Request`s; the agent answers each with a
//! `Message::Reply` carrying the same id, and sends `Message::Changed` for watched folders.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// Bumped whenever a message changes incompatibly. Omega refuses an agent that speaks another one.
pub const PROTOCOL: u32 = 1;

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
