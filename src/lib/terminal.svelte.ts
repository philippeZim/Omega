/** Terminal sessions (PTY in Rust, xterm.js in the UI). Sessions survive mode switches. */
import { invoke } from "@tauri-apps/api/core";
import { onGlobalChange } from "./windowStorage";
import { listen } from "./windowEvents";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import { WebLinksAddon } from "@xterm/addon-web-links";
import { openUrl } from "./native";
import { readText, writeText } from "@tauri-apps/plugin-clipboard-manager";
import "@xterm/xterm/css/xterm.css";
import { t, i18n } from "./i18n/index.svelte";
import { hasUnquotable, q, IS_MAC } from "./platform";
import { serverPaths, sshParts, serverLocalPort, forwardPort, forwardedUrl, connLabel, connById, isSshPath, ensureConnected, onConnected } from "./remote/ssh.svelte";
import { sshErrorText } from "./fsError";
import { ui } from "./ui.svelte";
import { showView, hideView, toggleView } from "./layout.svelte";

/** Set by the command registry: true if the key is an app shortcut that should bypass the shell. */
let terminalKeyFilter: (e: KeyboardEvent) => boolean = () => false;
export function setTerminalKeyFilter(fn: typeof terminalKeyFilter) {
  terminalKeyFilter = fn;
}

/** "build"/"run": one command per start (see `runTask`); "remote": a terminal on the collab host (no local shell); "guest-shell": the host's read-only view of a shell it granted a guest. */
export type TermKind = "shell" | "build" | "run" | "remote" | "guest-shell";
/** State of a Build/Run tab's last command. */
export type TaskStatus = "running" | "ok" | "fail" | "stopped";

export interface TermTab {
  id: string;
  title: string;
  kind: TermKind;
  exited: boolean;
  /** build/run: state and exit code of the last command. */
  status?: TaskStatus;
  code?: number | null;
  /** build/run: identifies the current command, a higher number is a later start. */
  taskId?: number;
  /** build/run: the current command changes packages (a guest with `packages` may stop it). */
  packageTask?: boolean;
  /** Collab guest: this tab is a real shell on the host's machine. */
  hostShell?: boolean;
}

// Where and whether the terminal view is shown is managed by layout.svelte.ts.
export const terms = $state({
  tabs: [] as TermTab[],
  active: null as string | null,
  /** true: all terminals side by side (sharing the space); false: one terminal at a time (tabs). */
  split: localStorage.getItem("termSplit") === "true",
});

export function toggleSplit() {
  terms.split = !terms.split;
  localStorage.setItem("termSplit", String(terms.split));
}

export interface ShellInfo {
  id: string;
  label: string;
}

let shellList: Promise<ShellInfo[]> | null = null;
/** Available shells (first = system default). */
export const listShells = () => (shellList ??= invoke<ShellInfo[]>("list_shells").catch(() => []));

/** Shell for new terminals ("" = system default); persisted. */
export const shellPref = $state({ id: localStorage.getItem("terminalShell") ?? "" });
export function setDefaultShell(id: string) {
  shellPref.id = id;
  localStorage.setItem("terminalShell", id);
}
onGlobalChange("terminalShell", (v) => (shellPref.id = v ?? ""));

interface Instance {
  kind: TermKind;
  /** Id of the PTY currently behind this tab (a Build/Run tab gets a new one per command). */
  pty: string;
  /** build/run: command of the current start, when it started, and what happens when it ends. */
  task?: { cmd: string; started: number; stopRequested: boolean; guestInput?: boolean; onExit?: (code: number | null) => void };
  /** remote: where typed input goes (the host's Run terminal). */
  onInput?: (data: string) => void;
  /** remote: the tab changed size. */
  onResized?: () => void;
  /** remote, guest-shell: the tab is being closed. */
  onClose?: () => void;
  /** guest-shell: output handed to xterm and not parsed yet, and whether some had to be dropped. */
  viewPending?: number;
  viewSkipped?: boolean;
  shell: string | null;
  term: Terminal;
  fit: FitAddon;
  el: HTMLDivElement;
  spawned: boolean;
  cwd: string | null;
  /** Where the shell was started (`cwd` or the project folder), to start it again there. */
  spawnCwd?: string | null;
  pending: string[];
}
const instances = new Map<string, Instance>();
/** PTY id → tab id. */
const ptyTab = new Map<string, string>();
const ptyOf = (id: string) => instances.get(id)?.pty ?? id;

