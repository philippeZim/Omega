/**
 * Local file history (#171). The backend (history.rs) keeps the previous content of a local file
 * whenever Omega overwrites it, at most every few minutes for plain saves. Before a change the user
 * may want to undo as a whole (replace in files, rename, restore …) `keepVersion` keeps one at once.
 * The versions are shown on demand: "Local History…" on a tab, a file in the tree, or the palette.
 */
import { invoke } from "@tauri-apps/api/core";
import { onGlobalChange } from "./windowStorage";

export interface Version {
  /** `<unix ms>-<reason>` */
  id: string;
  /** Unix milliseconds. */
  time: number;
  /** "save", "replace", "rename", "restore" or "agent". */
  reason: string;
  size: number;
}

export type KeepReason = "replace" | "rename" | "restore" | "agent";

const KEY = "localHistory";

export const historySettings = $state({ enabled: localStorage.getItem(KEY) !== "false" });

/** The file whose history is open (HistoryView.svelte), or null. */
export const historyView = $state({ file: null as string | null });

/** Only local files have a history: not SSH remote files, not Code Together guest files. */
export const hasHistory = (path: string | null | undefined): path is string =>
  !!path && !path.startsWith("collab:") && !path.startsWith("ssh://");

export function openHistory(path: string | null | undefined) {
  if (hasHistory(path)) historyView.file = path;
}

export function setLocalHistory(on: boolean) {
  historySettings.enabled = on;
  localStorage.setItem(KEY, String(on));
  invoke("history_set_enabled", { on }).catch(() => {});
}

onGlobalChange(KEY, (v) => {
  if ((v !== "false") !== historySettings.enabled) setLocalHistory(v !== "false");
});

/** Tells the backend the stored choice; called once at startup. */
export function initLocalHistory() {
  invoke("history_set_enabled", { on: historySettings.enabled }).catch(() => {});
}

/**
 * Keeps the current content of `path` as a version before a change: `content` if given (an open
 * tab's text, maybe not saved yet), else what is on disk. Never throws: the change goes ahead anyway.
 */
export async function keepVersion(path: string, reason: KeepReason, content?: string): Promise<void> {
  if (!hasHistory(path) || !historySettings.enabled) return;
  await invoke("history_keep", { path, reason, content: content ?? null }).catch(() => {});
}

export const listVersions = (path: string) => invoke<Version[]>("history_list", { path });
export const readVersion = (path: string, id: string) => invoke<string>("history_read", { path, id });

/** Day key for grouping ("today", "yesterday" or a local date) and the time of day. */
export function dayOf(time: number, now = Date.now()): "today" | "yesterday" | string {
  const d = new Date(time);
  const day = (x: Date) => `${x.getFullYear()}-${x.getMonth()}-${x.getDate()}`;
  const today = new Date(now);
  const yesterday = new Date(now);
  yesterday.setDate(today.getDate() - 1);
  if (day(d) === day(today)) return "today";
  if (day(d) === day(yesterday)) return "yesterday";
  return d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short", year: d.getFullYear() === today.getFullYear() ? undefined : "numeric" });
}

/** Versions grouped by day, newest first (the backend's order). */
export function groupByDay(versions: Version[], now = Date.now()): { day: string; versions: Version[] }[] {
  const out: { day: string; versions: Version[] }[] = [];
  for (const v of versions) {
    const day = dayOf(v.time, now);
    if (out.at(-1)?.day === day) out.at(-1)!.versions.push(v);
    else out.push({ day, versions: [v] });
  }
  return out;
}
