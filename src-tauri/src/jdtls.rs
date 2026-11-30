//! The Java language server: a pinned jdtls release and the Java it runs on.
//!
//! jdtls snapshots raise their required Java without notice, so Omega installs one known-good
//! milestone, verified by its published checksum.

use std::path::{Path, PathBuf};
use tauri::AppHandle;

pub const VERSION: &str = "1.63.0";
const BUILD: &str = "202610191322";
const SHA256: &str = "b1f2abe0b3cccb462cf64fb4a5587c7d09df60cf8be7748b152cbd89d018bdc4";
/// The Java debug plugin loaded into this jdtls. Maven Central has only SHA-1 and MD5 for it, so
/// Omega pins the version with its SHA-256 (checked against Maven's SHA-1 when it was pinned).
pub const JAVA_DEBUG_VERSION: &str = "0.53.1";
const JAVA_DEBUG_SHA256: &str = "4f4778d452a6a0665536f43ce4e32403a24be6593336b80dc85a322912859e24";

pub fn java_debug_source() -> crate::tools::Source {
    let v = JAVA_DEBUG_VERSION;
    crate::tools::Source::pinned(format!("https://repo1.maven.org/maven2/com/microsoft/java/com.microsoft.java.debug.plugin/{v}/com.microsoft.java.debug.plugin-{v}.jar"), JAVA_DEBUG_SHA256)
}

/// The Java this jdtls needs (`osgi.ee` of its JDT bundles), and the JDK Omega installs.
pub const MIN_JAVA: u32 = 25;

fn url() -> String {
    format!("https://download.eclipse.org/jdtls/milestones/{VERSION}/jdt-language-server-{VERSION}-{BUILD}.tar.gz")
}

/// Feature version from `java -version` output ("27", "25.0.5.1", legacy "1.8.0_402" → 8).
/// Only the quoted version counts: JAVA_TOOL_OPTIONS is echoed first and may contain digits.
fn java_major(text: &str) -> Option<u32> {
    let caps = regex::Regex::new(r#"version "(\d+)(?:\.(\d+))?"#).unwrap().captures(text)?;
    let first: u32 = caps[1].parse().ok()?;
    if first == 1 { caps.get(2)?.as_str().parse().ok() } else { Some(first) }
}

fn java_version(exe: &Path) -> Option<u32> {
    let out = crate::env::command(exe).arg("-version").stdin(std::process::Stdio::null()).output().ok()?;
    java_major(&format!("{}\n{}", String::from_utf8_lossy(&out.stderr), String::from_utf8_lossy(&out.stdout)))
}

/// The first Java new enough for jdtls, and the newest version seen (for the "too old" message).
fn choose(candidates: impl IntoIterator<Item = (PathBuf, Option<u32>)>) -> (Option<PathBuf>, Option<u32>) {
    let mut newest = None;
    for (exe, version) in candidates {
        if version.is_some_and(|v| v >= MIN_JAVA) {
            return (Some(exe), version);
        }
        newest = newest.max(version);
    }
    (None, newest)
}

/// The `java` on PATH if it is new enough, otherwise Omega's own JDK.
fn find_java() -> (Option<PathBuf>, Option<u32>) {
    let managed = crate::tools::manifest().get("jdk").and_then(|bin| crate::env::which(&crate::env::norm(Path::new(bin).join("java"))));
    let mut seen: Vec<PathBuf> = Vec::new();
    for exe in crate::env::which("java").into_iter().chain(managed) {
        if !seen.contains(&exe) {
            seen.push(exe);
        }
    }
    choose(seen.into_iter().map(|exe| {
        let v = java_version(&exe);
        (exe, v)
    }))
}

/// The `config_*` folder jdtls starts from on this platform (the frontend picks the same one).
fn config_name(os: &str, arm: bool) -> String {
    let base = match os { "windows" => "win", "macos" => "mac", _ => "linux" };
    format!("config_{base}{}", if arm && os != "windows" { "_arm" } else { "" })
}

/// Whether the parts needed to start are there: an interrupted unpack can leave only some jars.
fn complete(target: &Path) -> bool {
    let launcher = std::fs::read_dir(target.join("plugins")).is_ok_and(|names| {
        names.flatten().any(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("org.eclipse.equinox.launcher_") && name.ends_with(".jar")
        })
    });
    launcher && target.join(config_name(std::env::consts::OS, cfg!(target_arch = "aarch64"))).is_dir()
}