/**
 * Opens a link from a terminal. In a terminal on an SSH server, `localhost` is the server: its
 * port is forwarded to this computer first (a dev server's "http://localhost:5173", #316).
 */
async function openTermLink(id: string, uri: string) {
  const conn = sshParts(instances.get(id)?.cwd)?.id;
  const port = conn ? serverLocalPort(uri) : null;
  if (!conn || !port) return openUrl(uri);
  try {
    const local = await forwardPort(conn, port);
    if (local !== port) ui.toast(t("remote.forwarded", { remote: String(port), server: connLabel(connById(conn), conn), local: String(local) }));
    await openUrl(forwardedUrl(uri, local));
  } catch (e) {
    ui.toast(t("remote.forwardFailed", { error: sshErrorText(e) }), "error");
  }
}

/** Keyboard or paste input of a tab: a host terminal gets it via `onInput`, a view takes none. */
function typeInto(id: string, data: string) {
  const inst = instances.get(id);
  if (inst?.kind === "remote") inst.onInput?.(data);
  else if (inst?.kind !== "guest-shell") invoke("pty_write", { id: ptyOf(id), data }).catch(() => {});
}

/**
 * Called after a tool install changed the effective PATH. Build/Run commands get a fresh process
 * (and so the new PATH) every time; open shells keep theirs, like in any terminal.
 */
export function pathChanged() {}
let counter = 1;

const decoder = new Map<string, TextDecoder>();
listen<{ id: string; data: string }>("pty-data", (e) => {
  const tid = ptyTab.get(e.payload.id);
  const inst = tid ? instances.get(tid) : undefined;
  if (!inst) return;
  if (inst.kind === "guest-shell" && !viewHasRoom(inst, e.payload.id, e.payload.data.length)) return;
  const bin = Uint8Array.from(atob(e.payload.data), (c) => c.charCodeAt(0));
  let d = decoder.get(e.payload.id);
  if (!d) decoder.set(e.payload.id, (d = new TextDecoder()));
  const text = d.decode(bin, { stream: true });
  if (inst.kind === "guest-shell") writeView(inst, text, e.payload.data.length);
  else inst.term.write(text);
});
listen<{ id: string; code: number | null }>("pty-exit", (e) => {
  const tid = ptyTab.get(e.payload.id);
  ptyTab.delete(e.payload.id);
  decoder.delete(e.payload.id);
  const inst = tid ? instances.get(tid) : undefined;
  const tab = terms.tabs.find((t) => t.id === tid);
  if (!inst || !tab || inst.pty !== e.payload.id) return;
  if (inst.task) return finishTask(tab, inst, e.payload.code);
  tab.exited = true;
  // A shell on an SSH server ends without a code when the connection drops: it starts again
  // in the same folder once the server is back (#316).
  const conn = e.payload.code === null && inst.kind === "shell" ? sshParts(inst.spawnCwd)?.id : undefined;
  if (conn) {
    inst.term.write(`\r\n\x1b[90m${t("remote.termLost")}\x1b[0m\r\n`);
    const off = onConnected((c) => {
      if (c !== conn) return;
      off();
      const cur = instances.get(tid!);
      const container = cur?.el.parentElement;
      if (!cur || cur !== inst || !container || !terms.tabs.some((x) => x.id === tid)) return;
      tab.exited = false;
      cur.spawned = false;
      // The exit removed the PTY's tab mapping; the new shell's output must find the tab again.
      ptyTab.set(cur.pty, tid!);
      cur.term.reset();
      void attach(tid!, container, cur.spawnCwd ?? null);
    });
    return;
  }
  inst.term.write(`\r\n\x1b[90m${t("code.term.exited")}\x1b[0m\r\n`);
});

