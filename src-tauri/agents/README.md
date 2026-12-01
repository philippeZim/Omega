The omega-agent builds that Omega bundles for SSH remote projects (#312) land here: the release
workflow puts `omega-agent-<target>[.exe].gz` for every server OS and CPU into this folder before
`tauri build`. A local build doesn't need them; `dev/build-agents.sh` builds the ones it can.
