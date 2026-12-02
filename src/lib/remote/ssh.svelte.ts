/**
 * SSH remote projects (#312): saved connections, their state, password prompts, and opening a
 * folder on a server. A remote folder's path is `ssh://<connection id>/<server path>`; the file
 * commands in Rust send such paths to the omega-agent on the server, so the rest of the app
 * treats it like a local folder.
 */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "../windowEvents";
import { sshErrorText } from "../fsError";
import { t } from "../i18n/index.svelte";
import { ui } from "../ui.svelte";

export interface SshConn {
  id: string;
  name: string;
  host: string;
  user?: string | null;
  port?: number | null;
  identity?: string | null;
  /** The folder opened last on this server (server path). */
  folder?: string | null;
}

export interface ConfigHost {
  alias: string;
  hostName?: string | null;
  user?: string | null;
  port?: number | null;
}

export interface RemoteInfo {
  id: string;
  /** The home folder as a remote path. */
  home: string;
  os: string;
}

export interface SshPrompt {
  req: number;
  conn: string;
  prompt: string;
  confirm: boolean;
  /** The previous answer to this question was wrong. */
  retry?: boolean;
}

export type ConnState = "connecting" | "connected" | "disconnected";

export const ssh = $state({
  conns: [] as SshConn[],
  state: {} as Record<string, ConnState>,
  /** The last error per connection, until the next attempt. */
  error: {} as Record<string, string>,
  /** What each connected server told about itself (OS, home folder). */
  info: {} as Record<string, RemoteInfo>,
  /** Seconds until the next automatic reconnect of a lost connection, per connection. */
  retry: {} as Record<string, number>,
  /** Forwarded ports per connection (server port → local port). */
  forwards: {} as Record<string, { remote: number; local: number }[]>,
  /** Questions from ssh (passwords, unknown host keys), oldest first. */
  prompts: [] as SshPrompt[],
  /** The manager dialog: closed, the list, the form for a connection, or the folder picker. */
  view: null as null | { kind: "list" } | { kind: "edit"; conn: SshConn } | { kind: "browse"; id: string; path: string },
});

export const SCHEME = "ssh://";

export const isSshPath = (p: string | null | undefined): boolean => !!p && /^ssh:\/\/[A-Za-z0-9_-]+(\/|$)/.test(p);

/** Connection id and server path of a remote path. */
export function sshParts(p: string | null | undefined): { id: string; path: string } | null {
  if (!p) return null;
  const m = /^ssh:\/\/([A-Za-z0-9_-]+)(\/.*)?$/.exec(p);
  if (!m) return null;
  let path = m[2] || "/";
  if (/^\/[A-Za-z]:(\/|$)/.test(path)) path = path.slice(1).replace(/^([A-Za-z]:)$/, "$1/");
  return { id: m[1], path };
}

/** The remote path of a server path on connection `id`. */
export const sshPath = (id: string, server: string) => SCHEME + id + (server.startsWith("/") ? server : "/" + server);

/** A command line as it runs on the server: remote paths become server paths (like the backend does). */
export const serverPaths = (text: string) => text.replace(/ssh:\/\/[A-Za-z0-9_-]+\/(?=[A-Za-z]:)/g, "").replace(/ssh:\/\/[A-Za-z0-9_-]+(?=\/)/g, "");

export const connById = (id: string) => ssh.conns.find((c) => c.id === id) ?? null;

export const connLabel = (c: SshConn | null | undefined, id = "") => (c ? c.name || c.host : id);

/** "name: /server/path" for a remote path, the path itself otherwise. */
export function displayPath(p: string): string {
  const parts = isSshPath(p) ? sshParts(p) : null;
  return parts ? `${connLabel(connById(parts.id), parts.id)}: ${parts.path}` : p;
}

export const isConnected = (id: string) => ssh.state[id] === "connected";

export async function loadConnections() {
  try {
    ssh.conns = (await invoke<SshConn[]>("ssh_connections")) ?? [];
  } catch (e) {
    console.warn("ssh_connections:", e);
  }
}

