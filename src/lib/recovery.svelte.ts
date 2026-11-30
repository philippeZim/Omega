// Crash recovery (#170): while a tab has unsaved edits, its content is kept in a private folder of
// the backend (recovery.rs). The entry goes once the tab is saved, discarded or closed, or the
// window closes with the user's consent. Whatever is left at the next start came from a crash,
// power loss or forced quit, and is brought back as unsaved, recovered tabs.
import { invoke } from "@tauri-apps/api/core";
import * as ed from "./editor";
import { app, recoveryHooks, restoreRecovered } from "./state.svelte";
import { ui } from "./ui.svelte";
import { t } from "./i18n/index.svelte";
import { byteLength } from "./largeFile";
import { keepsRecovery, parseEntry, RECOVERY_LIMIT, type RecoveryEntry } from "./recoveryData";

/** Written once typing pauses this long, and at least this often while it goes on. */
const DELAY = 1000;
const MAX_WAIT = 10_000;

const timers = new Map<string, { timer: number; since: number }>();
/** Tabs that (may) have an entry on disk. */
const stored = new Set<string>();
/** Writes and removals of one tab run in order. */
const queues = new Map<string, Promise<unknown>>();
let started = false;
let warned = false;

function enqueue(id: string, job: () => Promise<unknown>) {
  const next = (queues.get(id) ?? Promise.resolve()).then(job).catch(() => {});
  queues.set(id, next);
  void next.then(() => queues.get(id) === next && queues.delete(id));
  return next;
}

function tooLarge(name: string) {
  if (warned) return;
  warned = true;
  ui.toast(t("app.recovery.tooLarge", { name }), "error");
}

function schedule(id: string) {
  const now = Date.now();
  const cur = timers.get(id);
  clearTimeout(cur?.timer);
  const since = cur?.since ?? now;
  const wait = Math.max(0, Math.min(DELAY, since + MAX_WAIT - now));
  timers.set(id, { timer: window.setTimeout(() => write(id), wait), since });
}

function write(id: string) {
  clearTimeout(timers.get(id)?.timer);
  timers.delete(id);
  const tab = app.tabs.find((x) => x.id === id);
  if (!tab || !keepsRecovery(tab) || !ed.hasDoc(id)) return drop(id);
  const text = ed.getText(id);
  if (byteLength(text) > RECOVERY_LIMIT) {
    tooLarge(tab.name);
    return drop(id);
  }
  const entry: RecoveryEntry = { v: 1, id, path: tab.path, name: tab.name, text, ...(tab.eol ? { eol: tab.eol } : {}), ...(tab.mode ? { mode: tab.mode } : {}) };
  stored.add(id);
  return enqueue(id, () =>
    invoke("recovery_write", { id, data: JSON.stringify(entry) }).catch((e) => {
      if (String(e).includes("recovery:too_large")) {
        stored.delete(id);
        tooLarge(tab.name);
      }
    }),
  );
}

function drop(id: string) {
  clearTimeout(timers.get(id)?.timer);
  timers.delete(id);
  if (!stored.delete(id)) return queues.get(id) ?? Promise.resolve();
  return enqueue(id, () => invoke("recovery_remove", { id }));
}

/** Writes every pending entry now (tests; a window about to be hidden). */
export async function flushRecovery() {
  for (const id of [...timers.keys()]) write(id);
  await Promise.all([...queues.values()]);
}

recoveryHooks.changed = (id, dirty) => {
  if (!started) return;
  if (dirty) schedule(id);
  else void drop(id);
};
recoveryHooks.closed = (id) => void drop(id);
recoveryHooks.clear = async () => {
  for (const { timer } of timers.values()) clearTimeout(timer);
  timers.clear();
  stored.clear();
  await Promise.all([...queues.values()]);
  await invoke("recovery_clear");
};

/**
 * At the window's start, after its session is back: brings back what an unexpected quit left and
 * starts keeping unsaved content from here on.
 */
export async function restoreRecovery() {
  const raw = await invoke<string[]>("recovery_list").catch(() => [] as string[]);
  started = true;
  const entries = raw.map(parseEntry).filter((e): e is RecoveryEntry => !!e);
  // A broken entry can't be brought back; its file goes with the others below.
  const old = new Set(raw.map((r) => (parseEntry(r)?.id ?? null)).filter((x): x is string => !!x));
  const back: string[] = [];
  for (const e of entries) {
    const id = await restoreRecovered(e).catch(() => null);
    if (id) {
      back.push(id);
      if (id === e.id) old.delete(id);
    }
  }
  // Entries now held by another tab (or by none) go once the restored ones are written.
  await Promise.all(back.map((id) => write(id)));
  await Promise.all([...old].map((id) => (stored.add(id), drop(id))));
  if (back.length) ui.toast(t("app.recovery.restored", { n: back.length }));
  // Tabs that turned dirty before this point (none normally) are kept as well.
  for (const tab of app.tabs) if (keepsRecovery(tab) && !stored.has(tab.id)) schedule(tab.id);
  return back.length;
}
