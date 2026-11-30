/**
 * Find All References (#185): the results on screen and moving through them. Filled by the local
 * language server (lspExtension.ts) or, for a Code Together guest, by the host (lspGuest.svelte.ts).
 */
import { groupRefs, previewsFrom, stepRef, type Preview, type RefGroup, type RefItem, type RefLoc } from "./referencesData";

export interface RefResults {
  symbol: string;
  groups: RefGroup[];
  /** References the server found (more than are shown when it found over `MAX_REFS`). */
  total: number;
  /** Guest: references in files the host doesn't share. */
  hidden: number;
  /** Opens a reference in the editor; `focus`: the editor gets the keyboard. */
  open: (item: RefItem, focus: boolean) => Promise<void>;
  /** How a file is named in the list: relative to the project where it can be. */
  label: (path: string) => string;
}

export interface RefPos {
  group: number;
  item: number;
}

export const refs = $state({
  results: null as RefResults | null,
  /** A lookup that hasn't answered yet: its symbol, for the dock. */
  loading: null as { id: number; symbol: string } | null,
  /** The selected row's reference, or the one last opened (next/previous go on from it). */
  current: null as RefPos | null,
  /** Selected row in the list when it's a file header. */
  fileRow: null as number | null,
  collapsed: {} as Record<string, boolean>,
  /** Bumped when new results should come into view (the app shows and focuses the dock). */
  reveal: 0,
  /** Bumped when a lookup takes a while: the dock shows that it's running. */
  slow: 0,
});

/** A lookup taking longer than this shows its progress in the dock. */
const SLOW_MS = 400;

let nextLookup = 1;

/** Starts a lookup; an older one still running is forgotten. */
export function beginLookup(symbol: string): number {
  const id = nextLookup++;
  refs.loading = { id, symbol };
  setTimeout(() => {
    if (isLatest(id)) refs.slow++;
  }, SLOW_MS);
  return id;
}

export const isLatest = (id: number) => refs.loading?.id === id;

/** Ends a lookup. Null: it found nothing or failed, the last results stay. */
export function finishLookup(id: number, results: RefResults | null) {
  if (!isLatest(id)) return false;
  refs.loading = null;
  if (!results) return true;
  refs.results = results;
  refs.collapsed = {};
  refs.current = null;
  refs.fileRow = results.groups.length ? 0 : null;
  refs.reveal++;
  return true;
}

export function clearReferences() {
  refs.results = null;
  refs.loading = null;
  refs.current = null;
  refs.fileRow = null;
  refs.collapsed = {};
}

/**
 * Builds the results of a lookup: reads the files that have references (open tabs come from the
 * editor, others from disk, a few at a time) and groups them with their previews.
 */
export async function buildResults(
  locs: RefLoc[],
  current: string | null,
  read: (path: string) => Promise<string | null>,
  parts: Omit<RefResults, "groups" | "total">,
  limit = 8,
): Promise<RefResults> {
  const paths = [...new Set(locs.map((l) => l.path))];
  const texts = new Map<string, string | null>();
  let next = 0;
  const worker = async () => {
    while (next < paths.length) {
      const p = paths[next++];
      texts.set(p, await read(p).catch(() => null));
    }
  };
  await Promise.all(Array.from({ length: Math.min(limit, paths.length) }, worker));
  const previews = previewsFrom(locs, (p) => texts.get(p));
  const { groups, total } = groupRefs(locs, current, (l) => previews.get(l) ?? null);
  return { ...parts, groups, total };
}

/** Results whose previews came with them (from the Code Together host). */
export function resultsWith(locs: (RefLoc & { preview: Preview | null })[], current: string | null, parts: Omit<RefResults, "groups" | "total">): RefResults {
  const { groups, total } = groupRefs(locs, current, (l) => (l as RefLoc & { preview: Preview | null }).preview);
  return { ...parts, groups, total };
}

export const itemAt = (p: RefPos | null): RefItem | null => (p && refs.results?.groups[p.group]?.items[p.item]) ?? null;

/** Opens a reference and remembers it as the current one. */
export async function openRef(p: RefPos, focus = true) {
  const r = refs.results;
  const item = itemAt(p);
  if (!r || !item) return;
  refs.current = p;
  refs.fileRow = null;
  await r.open(item, focus);
}

/** Next/previous reference (F4 / Shift+F4), across files, wrapping around. */
export function stepReference(step: 1 | -1) {
  const r = refs.results;
  if (!r) return false;
  const p = stepRef(r.groups, refs.current, step);
  if (!p) return false;
  // A collapsed file opens to show where the step went.
  delete refs.collapsed[r.groups[p.group].path];
  void openRef(p, true);
  return true;
}