fn installed(target: &Path) -> Option<String> {
    if !complete(target) {
        return None;
    }
    let names = std::fs::read_dir(target.join("plugins")).ok()?;
    names.flatten().find_map(|e| e.file_name().to_string_lossy().strip_prefix("org.eclipse.jdt.ls.core_").and_then(crate::installs::extract_version))
}

#[derive(serde::Serialize)]
pub struct Runtime {
    /// The Java to start jdtls with; none is new enough if absent.
    java: Option<String>,
    /// Newest Java found.
    found: Option<u32>,
    required: u32,
    /// Omega's jdtls is the pinned release.
    current: bool,
}

#[tauri::command]
pub async fn jdtls_runtime() -> Result<Runtime, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (java, found) = find_java();
        Runtime { java: java.map(crate::env::norm), found, required: MIN_JAVA, current: installed(&crate::env::tools_dir().join("jdtls")).as_deref() == Some(VERSION) }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Installs the pinned jdtls, and Omega's JDK if no Java here can run it.
pub fn install(app: &AppHandle, dir: &Path) -> Result<String, String> {
    if find_java().0.is_none() {
        crate::tools::tool_install_blocking(app, "jdk")?;
    }
    let target = dir.join("jdtls");
    if installed(&target).as_deref() == Some(VERSION) {
        return Ok(crate::env::norm(target));
    }
    let replacing = target.exists();
    let archive = dir.join(".jdtls.tar.gz");
    let r = crate::tools::download(app, "jdtls", &crate::tools::Source::pinned(url(), SHA256), &archive).and_then(|_| {
        crate::tools::unpack_and_swap(&archive, "jdtls.tar.gz", &target, "", |fresh| {
            if complete(fresh) { Ok(()) } else { Err("tools:unpack_failed:jdtls is incomplete".to_string()) }
        })
    });
    let _ = std::fs::remove_file(&archive);
    r?;
    // Eclipse doesn't support opening its metadata with another version; both are rebuilt.
    if replacing {
        let _ = std::fs::remove_dir_all(dir.join("jdtls-config"));
        let _ = std::fs::remove_dir_all(dir.join("jdtls-workspace"));
    }
    Ok(crate::env::norm(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_quoted_java_version_only() {
        assert_eq!(java_major("Picked up JAVA_TOOL_OPTIONS: -Duser.home=/tmp/9.9\nopenjdk version \"27\" 2026-09-15"), Some(27));
        assert_eq!(java_major("openjdk version \"25.0.5.1\" 2026-11-17 LTS"), Some(25));
        assert_eq!(java_major("java version \"1.8.0_402\""), Some(8));
        assert_eq!(java_major("no java here 25"), None);
    }

    #[test]
    fn path_java_is_used_only_when_new_enough() {
        let (path, managed) = (PathBuf::from("/usr/bin/java"), PathBuf::from("/tools/jdk/bin/java"));
        assert_eq!(choose([(path.clone(), Some(27)), (managed.clone(), Some(25))]).0, Some(path.clone()));
        assert_eq!(choose([(path.clone(), Some(21)), (managed.clone(), Some(25))]).0, Some(managed.clone()));
        assert_eq!(choose([(path, Some(17)), (managed, Some(21))]), (None, Some(21)));
    }

    #[test]
    fn a_half_unpacked_install_does_not_count() {
        let t = tempfile::tempdir().unwrap();
        let plugins = t.path().join("plugins");
        std::fs::create_dir_all(&plugins).unwrap();
        std::fs::write(plugins.join(format!("org.eclipse.jdt.ls.core_{VERSION}.{BUILD}.jar")), "").unwrap();
        assert_eq!(installed(t.path()), None);
        std::fs::write(plugins.join("org.eclipse.equinox.launcher_1.8.0.jar"), "").unwrap();
        assert_eq!(installed(t.path()), None, "the platform's config folder is missing");
        std::fs::create_dir_all(t.path().join(config_name(std::env::consts::OS, cfg!(target_arch = "aarch64")))).unwrap();
        assert_eq!(installed(t.path()).as_deref(), Some(VERSION));
    }

    #[test]
    fn config_folder_per_platform() {
        assert_eq!(config_name("linux", false), "config_linux");
        assert_eq!(config_name("linux", true), "config_linux_arm");
        assert_eq!(config_name("macos", true), "config_mac_arm");
        assert_eq!(config_name("windows", true), "config_win");
    }

    #[test]
    fn the_pin_is_a_fixed_release() {
        assert!(url().contains("/milestones/1.63.0/") && !url().contains("latest"));
        assert_eq!(SHA256.len(), 64);
    }
}
