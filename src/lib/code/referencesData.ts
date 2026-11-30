/**
 * Find All References (#185): what a server answered, grouped by file with a one-line preview.
 * Pure functions (no app imports), shared by the local editor, the Code Together host and guest.
 */

/** One reference. Lines and characters are 0-based UTF-16 offsets, as in LSP. */
export interface RefLoc {
  path: string;
  line: number;
  character: number;
  endLine: number;
  endCharacter: number;
}

/** The line of a reference as shown: `text[from, to)` is the reference itself. */
export interface Preview {
  text: string;
  from: number;
  to: number;
}

export interface RefItem extends RefLoc {
  preview: Preview | null;
}

export interface RefGroup {
  path: string;
  items: RefItem[];
}

/** References shown at most; a symbol used more often says how many were left out. */
export const MAX_REFS = 5000;
/** Longest preview; longer lines are cut around the reference. */
export const PREVIEW_MAX = 200;
/** Context kept before a reference in a cut line. */
const LEAD = 60;

const isCoord = (n: unknown): n is number => Number.isSafeInteger(n) && (n as number) >= 0;
const isPos = (p: any) => isCoord(p?.line) && isCoord(p?.character);

/**
 * The places in a `Location[]` (or `LocationLink[]`) answer, once each. `toPath` turns a URI into the
 * real file (a private copy's path never reaches the user); one it can't read is skipped.
 */