const connectedHooks = new Set<(id: string) => void>();
const lostHooks = new Set<(id: string, error: string) => void>();
/** Runs `fn` when a connection drops by itself (not by `disconnect`). */
export function onLost(fn: (id: string, error: string) => void) {
  lostHooks.add(fn);
  return () => lostHooks.delete(fn);
}
/** Runs `fn` whenever a connection comes up (to reload a remote tree, watch it again …). */
export function onConnected(fn: (id: string) => void) {
  connectedHooks.add(fn);
  return () => connectedHooks.delete(fn);
}

/** Runs a start-up call whose failure (no backend, e.g. in tests) doesn't matter. */
function quiet(p: unknown) {
  try {
    void Promise.resolve(p).catch(() => {});
  } catch {
    // listen() can throw before it returns a promise.
  }
}

quiet(listen<{ id: string; state: ConnState; error?: string }>("ssh-state", ({ payload }) => {
  const was = ssh.state[payload.id];
  ssh.state[payload.id] = payload.state;
  if (payload.error) ssh.error[payload.id] = sshErrorText(payload.error);
  else if (payload.state !== "disconnected") delete ssh.error[payload.id];
  if (payload.state === "connected" && was !== "connected") for (const fn of connectedHooks) fn(payload.id);
  // Prompts of a finished attempt have no one waiting for them any more.
  if (payload.state !== "connecting") {
    const name = connLabel(connById(payload.id), payload.id);
    ssh.prompts = ssh.prompts.filter((p) => p.conn !== name);
  }
  if (payload.state === "disconnected" && was === "connected" && payload.error) {
    ui.toast(t("remote.lost", { name: connLabel(connById(payload.id), payload.id) }), "error");
    for (const fn of lostHooks) fn(payload.id, payload.error);
  }
}));
quiet(listen<SshPrompt>("ssh-askpass", ({ payload }) => void ssh.prompts.push(payload)));
quiet(listen("ssh-connections-changed", () => void loadConnections()));

// After the importing modules are set up (they may still be initialising when this runs).
setTimeout(() => {
  void loadConnections();
  quiet(Promise.resolve(invoke<string[]>("ssh_connected")).then((ids) => ids?.forEach((id) => (ssh.state[id] = "connected"))));
}, 0);

export function answerPrompt(req: number, answer: string | null) {
  ssh.prompts = ssh.prompts.filter((p) => p.req !== req);
  void invoke("ssh_askpass_reply", { req, answer });
}

const pending = new Map<string, Promise<RemoteInfo>>();

/** Connects (once, even if asked several times at once). Rejects with a readable message. */
export function connect(id: string): Promise<RemoteInfo> {
  let p = pending.get(id);
  if (!p) {
    ssh.state[id] = "connecting";
    delete ssh.error[id];
    p = Promise.resolve(invoke<RemoteInfo>("ssh_connect", { id }))
      .then((info) => {
        ssh.state[id] = "connected";
        ssh.info[id] = info;
        return info;
      })
      .catch((e) => {
        const msg = sshErrorText(e);
        ssh.state[id] = "disconnected";
        ssh.error[id] = msg;
        throw msg;
      })
      .finally(() => pending.delete(id));
    pending.set(id, p);
  }
  return p;
}

export async function disconnect(id: string) {
  await invoke("ssh_disconnect", { id }).catch(() => {});
  ssh.state[id] = "disconnected";
}

/** Makes sure the connection of a remote path is up; true when it is (or the path is local). */
export async function ensureConnected(path: string | null): Promise<boolean> {
  const parts = path && isSshPath(path) ? sshParts(path) : null;
  if (!parts) return true;
  if (isConnected(parts.id)) return true;
  try {
    await connect(parts.id);
    return true;
  } catch {
    return false;
  }
}

export async function saveConnection(c: SshConn): Promise<SshConn> {
  const saved = await invoke<SshConn>("ssh_save", { conn: c });
  const i = ssh.conns.findIndex((x) => x.id === saved.id);
  if (i >= 0) ssh.conns[i] = saved;
  else ssh.conns.push(saved);
  return saved;
}