/** Most unparsed output of a guest's shell the host's view holds; the rest is skipped, not queued. */
export const VIEW_MAX_PENDING = 512 * 1024;

function viewHasRoom(inst: Instance, pty: string, size: number) {
  if ((inst.viewPending ?? 0) + size <= VIEW_MAX_PENDING) return true;
  inst.viewSkipped = true;
  decoder.delete(pty); // a cut can fall inside a character
  return false;
}

function writeView(inst: Instance, text: string, size: number) {
  inst.viewPending = (inst.viewPending ?? 0) + size;
  inst.term.write(text, () => {
    inst.viewPending! -= size;
    if (!inst.viewSkipped || inst.viewPending! > VIEW_MAX_PENDING / 2) return;
    inst.viewSkipped = false;
    // CAN ends a sequence the cut may have left open, so the marker is shown as text.
    inst.term.write(`\x18\x1b[0m\r\n\x1b[2m${t("ai.collab.shell.skipped")}\x1b[0m\r\n`);
  });
}

const theme = {
  background: "rgba(0,0,0,0)",
  foreground: "#e8e8ed",
  cursor: "#6b9be0",
  cursorAccent: "#000000",
  selectionBackground: "rgba(107, 155, 224,0.35)",
  black: "#1c1c1e", red: "#df7067", green: "#7bbf8e", yellow: "#d8c27a",
  blue: "#6b9be0", magenta: "#a993d6", cyan: "#86b9cc", white: "#e5e5ea",
  brightBlack: "#636366", brightRed: "#e08a83", brightGreen: "#94c9a2", brightYellow: "#ddd09a",
  brightBlue: "#8fb2e6", brightMagenta: "#c0aee0", brightCyan: "#a7cbd8", brightWhite: "#ffffff",
};

const ANSI_KEYS = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
  "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite"] as const;

/** Applies a 16-colour palette (from the syntax theme) and the appearance's base colours to all current and future terminals. */
export function setTerminalPalette(ansi: string[], appearance: "dark" | "light" = "dark") {
  const light = appearance === "light";
  const t: Record<string, string> = {
    ...theme,
    foreground: light ? "#1d1d1f" : "#e8e8ed",
    cursor: light ? "#3478f6" : "#6b9be0",
    cursorAccent: light ? "#ffffff" : "#000000",
    selectionBackground: light ? "rgba(52, 120, 246, 0.25)" : "rgba(107, 155, 224,0.35)",
  };
  ANSI_KEYS.forEach((k, i) => (t[k] = ansi[i]));
  Object.assign(theme, t);
  for (const inst of instances.values()) inst.term.options.theme = { ...theme };
}

let fontSize = 13;
export function setTerminalFontSize(px: number) {
  fontSize = px;
  for (const [id, inst] of instances) {
    inst.term.options.fontSize = px;
    fitTerm(id);
  }
}

/**
 * Copy & paste keys of the terminal (#311, #319). Linux: Ctrl+Shift+C / V like other terminals, and
 * Ctrl+C / V as well, because Omarchy's Super+C / V reach a non-terminal window as Ctrl+C / V. Ctrl+C
 * only copies a selection, without one it stays SIGINT. macOS: Cmd+C copies; Cmd+V is not handled,
 * the native paste event reaches xterm by itself (reading the clipboard as well pasted twice).
 */
export function clipboardKey(e: Pick<KeyboardEvent, "key" | "ctrlKey" | "shiftKey" | "altKey" | "metaKey">, hasSelection: boolean, mac: boolean): "copy" | "paste" | null {
  const key = e.key.toLowerCase();
  if (e.altKey || (key !== "c" && key !== "v")) return null;
  if (mac) return e.metaKey && !e.ctrlKey && key === "c" && hasSelection ? "copy" : null;
  if (!e.ctrlKey) return null;
  if (key === "v") return "paste";
  return e.shiftKey || hasSelection ? "copy" : null;
}

/** Shells left over from a previous page load are ended before the first new one starts. */
const leftoversKilled = invoke("pty_kill_all").catch(() => {});

