import { t, type Key } from "./i18n/index.svelte";

const SSH_CODES = ["disconnected", "timeout", "lost", "no_client", "no_agent", "unsupported_os", "agent_failed", "agent_mismatch", "upload_failed", "unknown", "bad_host", "bad_user", "bad_identity", "bad_port", "install_on_server", "forward_failed", "forward_refused"] as const;

/** An error of an SSH remote project ("ssh:<code>[:<detail>]", #312) as text; ssh's own messages pass through. */
export function sshErrorText(e: unknown): string {
  const m = /^ssh:([a-z_]+)(?::([\s\S]*))?$/.exec(String(e));
  if (!m || !(SSH_CODES as readonly string[]).includes(m[1])) return String(e);
  const text = t(`remote.err.${m[1]}` as Key, { detail: m[2] ?? "" });
  // agent_failed carries the server's output, which says why.
  return m[1] === "agent_failed" && m[2] ? `${text}: ${m[2]}` : text;
}

const CODES = ["not_utf8", "not_found", "permission_denied", "exists", "is_dir", "not_dir", "not_empty", "outside_project", "too_large", "not_file", "into_itself", "other_device"] as const;

const baseName = (p: string) => p.split(/[\\/]/).filter(Boolean).pop() ?? p;

/**
 * Turns an error from a file command into the text shown to the user. The backend (fs.rs) sends
 * known file errors as a code "fs:<code>"; these become a translated message naming the file.
 * Anything else is passed through unchanged.
 */
export function fsErrorText(e: unknown, path: string): string {
  if (String(e).startsWith("ssh:")) return sshErrorText(e);
  const m = /^fs:([a-z0-9_]+)$/.exec(String(e));
  if (!m || !(CODES as readonly string[]).includes(m[1])) return String(e);
  return t(`app.fsErr.${m[1]}` as Key, { name: baseName(path) });
}