export async function deleteConnection(id: string) {
  await invoke("ssh_delete", { id });
  ssh.conns = ssh.conns.filter((c) => c.id !== id);
  delete ssh.state[id];
}

export const configHosts = () => invoke<ConfigHost[]>("ssh_config_hosts").catch(() => [] as ConfigHost[]);

/** Remembers the folder opened on a server, so the picker starts there next time. */
export function rememberFolder(path: string) {
  const parts = sshParts(path);
  const c = parts && connById(parts.id);
  if (!c || c.folder === parts.path) return;
  void saveConnection({ ...c, folder: parts.path }).catch(() => {});
}

/** Opens the connection manager. */
export function openManager() {
  ssh.view = { kind: "list" };
}

/** Connects and shows the folder picker for connection `id`. */
export async function browse(id: string) {
  try {
    const info = await connect(id);
    const c = connById(id);
    ssh.view = { kind: "browse", id, path: c?.folder ? sshPath(id, c.folder) : info.home };
  } catch (e) {
    ui.toast(t("remote.connectFailed", { name: connLabel(connById(id), id), error: String(e) }), "error");
  }
}

// ------------------------------------------------------------------ automatic reconnect (#316)

/** Waits between attempts, in seconds; then the user reconnects by hand. */
const RETRY_DELAYS = [3, 6, 12, 30, 60];
const retryTimers = new Map<string, number>();

/** Errors where trying again can't help (wrong password, changed host key, deleted connection). */
const hopeless = (e: string) => /Permission denied|Host key verification failed|REMOTE HOST IDENTIFICATION HAS CHANGED|Too many authentication failures|remote\.err\.unknown|no longer exists|No ssh program/i.test(e);

/** Reconnects a lost connection a few times, while `wanted()` says it's still needed. */
export function reconnectLater(id: string, wanted: () => boolean, attempt = 0) {
  stopReconnect(id);
  if (attempt >= RETRY_DELAYS.length) return;
  let left = RETRY_DELAYS[attempt];
  ssh.retry[id] = left;
  const tick = () => {
    if (!wanted() || ssh.state[id] === "connected") return stopReconnect(id);
    if (--left > 0) {
      ssh.retry[id] = left;
      retryTimers.set(id, window.setTimeout(tick, 1000));
      return;
    }
    delete ssh.retry[id];
    retryTimers.delete(id);
    connect(id).catch((e) => {
      if (!hopeless(String(e)) && wanted()) reconnectLater(id, wanted, attempt + 1);
    });
  };
  retryTimers.set(id, window.setTimeout(tick, 1000));
}

export function stopReconnect(id: string) {
  const timer = retryTimers.get(id);
  if (timer) clearTimeout(timer);
  retryTimers.delete(id);
  delete ssh.retry[id];
}

// ------------------------------------------------------------------ port forwarding (#316)

export async function refreshForwards(id: string) {
  ssh.forwards[id] = await invoke<{ remote: number; local: number }[]>("ssh_forwards", { id }).catch(() => []);
}

/** Makes the server's `port` reachable on localhost; returns the local port. */
export async function forwardPort(id: string, port: number): Promise<number> {
  const f = await invoke<{ remote: number; local: number }>("ssh_forward", { id, port });
  await refreshForwards(id);
  return f.local;
}

export async function stopForward(id: string, port: number) {
  await invoke("ssh_unforward", { id, port }).catch(() => {});
  await refreshForwards(id);
}

/** A web address on the server's own machine (localhost), with its port. */
export function serverLocalPort(url: string): number | null {
  try {
    const u = new URL(url);
    if (!/^https?:$/.test(u.protocol) || !["localhost", "127.0.0.1", "0.0.0.0", "[::1]"].includes(u.hostname)) return null;
    return Number(u.port || (u.protocol === "https:" ? 443 : 80));
  } catch {
    return null;
  }
}

/** The same address, on this computer's forwarded port. */
export function forwardedUrl(url: string, local: number): string {
  const u = new URL(url);
  u.hostname = "localhost";
  u.port = String(local);
  return u.toString();
}
