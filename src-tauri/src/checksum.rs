//! Checksums of downloaded tools (#175). Every file Omega downloads and runs is checked against a
//! SHA-256 that its publisher states for exactly that version, before it is unpacked or started.
//! There is no way to download without one: `tools::download` takes a [`Source`].
//!
//! Where the hash comes from, per publisher:
//! - GitHub releases: the `digest` GitHub records for each release asset (API), else a `<asset>.sha256` next to it.
//! - Node.js: `SHASUMS256.txt` of the release. Adoptium (JDK), Go: the checksum in their release API.
//! - Gradle: the `checksum` of `versions/current`. rustup: `rustup-init.sha256` of the pinned rustup version.
//! - Pinned in Omega (no SHA-256 published, or a known-good version): pixi, jdtls, the Java debug plugin.
//!
//! What these tools fetch themselves (rustup toolchains, conda/pixi, opam, npm, uv/pip, `go install`,
//! Coursier) goes through their own package managers and their checks.
use serde_json::Value;
use sha2::{Digest, Sha256 as Hasher};

/// A SHA-256 as lowercase hex.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sha256(String);

impl Sha256 {
    /// Accepts "abc…", "ABC…" and GitHub's "sha256:abc…".
    pub fn parse(text: &str) -> Option<Self> {
        let t = text.trim();
        let t = t.strip_prefix("sha256:").unwrap_or(t);
        (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Self(t.to_ascii_lowercase()))
    }

    pub fn hex(&self) -> &str {
        &self.0
    }
}

/// A file to download and the hash it must have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub sha256: Sha256,
}

impl Source {
    pub fn new(url: impl Into<String>, sha256: Sha256) -> Self {
        Self { url: url.into(), sha256 }
    }

    /// A pinned download: the hash is part of Omega's source.
    pub fn pinned(url: impl Into<String>, sha256: &str) -> Self {
        Self::new(url, Sha256::parse(sha256).expect("pinned SHA-256 is 64 hex digits"))
    }

    /// File name at the end of the URL (for messages).
    pub fn file_name(&self) -> &str {
        let path = self.url.split(['?', '#']).next().unwrap_or(&self.url);
        path.rsplit('/').next().unwrap_or(path)
    }
}

/// The hash for `file` in a checksum list ("<hash>  <name>", "<hash> *<name>", "<hash> *./<name>"),
/// or the hash of a file that holds a single one.
pub fn from_list(text: &str, file: &str) -> Option<Sha256> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    let all: Vec<&str> = lines.by_ref().collect();
    for line in &all {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else { continue };
        let name = name.trim_start_matches('*').trim_start_matches("./");
        if name == file {
            return Sha256::parse(hash);
        }
    }
    // A `.sha256` file for one download: just the hash, maybe followed by any name.
    match all.as_slice() {
        [one] => Sha256::parse(one.split_whitespace().next()?),
        _ => None,
    }
}

/// What a GitHub release asset says about its hash: the recorded digest, or the URL of a
/// `<name>.sha256` asset in the same release.
pub enum GhSum {
    Digest(Sha256),
    File(String),
}

/// The hash source of `asset` in `release` (both GitHub API objects), if there is one.
pub fn gh_sum(release: &Value, asset: &Value) -> Option<GhSum> {
    if let Some(d) = asset["digest"].as_str().and_then(Sha256::parse) {
        return Some(GhSum::Digest(d));
    }
    let name = asset["name"].as_str()?;
    release["assets"].as_array()?.iter().find_map(|a| {
        let n = a["name"].as_str()?;
        [".sha256", ".sha256sum", ".sha256.txt"].iter().any(|ext| n == format!("{name}{ext}")).then(|| a["browser_download_url"].as_str().map(|u| GhSum::File(u.to_string())))?
    })
}

/// Hashes data as it streams by.
#[derive(Default)]
pub struct Running(Hasher);

impl Running {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }
    pub fn finish(self) -> Sha256 {
        Sha256(self.0.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

/// The error for a file that isn't what its publisher released.
pub fn mismatch(source: &Source, got: &Sha256) -> String {
    format!("tools:checksum_mismatch:{} (expected {}, got {})", source.file_name(), source.sha256.hex(), got.hex())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const A: &str = "6d2a576bde0a7b26533a068fec0aea6e4ee21c36668efc1dc73fce90110906ae";
    const B: &str = "0957b6352d077bb3ffcce913f90b1e6cfbc6b98888a45d59ee2910e8c4811110";

    #[test]
    fn parses_plain_upper_and_github_hashes_only() {
        assert_eq!(Sha256::parse(A).unwrap().hex(), A);
        assert_eq!(Sha256::parse(&A.to_uppercase()).unwrap().hex(), A);
        assert_eq!(Sha256::parse(&format!("sha256:{A}\n")).unwrap().hex(), A);
        for bad in ["", "abc", &A[1..], &format!("{A}0"), &A.replace('6', "g"), &format!("sha512:{A}")] {
            assert!(Sha256::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn finds_a_file_in_a_checksum_list() {
        let list = format!("{B}  node-v26.1.0-linux-arm64.tar.gz\n{A}  node-v26.1.0-linux-x64.tar.gz\n{B} *./other.zip\n");
        assert_eq!(from_list(&list, "node-v26.1.0-linux-x64.tar.gz").unwrap().hex(), A);
        assert_eq!(from_list(&list, "other.zip").unwrap().hex(), B);
        assert!(from_list(&list, "node-v26.1.0-linux-x64.tar").is_none());
        // rustup-init.sha256 and plain .sha256 files.
        assert_eq!(from_list(&format!("{A} *./rustup-init\n"), "rustup-init").unwrap().hex(), A);
        assert_eq!(from_list(&format!("{A}\n"), "anything").unwrap().hex(), A);
        assert!(from_list("", "x").is_none());
        assert!(from_list("not a hash\n", "x").is_none());
    }

    #[test]
    fn a_github_asset_has_its_digest_or_a_sibling_checksum() {
        let release = json!({ "assets": [
            { "name": "tool.tar.gz", "digest": format!("sha256:{A}"), "browser_download_url": "https://x/tool.tar.gz" },
            { "name": "old.zip", "digest": null, "browser_download_url": "https://x/old.zip" },
            { "name": "old.zip.sha256", "browser_download_url": "https://x/old.zip.sha256" },
            { "name": "bare.zip", "browser_download_url": "https://x/bare.zip" },
        ]});
        let assets = release["assets"].as_array().unwrap();
        assert!(matches!(gh_sum(&release, &assets[0]), Some(GhSum::Digest(d)) if d.hex() == A));
        assert!(matches!(gh_sum(&release, &assets[1]), Some(GhSum::File(u)) if u == "https://x/old.zip.sha256"));
        assert!(gh_sum(&release, &assets[3]).is_none());
    }

    #[test]
    fn hashes_a_stream() {
        let want = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let mut r = Running::new();
        r.update(b"hel");
        r.update(b"lo");
        assert_eq!(r.finish().hex(), want);
    }

    #[test]
    fn names_the_file_in_a_mismatch() {
        let s = Source::pinned("https://h/dl/tool-1.2.tar.gz?x=1", A);
        assert_eq!(s.file_name(), "tool-1.2.tar.gz");
        let e = mismatch(&s, &Sha256::parse(B).unwrap());
        assert!(e.starts_with("tools:checksum_mismatch:tool-1.2.tar.gz"), "{e}");
        assert!(e.contains(A) && e.contains(B), "{e}");
    }
}
