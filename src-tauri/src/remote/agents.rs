//! The omega-agent builds Omega carries for every server OS and CPU. Releases bundle them as
//! resources (`agents/omega-agent-<target>[.exe].gz`); a development build also finds the ones
//! built in its own `target` folder (see `dev/build-agents.sh`).

use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

fn exe(triple: &str) -> &'static str {
    if triple.contains("windows") { "omega-agent.exe" } else { "omega-agent" }
}

fn bundled_name(triple: &str) -> String {
    let ext = if triple.contains("windows") { ".exe" } else { "" };
    format!("omega-agent-{triple}{ext}")
}

/// Whether `triple` runs on this computer's own OS and CPU (a development build can then fall
/// back to its own agent build).
fn native(triple: &str) -> bool {
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "apple-darwin",
        "windows" => "windows",
        _ => return false,
    };
    triple.starts_with(std::env::consts::ARCH) && triple.contains(os)
}

/// Places to look, in groups: the first group with a file wins (env override, bundled resources,
/// builds for exactly this target, then this computer's own build as a development fallback).
fn candidates(app: &AppHandle, triple: &str) -> Vec<Vec<PathBuf>> {
    let name = bundled_name(triple);
    let mut out = Vec::new();
    if let Some(d) = std::env::var_os("OMEGA_AGENT_DIR") {
        out.push(vec![Path::new(&d).join(&name)]);
    }
    if let Ok(d) = app.path().resource_dir() {
        out.push(vec![d.join("agents").join(&name)]);
    }
    if cfg!(debug_assertions) {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        out.push(["release", "debug"].iter().map(|p| target.join(triple).join(p).join(exe(triple))).collect());
        if native(triple) {
            out.push(["debug", "release"].iter().map(|p| target.join(p).join(exe(triple))).collect());
        }
    }
    out
}

/// The agent binary for `triple`, or `ssh:no_agent:<triple>` if this build has none. A development
/// build takes the most recently built of its own agents, so a stale one never sneaks in.
pub fn find(app: &AppHandle, triple: &str) -> Result<Vec<u8>, String> {
    let mut found: Vec<(PathBuf, bool)> = Vec::new();
    for group in candidates(app, triple) {
        for p in group {
            let gz = PathBuf::from(format!("{}.gz", p.display()));
            if gz.is_file() {
                found.push((gz, true));
            } else if p.is_file() {
                found.push((p, false));
            }
        }
        if !found.is_empty() {
            break;
        }
    }
    // Several builds for the same target (release and debug): the newest.
    found.sort_by_key(|(p, _)| std::cmp::Reverse(std::fs::metadata(p).and_then(|m| m.modified()).ok()));
    let (path, gz) = found.into_iter().next().ok_or_else(|| format!("ssh:no_agent:{triple}"))?;
    let data = std::fs::read(&path).map_err(|e| e.to_string())?;
    if !gz {
        return Ok(data);
    }
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_names_per_target() {
        assert_eq!(bundled_name("x86_64-unknown-linux-musl"), "omega-agent-x86_64-unknown-linux-musl");
        assert_eq!(bundled_name("aarch64-pc-windows-msvc"), "omega-agent-aarch64-pc-windows-msvc.exe");
        assert_eq!(exe("x86_64-pc-windows-msvc"), "omega-agent.exe");
    }
}