export function refLocations(res: unknown, toPath: (uri: string) => string): RefLoc[] {
  const out: RefLoc[] = [];
  const seen = new Set<string>();
  for (const loc of (Array.isArray(res) ? res : res ? [res] : []) as any[]) {
    const uri = loc?.targetUri ?? loc?.uri;
    const range = loc?.targetSelectionRange ?? loc?.targetRange ?? loc?.range;
    if (typeof uri !== "string" || !isPos(range?.start)) continue;
    let path: string;
    try {
      path = toPath(uri);
    } catch {
      continue;
    }
    const { start } = range;
    // An end before the start, or none, marks the start alone.
    const end = isPos(range.end) && (range.end.line > start.line || (range.end.line === start.line && range.end.character >= start.character)) ? range.end : start;
    const key = `${path}\0${start.line}\0${start.character}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ path, line: start.line, character: start.character, endLine: end.line, endCharacter: end.character });
  }
  return out;
}

/** The given lines of a text (0-based), without line endings. Scans only as far as needed. */
export function linesOf(text: string, wanted: Iterable<number>): Map<number, string> {
  const want = [...new Set(wanted)].filter(isCoord).sort((a, b) => a - b);
  const out = new Map<number, string>();
  let line = 0, pos = 0, i = 0;
  while (i < want.length && pos <= text.length) {
    let end = text.indexOf("\n", pos);
    if (end < 0) end = text.length;
    if (line === want[i]) {
      out.set(line, text.slice(pos, end > pos && text[end - 1] === "\r" ? end - 1 : end));
      i++;
    }
    if (end >= text.length) break;
    pos = end + 1;
    line++;
  }
  return out;
}

/**
 * How a line shows a reference from `start` to `end` (characters; an end past the line, as for a
 * range over several lines, ends with the line). Indentation goes; a long line is cut around it.
 */
export function previewOf(lineText: string, start: number, end: number): Preview {
  const line = lineText.endsWith("\r") ? lineText.slice(0, -1) : lineText;
  const s = Math.min(Math.max(0, start), line.length);
  const e = Math.min(Math.max(s, end), line.length);
  const lead = Math.min(line.length - line.trimStart().length, s);
  const trail = line.trimEnd().length;
  let from = lead, to = Math.max(trail, e);
  if (to - from > PREVIEW_MAX) {
    from = Math.max(lead, s - LEAD);
    to = Math.min(line.length, from + PREVIEW_MAX);
  }
  // Never start or end inside a surrogate pair.
  if (from > 0 && from < line.length && isLow(line.charCodeAt(from))) from--;
  if (to < line.length && isLow(line.charCodeAt(to))) to++;
  const pre = from > lead ? "…" : "";
  const post = to < trail ? "…" : "";
  const text = pre + line.slice(from, to) + post;
  const at = (n: number) => Math.min(Math.max(0, n - from), to - from) + pre.length;
  return { text, from: at(s), to: at(e) };
}

const isLow = (c: number) => c >= 0xdc00 && c <= 0xdfff;

/** A preview from a peer, or null if it isn't one. */
export function parsePreview(v: any): Preview | null {
  if (typeof v?.text !== "string" || v.text.length > PREVIEW_MAX + 2) return null;
  if (!isCoord(v.from) || !isCoord(v.to) || v.from > v.to || v.to > v.text.length) return null;
  return { text: v.text, from: v.from, to: v.to };
}

/** Orders references: the file asked from first, then by path, line and column. */
export function sortRefs(locs: RefLoc[], current: string | null): RefLoc[] {
  return [...locs].sort((a, b) => {
    if (a.path !== b.path) {
      if (a.path === current) return -1;
      if (b.path === current) return 1;
      return a.path < b.path ? -1 : 1;
    }
    return a.line - b.line || a.character - b.character;
  });
}

/**
 * References grouped by file, in order, with their previews (`preview` gives the line of one, or
 * null if it can't be read). At most `max` are kept; `total` is how many there were.
 */
export function groupRefs(locs: RefLoc[], current: string | null, preview: (loc: RefLoc) => Preview | null, max = MAX_REFS): { groups: RefGroup[]; total: number } {
  const sorted = sortRefs(locs, current).slice(0, max);
  const groups: RefGroup[] = [];
  for (const loc of sorted) {
    const last = groups[groups.length - 1];
    const item: RefItem = { ...loc, preview: preview(loc) };
    if (last?.path === loc.path) last.items.push(item);
    else groups.push({ path: loc.path, items: [item] });
  }
  return { groups, total: locs.length };
}

/** The preview of each reference from the text of its file (null: not readable). */
export function previewsFrom(locs: RefLoc[], textOf: (path: string) => string | null | undefined): Map<RefLoc, Preview | null> {
  const byPath = new Map<string, RefLoc[]>();
  for (const l of locs) (byPath.get(l.path) ?? byPath.set(l.path, []).get(l.path)!).push(l);
  const out = new Map<RefLoc, Preview | null>();
  for (const [path, list] of byPath) {
    const text = textOf(path);
    const lines = typeof text === "string" ? linesOf(text, list.map((l) => l.line)) : null;
    for (const l of list) {
      const line = lines?.get(l.line);
      out.set(l, line === undefined ? null : previewOf(line, l.character, l.endLine > l.line ? line.length : l.endCharacter));
    }
  }
  return out;
}

/** Rows of the result list: files and the references of the expanded ones. */
export type RefRow = { kind: "file"; group: number } | { kind: "ref"; group: number; item: number };

export function refRows(groups: RefGroup[], collapsed: (path: string) => boolean): RefRow[] {
  const rows: RefRow[] = [];
  groups.forEach((g, gi) => {
    rows.push({ kind: "file", group: gi });
    if (!collapsed(g.path)) g.items.forEach((_, ii) => rows.push({ kind: "ref", group: gi, item: ii }));
  });
  return rows;
}

/** The reference `step` places after (or before) `from` in reading order, wrapping around. */
export function stepRef(groups: RefGroup[], from: { group: number; item: number } | null, step: 1 | -1): { group: number; item: number } | null {
  const flat: { group: number; item: number }[] = [];
  groups.forEach((g, gi) => g.items.forEach((_, ii) => flat.push({ group: gi, item: ii })));
  if (!flat.length) return null;
  const at = from ? flat.findIndex((r) => r.group === from.group && r.item === from.item) : -1;
  if (at < 0) return step === 1 ? flat[0] : flat[flat.length - 1];
  return flat[(at + step + flat.length) % flat.length];
}
