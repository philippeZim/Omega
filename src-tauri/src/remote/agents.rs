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

fn candidates(app: &AppHandle, triple: &str) -> Vec<PathBuf> {
    let name = bundled_name(triple);
    let mut out = Vec::new();
    if let Some(d) = std::env::var_os("OMEGA_AGENT_DIR") {
        out.push(Path::new(&d).join(&name));
    }
    if let Ok(d) = app.path().resource_dir() {
        out.push(d.join("agents").join(&name));
    }
    if cfg!(debug_assertions) {
        let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
        for profile in ["release", "debug"] {
            out.push(target.join(triple).join(profile).join(exe(triple)));
        }
        if native(triple) {
            for profile in ["debug", "release"] {
                out.push(target.join(profile).join(exe(triple)));
            }
        }
    }
    out
}

/// The agent binary for `triple`, or `ssh:no_agent:<triple>` if this build has none.
pub fn find(app: &AppHandle, triple: &str) -> Result<Vec<u8>, String> {
    for p in candidates(app, triple) {
        let gz = PathBuf::from(format!("{}.gz", p.display()));
        if let Ok(data) = std::fs::read(&gz) {
            use std::io::Read;
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out).map_err(|e| e.to_string())?;
            return Ok(out);
        }
        if let Ok(data) = std::fs::read(&p) {
            return Ok(data);
        }
    }
    Err(format!("ssh:no_agent:{triple}"))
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
