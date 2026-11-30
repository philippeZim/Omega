/**
 * Rename Symbol (#186): what a server answered and what it means for each file. Pure functions (no
 * app imports): reading `prepareRename`, splitting a WorkspaceEdit by file, applying text edits
 * strictly, and the lines the preview shows.
 */

export interface Pos {
  line: number;
  character: number;
}
export interface Range {
  start: Pos;
  end: Pos;
}
export interface TextEdit {
  range: Range;
  newText: string;
}

const isCoord = (n: unknown): n is number => Number.isSafeInteger(n) && (n as number) >= 0;
const isPos = (p: any): p is Pos => isCoord(p?.line) && isCoord(p?.character);
const isRange = (r: any): r is Range => isPos(r?.start) && isPos(r?.end) && !before(r.end, r.start);
const before = (a: Pos, b: Pos) => a.line < b.line || (a.line === b.line && a.character < b.character);

/**
 * What `textDocument/prepareRename` said: the range to rename with the name to start from, "default"
 * (the server leaves it to the client: the word at the cursor), or null (nothing to rename here).
 */
export function parsePrepare(res: any): { range: Range; placeholder?: string } | "default" | null {
  if (!res) return null;
  if (res.defaultBehavior === true) return "default";
  if (isRange(res)) return { range: res };
  if (isRange(res.range)) return { range: res.range, ...(typeof res.placeholder === "string" ? { placeholder: res.placeholder } : {}) };
  return null;
}

/** A new name worth asking the server about: not empty, one line. */
export const validName = (name: string, old: string) => name.trim() !== "" && !/[\r\n]/.test(name) && name !== old;

/** Why a WorkspaceEdit can't be applied. */
export type EditProblem = "resource_ops" | "bad_edit" | "not_file";

/**
 * The text edits of a WorkspaceEdit by file (`toPath` turns a URI into a path, throwing for one that
 * isn't a local file). Creating, renaming or deleting files isn't supported: Omega doesn't announce it.
 */
export function editsByFile(edit: any, toPath: (uri: string) => string): Map<string, TextEdit[]> | EditProblem {
  const out = new Map<string, TextEdit[]>();
  const add = (uri: unknown, edits: unknown): EditProblem | null => {
    if (typeof uri !== "string" || !Array.isArray(edits)) return "bad_edit";
    let path: string;
    try {
      path = toPath(uri);
    } catch {
      return "not_file";
    }
    const list = out.get(path) ?? [];
    for (const e of edits) {
      // An AnnotatedTextEdit is a TextEdit with an annotation id.
      if (!isRange(e?.range) || typeof e.newText !== "string") return "bad_edit";
      list.push({ range: e.range, newText: e.newText });
    }
    out.set(path, list);
    return null;
  };
  if (!edit || typeof edit !== "object") return "bad_edit";
  if (Array.isArray(edit.documentChanges)) {
    for (const c of edit.documentChanges) {
      if (c?.kind !== undefined) return "resource_ops";
      const problem = add(c?.textDocument?.uri, c?.edits);
      if (problem) return problem;
    }
  } else if (edit.changes && typeof edit.changes === "object") {
    for (const [uri, edits] of Object.entries(edit.changes)) {
      const problem = add(uri, edits);
      if (problem) return problem;
    }
  } else if (edit.changes !== undefined || edit.documentChanges !== undefined) return "bad_edit";
  for (const [p, list] of out) if (!list.length) out.delete(p);
  return out;
}

/** Offsets of the line starts of a text with "\n" line breaks. */
function lineStarts(text: string): number[] {
  const starts = [0];
  for (let i = text.indexOf("\n"); i >= 0; i = text.indexOf("\n", i + 1)) starts.push(i + 1);
  return starts;
}

/** An edit's place in the text, or null if it's past the end of the text. A column past its line's end is the end. */
function offsetsOf(starts: number[], text: string, r: Range): [number, number] | null {
  const at = (p: Pos) => {
    if (p.line >= starts.length) return p.line === starts.length && p.character === 0 ? text.length : null;
    const end = p.line + 1 < starts.length ? starts[p.line + 1] - 1 : text.length;
    return Math.min(starts[p.line] + p.character, end);
  };
  const from = at(r.start), to = at(r.end);
  return from === null || to === null ? null : [from, to];
}

/** Edits as offsets into `text`, in order; null if one is out of range or two overlap. */
export function editOffsets(text: string, edits: TextEdit[]): { from: number; to: number; insert: string }[] | null {
  const starts = lineStarts(text);
  const out: { from: number; to: number; insert: string }[] = [];
  for (const e of edits) {
    const o = offsetsOf(starts, text, e.range);
    if (!o) return null;
    out.push({ from: o[0], to: o[1], insert: e.newText });
  }
  // Stable: two inserts at one place keep the server's order.
  const sorted = out.map((e, i) => [e, i] as const).sort((a, b) => a[0].from - b[0].from || a[0].to - b[0].to || a[1] - b[1]).map(([e]) => e);
  for (let i = 1; i < sorted.length; i++) if (sorted[i].from < sorted[i - 1].to) return null;
  return sorted;
}

/** The text after the edits, or null if they don't fit it. */
export function applyEdits(text: string, edits: TextEdit[]): string | null {
  const offs = editOffsets(text, edits);
  if (!offs) return null;
  let out = "";
  let pos = 0;
  for (const e of offs) {
    out += text.slice(pos, e.from) + e.insert;
    pos = e.to;
  }
  return out + text.slice(pos);
}

/** One changed line in the preview. Lines are 1-based. */
export interface PreviewLine {
  line: number;
  before: string;
  after: string;
}

/** Longest line shown in the preview. */
const LINE_MAX = 240;
const cut = (s: string) => (s.length > LINE_MAX ? s.slice(0, LINE_MAX - 1) + "…" : s);

/**
 * The lines an edit changes, before and after (at most `max`). Edits that span lines show their first
 * line; indentation stays, so the lines line up.
 */
export function previewLines(pre: string, edits: TextEdit[], max = 200): PreviewLine[] {
  const offs = editOffsets(pre, edits);
  if (!offs) return [];
  const starts = lineStarts(pre);
  const lineAt = (off: number) => {
    let lo = 0, hi = starts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (starts[mid] <= off) lo = mid;
      else hi = mid - 1;
    }
    return lo;
  };
  const byLine = new Map<number, typeof offs>();
  for (const e of offs) {
    const l = lineAt(e.from);
    (byLine.get(l) ?? byLine.set(l, []).get(l)!).push(e);
  }
  const out: PreviewLine[] = [];
  for (const [l, list] of byLine) {
    if (out.length >= max) break;
    const from = starts[l];
    const to = l + 1 < starts.length ? starts[l + 1] - 1 : pre.length;
    const lineText = pre.slice(from, to);
    let after = "", pos = from;
    for (const e of list) {
      after += pre.slice(pos, e.from) + e.insert;
      pos = Math.max(pos, e.to);
    }
    after += pre.slice(pos, Math.max(pos, to));
    out.push({ line: l + 1, before: cut(lineText), after: cut(after.split("\n")[0]) });
  }
  return out;
}
