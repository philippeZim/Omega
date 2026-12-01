#!/usr/bin/env sh
# Builds omega-agent (SSH remote projects, #312) for the servers this machine can build for. A
# development build of Omega finds them in src-tauri/target/<target>/release. Releases build all
# six targets in .github/workflows/release.yml.
#   dev/build-agents.sh                  native Linux musl build (or the macOS/Windows host's own)
#   dev/build-agents.sh <target>...      the given targets (cargo-zigbuild is used if installed)
set -eu
cd "$(dirname "$0")/../src-tauri"
if [ $# -eq 0 ]; then
  case "$(uname -sm)" in
    "Linux x86_64") set -- x86_64-unknown-linux-musl ;;
    "Linux aarch64") set -- aarch64-unknown-linux-musl ;;
    "Darwin arm64") set -- aarch64-apple-darwin ;;
    "Darwin x86_64") set -- x86_64-apple-darwin ;;
    *) echo "Pass the target(s) to build." >&2; exit 1 ;;
  esac
fi
for t in "$@"; do
  rustup target add "$t" >/dev/null 2>&1 || true
  if command -v cargo-zigbuild >/dev/null 2>&1 && case "$t" in *linux*) true ;; *) false ;; esac; then
    cargo zigbuild --release -p omega-agent --target "$t"
  else
    cargo build --release -p omega-agent --target "$t"
  fi
  echo "built src-tauri/target/$t/release/omega-agent"
done