export function newTerminal(cwd: string | null, kind: TermKind = "shell", title?: string, shell?: ShellInfo, background = false): string {
  const id = `t${Date.now().toString(36)}${counter}`;
  const term = new Terminal({
    fontFamily: '"JetBrains Mono Variable", "JetBrainsMono Nerd Font", monospace',
    fontSize,
    lineHeight: 1.2,
    cursorBlink: true,
    cursorStyle: "bar",
    allowTransparency: true,
    scrollback: 10000,
    theme: { ...theme },
    macOptionIsMeta: true,
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.loadAddon(new WebLinksAddon((_e, uri) => void openTermLink(id, uri)));
  term.attachCustomKeyEventHandler((e) => {
    if (e.type !== "keydown") return true;
    const action = clipboardKey(e, term.hasSelection(), IS_MAC);
    if (action === "copy") {
      const text = term.getSelection();
      if (!text) return false;
      writeText(text).catch(() => navigator.clipboard.writeText(text).catch(() => {}));
      // Ctrl+C copied; the next Ctrl+C without a selection is SIGINT again.
      if (e.ctrlKey && !e.shiftKey) term.clearSelection();
      return false;
    }
    if (action === "paste") {
      // The browser would paste natively as well (twice, or not at all in WebKitGTK).
      e.preventDefault();
      readText()
        .catch(() => navigator.clipboard.readText())
        .then((t) => { if (t) term.paste(t); })
        .catch(() => {});
      return false;
    }
    // App shortcuts that are allowed in the terminal (mode switch, terminal toggle, debugger keys …).
    if (terminalKeyFilter(e)) return false;
    return true;
  });
  term.onData((data) => typeInto(id, data));
  term.onResize(({ cols, rows }) => {
    const inst = instances.get(id);
    if (inst?.kind === "remote") inst.onResized?.();
    else if (inst?.kind !== "guest-shell") invoke("pty_resize", { id: ptyOf(id), cols, rows }).catch(() => {});
  });

  const el = document.createElement("div");
  el.className = "term-host";
  el.dataset.tid = id;
  instances.set(id, { kind, pty: id, shell: shell?.id ?? (shellPref.id || null), term, fit, el, spawned: false, cwd, pending: [] });
  ptyTab.set(id, id);
  // Lowest free number, so a fresh panel starts again at "Terminal 1".
  let n = 1;
  while (terms.tabs.some((t) => t.title === `Terminal ${n}`)) n++;
  terms.tabs.push({ id, title: title ?? (kind === "run" ? t("common.run") : kind === "build" ? t("code.act.build") : shell ? shell.label : `Terminal ${n}`), kind, exited: false });
  counter++;
  // A guest opening a shell must not take over the host's view or focus, or become the terminal
  // that tools read by default: only the host's View button selects it.
  if (kind !== "guest-shell") {
    // In the background it only becomes active if there is no tab to keep: the panel needs one.
    if (!background || !terms.active) terms.active = id;
    if (!background) showView("terminal");
  }
  return id;
}

/** Attaches the xterm DOM to its container and starts the shell once it has a real size. */
export async function attach(id: string, container: HTMLElement, cwdFallback: string | null = null) {
  const inst = instances.get(id);
  if (!inst) return;
  if (inst.el.parentElement !== container) container.appendChild(inst.el);
  if (!inst.term.element) {
    await document.fonts.load('13px "JetBrains Mono Variable"').catch(() => {});
    inst.term.open(inst.el);
  }
  fitTerm(id);
  if (inst.kind === "remote" || inst.kind === "guest-shell") inst.spawned = true;
  if (!inst.spawned) {
    inst.spawned = true;
    await leftoversKilled;
    const cwd = inst.cwd ?? cwdFallback;
    inst.spawnCwd = cwd;
    // A terminal in a folder on an SSH server starts once the server is reachable (#316).
    if (isSshPath(cwd) && !(await ensureConnected(cwd))) {
      inst.spawned = false;
      inst.term.write(`\x1b[2m${t("remote.termWaiting")}\x1b[0m\r\n`);
      const off = onConnected((conn) => {
        if (sshParts(cwd)?.id !== conn || inst.spawned || !instances.has(id)) return;
        off();
        inst.term.reset();
        void attach(id, container, cwdFallback);
      });
      return;
    }
    try {
      await invoke("pty_spawn", { id, cwd, cols: inst.term.cols, rows: inst.term.rows, kind: inst.kind, shell: inst.shell });
    } catch (e) {
      inst.term.write(`\x1b[31m${String(e).startsWith("ssh:") ? sshErrorText(e) : String(e)}\x1b[0m\r\n`);
      return;
    }
    for (const p of inst.pending) await invoke("pty_write", { id, data: p });
    inst.pending = [];
  }
}

export function fitTerm(id: string | null) {
  if (!id) return;
  const inst = instances.get(id);
  // A guest's shell keeps the guest's size, the host only watches it.
  if (!inst?.term.element || inst.kind === "guest-shell" || !inst.el.isConnected || inst.el.clientHeight < 10) return;
  try {
    inst.fit.fit();
  } catch {
    /* not visible */
  }
}

export function focusTerm(id = terms.active) {
  if (id) instances.get(id)?.term.focus();
}

/** Kills a session and removes its tab; returns the tab's former index. */
function discardTerminal(id: string): number {
  const pty = ptyOf(id);
  invoke("pty_kill", { id: pty });
  ptyTab.delete(pty);
  const closing = instances.get(id);
  closing?.term.dispose();
  closing?.el.remove();
  instances.delete(id);
  decoder.delete(pty);
  const i = terms.tabs.findIndex((t) => t.id === id);
  terms.tabs.splice(i, 1);
  closing?.onClose?.();
  return i;
}

export function closeTerminal(id: string) {
  const i = discardTerminal(id);
  if (terms.active === id) {
    const next = terms.tabs[Math.max(0, i - 1)];
    terms.active = (next?.kind === "guest-shell" ? terms.tabs.find((x) => x.kind !== "guest-shell") : next)?.id ?? null;
  }
  // Closing the last terminal hides the panel instead of spawning a new shell.
  if (!terms.tabs.some((x) => x.kind !== "guest-shell") && !terms.active) hideView("terminal");
}

// ------------------------------------------------------------------ Build / Run tabs

/** Collab host: also gets the lines Omega writes itself (command header, result line). */
let runEcho: ((text: string) => void) | null = null;
export function setRunEcho(fn: typeof runEcho) {
  runEcho = fn;
}
function echo(inst: Instance, text: string) {
  inst.term.write(text);
  runEcho?.(text);
}

const DIM = "\x1b[2m", RESET = "\x1b[0m";

function duration(ms: number): string {
  const nf = (n: number, digits = 0) => new Intl.NumberFormat(i18n.locale, { maximumFractionDigits: digits }).format(n);
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${nf(ms / 1000, ms < 10_000 ? 1 : 0)} s`;
  return `${nf(Math.floor(ms / 60_000))} min ${nf(Math.round((ms % 60_000) / 1000))} s`;
}

function finishTask(tab: TermTab, inst: Instance, code: number | null) {
  const task = inst.task!;
  const time = duration(Date.now() - task.started);
  const status: TaskStatus = task.stopRequested || code === null ? "stopped" : code === 0 ? "ok" : "fail";
  tab.status = status;
  tab.code = code;
  const line =
    status === "ok" ? `\x1b[32m✓${RESET}${DIM} ${t("code.term.ok", { time })}` :
    status === "fail" ? `\x1b[31m✗ ${t("code.term.failed", { code: String(code), time })}` :
    `${DIM}■ ${t("code.term.stopped", { time })}`;
  // Nothing to type into any more: hide the cursor (term.reset() on the next start brings it back).
  echo(inst, `\r\n${line}${RESET}\r\n\x1b[?25l`);
  const next = task.onExit;
  task.onExit = undefined;
  next?.(status === "stopped" ? null : code);
}

/** Ends the current command of a Build/Run tab without a result line (it's being replaced). */
function dropTask(inst: Instance) {
  if (!inst.task) return;
  inst.task.onExit = undefined;
  const tab = terms.tabs.find((x) => instances.get(x.id) === inst);
  if (tab?.status !== "running") return;
  invoke("pty_kill", { id: inst.pty }).catch(() => {});
  ptyTab.delete(inst.pty);
}

/**
 * Runs one command in the "build" or "run" tab (created on demand, reused and cleared on every
 * start). The tab shows the command as a dim first line, then its output, then the exit code and
 * duration; its status (running / ✓ / ✗ / stopped) is shown in the tab bar. `onExit` gets the exit
 * code (null = stopped). Programs stay interactive: it's a real PTY.
 */
export function runTask(kind: "build" | "run", cmd: string, cwd: string | null, title: string, opts: { focus?: boolean; onExit?: (code: number | null) => void; packageTask?: boolean; background?: boolean } = {}) {
  let tab = terms.tabs.find((x) => x.kind === kind);
  if (!tab) {
    const id = newTerminal(cwd, kind, title, undefined, opts.background);
    tab = terms.tabs.find((x) => x.id === id)!;
    // Build stays left of Run.
    const run = terms.tabs.findIndex((x) => x.kind === "run");
    if (kind === "build" && run >= 0 && run < terms.tabs.indexOf(tab)) terms.tabs.splice(run, 0, ...terms.tabs.splice(terms.tabs.indexOf(tab), 1));
  }
  const inst = instances.get(tab.id)!;
  dropTask(inst);
  tab.title = title;
  tab.status = "running";
  tab.code = undefined;
  tab.exited = false;
  inst.cwd = cwd;
  inst.task = { cmd, started: Date.now(), stopRequested: false, onExit: opts.onExit };
  delete inst.el.dataset.guestText;
  inst.term.reset();
  const refused = hasUnquotable(cmd);
  echo(inst, refused ? `\x1b[31m${t("code.rb.unsafeName")}${RESET}\r\n` : `${DIM}$ ${serverPaths(cmd).replace(/\r?\n/g, " ")}${RESET}\r\n`);
  // Started for a Code Together guest: the host's panel and terminal tab stay as they are.
  if (!opts.background) {
    terms.active = tab.id;
    showView("terminal");
  }
  // Also when refused: otherwise showing the tab would start an interactive shell in it.
  inst.spawned = true;
  if (refused) return finishTask(tab, inst, 127);
  const taskId = counter++;
  tab.taskId = taskId;
  tab.packageTask = !!opts.packageTask;
  const pty = `${tab.id}.${taskId}`;
  inst.pty = pty;
  ptyTab.set(pty, tab.id);
  const id = tab.id;
  leftoversKilled
    .then(() => invoke("pty_spawn", { id: pty, cwd, cols: inst.term.cols, rows: inst.term.rows, kind, shell: null, command: cmd }))
    .catch((e) => {
      if (inst.pty !== pty) return;
      ptyTab.delete(pty);
      echo(inst, `\x1b[31m${String(e).startsWith("ssh:") ? sshErrorText(e) : String(e)}${RESET}\r\n`);
      const tb = terms.tabs.find((x) => x.id === id);
      if (tb) finishTask(tb, inst, 127);
    });
  if (opts.focus ?? true) setTimeout(() => focusTerm(id), 50);
}

/** Runs a single command in the Run tab (installs, debuggee, new projects, AI …). */
export function runCommand(cmd: string, cwd: string | null, title = t("common.run"), focus = true, opts: { packageTask?: boolean; background?: boolean } = {}) {
  runTask("run", cmd, cwd, title, { focus, ...opts });
}

/** True while the Build or Run tab is busy. */
export const taskRunning = (kind?: "build" | "run") => terms.tabs.some((x) => (kind ? x.kind === kind : x.kind === "build" || x.kind === "run") && x.status === "running");

/** Stops a still running command of a Build/Run tab silently (a new start replaces it). */
export function cancelTask(kind: "build" | "run") {
  const tab = terms.tabs.find((x) => x.kind === kind);
  const inst = tab && instances.get(tab.id);
  if (!tab || !inst || tab.status !== "running") return;
  inst.task!.stopRequested = true;
  invoke("pty_kill", { id: inst.pty }).catch(() => {});
}

/** Collab guest: a terminal tab that shows output from the host; typing goes to `onInput`. */
export function remoteTerminal(title: string, onInput: (data: string) => void, opts: { hostShell?: boolean; onResize?: () => void; onClose?: () => void } = {}): string {
  const id = newTerminal(null, "remote", title);
  const inst = instances.get(id)!;
  inst.onInput = onInput;
  inst.onResized = opts.onResize;
  inst.onClose = opts.onClose;
  if (opts.hostShell) terms.tabs.find((x) => x.id === id)!.hostShell = true;
  return id;
}

/** Collab guest: the host side of this tab is gone. */
export function markTerminalExited(id: string) {
  const tab = terms.tabs.find((x) => x.id === id);
  if (tab) tab.exited = true;
}

export function terminalSize(id: string) {
  const inst = instances.get(id);
  return inst ? { cols: inst.term.cols, rows: inst.term.rows } : null;
}

/** Collab host: the read-only tab of a guest's shell. Doesn't take the view or the focus. */
export function openGuestShellView(title: string, cols: number, rows: number, onClose: () => void): string {
  const id = newTerminal(null, "guest-shell", title);
  const inst = instances.get(id)!;
  inst.spawned = true;
  inst.onClose = onClose;
  inst.term.options.disableStdin = true;
  inst.el.dataset.guestText = ""; // kept out of the AI tools' DOM lookups and screenshots
  inst.term.resize(cols, rows);
  return id;
}

/** Collab host: starts the shell behind a view. A view closed meanwhile takes the shell with it. */
export async function spawnGuestShell(id: string, cwd: string, cols: number, rows: number) {
  await leftoversKilled;
  if (!instances.has(id)) return;
  await invoke("pty_spawn", { id, cwd, cols, rows, kind: "guest-shell", shell: null });
  if (!instances.has(id)) await invoke("pty_kill", { id });
}

const guestWrite = (id: string, data: string, target: "task" | "shell"): Promise<"ok" | "busy" | "ended"> =>
  invoke("pty_write_guest", { id, data, target }).then(
    () => "ok" as const,
    (e) => (String(e) === "pty:busy" ? ("busy" as const) : ("ended" as const)),
  );

/** Collab host: a guest's input for its shell. */
export function writeGuestShell(id: string, data: string) {
  return instances.get(id)?.kind === "guest-shell" ? guestWrite(id, data, "shell") : Promise.resolve("ended" as const);
}

/** Collab host: follows the size of the guest's terminal. */
export function resizeGuestShell(id: string, cols: number, rows: number) {
  const inst = instances.get(id);
  if (inst?.kind !== "guest-shell") return;
  inst.term.resize(cols, rows);
  invoke("pty_resize", { id, cols, rows }).catch(() => {});
}

/** Writes output into a terminal (remote mirrors). */
export function writeTerminal(id: string, data: string) {
  instances.get(id)?.term.write(data);
}

/** Id of the Run terminal tab, if any. */
export const runTerminalId = () => terms.tabs.find((t) => t.kind === "run")?.id ?? null;

/** Collab host: whether PTY output belongs to the Build or Run tab (mirrored to guests). */
export const isTaskPty = (pty: string) => {
  const tab = terms.tabs.find((x) => x.id === ptyTab.get(pty));
  return tab?.kind === "build" || tab?.kind === "run";
};

/** Sends input to a terminal tab: its shell, or the program running in a Build/Run tab (own PTY per run). */
export function sendInput(id: string, data: string): Promise<void> {
  const inst = instances.get(id);
  if (inst?.kind === "guest-shell") return Promise.reject(new Error("read-only terminal"));
  if (inst?.kind === "remote") return Promise.resolve(inst.onInput?.(data));
  return invoke("pty_write", { id: ptyOf(id), data });
}

/** Sends input to the program in the Run tab (collab guests type here). */
export function writeRun(data: string) {
  const id = runTerminalId();
  if (id) invoke("pty_write", { id: ptyOf(id), data }).catch(() => {});
}

/** The command Stop applies to: a running Build first, then Run. */
const runningTaskTab = () => terms.tabs.find((x) => x.kind === "build" && x.status === "running") ?? terms.tabs.find((x) => x.kind === "run" && x.status === "running");

/** Stop: Ctrl+C to the running Build or Run command (the result line then says "stopped"). */
export function interruptRun() {
  const tab = runningTaskTab();
  const inst = tab && instances.get(tab.id);
  if (!inst?.task) return;
  inst.task.stopRequested = true;
  invoke("pty_write", { id: inst.pty, data: "\x03" }).catch(() => {});
}

/** Stops the running command only if it still is `taskId`, so a late Stop can't hit a newer run. */
export function interruptTask(taskId: number): boolean {
  if (runningTaskTab()?.taskId !== taskId) return false;
  interruptRun();
  return true;
}

/**
 * Collab host: a guest's input for the running command. Only reaches exactly `taskId`, while it runs
 * and nobody asked it to stop; the backend also refuses a PTY that isn't a live command.
 */
export function writeTaskInput(taskId: number, data: string): Promise<"ok" | "busy" | "ended"> {
  const tab = runningTaskTab();
  const inst = tab && instances.get(tab.id);
  if (tab?.taskId !== taskId || !inst?.task || inst.task.stopRequested || inst.pty !== `${tab.id}.${taskId}`) return Promise.resolve("ended");
  inst.task.guestInput = true;
  inst.el.dataset.guestText = "";
  return guestWrite(inst.pty, data, "task");
}

/** Whether the running command `taskId` is a package task; null when that command isn't running. */
export function runningPackageTask(taskId: number): boolean | null {
  const tab = runningTaskTab();
  return tab?.taskId === taskId ? !!tab.packageTask : null;
}

export interface TaskState {
  running: boolean;
  kind: "build" | "run" | null;
  taskId: number | null;
  status: TaskStatus | null;
  /** Only set while a package task runs. */
  packages?: true;
}

/** The command Stop would hit, or else the latest one. Reactive. */
export function taskState(): TaskState {
  const latest = terms.tabs.filter((x) => (x.kind === "build" || x.kind === "run") && x.taskId !== undefined).sort((a, b) => b.taskId! - a.taskId!)[0];
  const tab = runningTaskTab() ?? latest;
  if (!tab) return { running: false, kind: null, taskId: null, status: null };
  const running = tab.status === "running";
  return { running, kind: tab.kind as "build" | "run", taskId: tab.taskId ?? null, status: tab.status ?? null, ...(running && tab.packageTask ? { packages: true as const } : {}) };
}

/** Quotes for the Run terminal's shell (POSIX sh, or cmd.exe on Windows). */
export const shellQuote = q;

export function toggleTerminal() {
  toggleView("terminal");
}

/** Whether this tab's content is kept away from the AI tools. */
export const isGuestText = (id: string) => !!instances.get(id) && "guestText" in instances.get(id)!.el.dataset;

export const GUEST_INPUT_WITHHELD = "[Not shown: a Code Together guest typed into this run.]";

/** Last `lines` lines of a terminal's buffer (for the control MCP). */
export function readTerminal(id: string | null = terms.active, lines = 60): string {
  const inst = id ? instances.get(id) : null;
  // What a guest typed or ran must not become instructions for the host's AI tools.
  if (!inst || inst.kind === "guest-shell") return "";
  if (inst.task?.guestInput) return GUEST_INPUT_WITHHELD;
  const buf = inst.term.buffer.active;
  const out: string[] = [];
  const end = buf.baseY + buf.cursorY;
  for (let i = Math.max(0, end - lines + 1); i <= end; i++) out.push(buf.getLine(i)?.translateToString(true) ?? "");
  return out.join("\n").replace(/\n+$/, "");
}

/** Opens a new shell tab and runs a command in it (e.g. `claude`). */
export function newTerminalWith(cmd: string, cwd: string | null, title: string): string {
  const id = newTerminal(cwd, "shell", title);
  instances.get(id)!.pending.push(`${cmd}\r`);
  setTimeout(() => focusTerm(id), 80);
  return id;
}
