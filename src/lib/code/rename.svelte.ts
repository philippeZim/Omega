/**
 * Rename Symbol (#186): turning a server's WorkspaceEdit into changes of files, applying them all or
 * none, and undoing them.
 *
 * Where a file's text lives decides how it changes:
 * - an open tab: through its editor, so the change is in its undo history and autosave writes it;
 * - a file a Code Together guest has open but the host hasn't: through the shared text, live for all;
 * - any other file: on disk, keeping its line endings.
 * Before anything is written every file is checked to still be what the server saw. If one changed,
 * nothing is applied; if a write fails halfway, what was written is put back.
 */
import { keepVersion } from "../history.svelte";
import * as ed from "../editor";
import { ui } from "../ui.svelte";
import { t } from "../i18n/index.svelte";
import { fsApi } from "../api";
import { detectEol, fromDisk, toDisk, type Eol } from "../eol";
import { applyEdits, editOffsets, previewLines, type PreviewLine, type TextEdit } from "./renameData";

/** Where a file's text is changed. */
export type FileKind = "open" | "shared" | "disk";

export interface FilePlan {
  path: string;
  kind: FileKind;
  /** The text the edits were computed for ("\n" line breaks) and the text after them. */
  pre: string;
  post: string;
  edits: TextEdit[];
  /** Disk files: the bytes read, to tell whether the file changed, and their line ending. */
  raw?: string;
  eol?: Eol;
}

export interface RenamePlan {
  oldName: string;
  newName: string;
  files: FilePlan[];
  /** Edits in all files. */
  changes: number;
}

/** What the plan needs from the app: open tabs and shared texts (set in state.svelte.ts / share.svelte.ts). */
export const renameHooks = {
  /** The editor document of an open tab for this file, or null; "readonly" for a tab that can't be edited. */
  openDoc: (_path: string): string | "readonly" | null => null,
  /** Host of a Code Together session: the shared text of a file only guests have open. */
  sharedDoc: (_path: string): { text: () => string; replace: (next: string) => void } | null => null,
  /** Tells the language servers that files changed on disk. */
  filesChanged: (_paths: string[]) => {},
};

export type PlanError = { error: "unreadable" | "readonly" | "bad_edit"; path: string };

/** Reads every file of the edit as it is now and computes its new text. */
export async function planRename(byFile: Map<string, TextEdit[]>, oldName: string, newName: string): Promise<RenamePlan | PlanError> {
  const files: FilePlan[] = [];
  let changes = 0;
  for (const [path, edits] of byFile) {
    const doc = renameHooks.openDoc(path);
    if (doc === "readonly") return { error: "readonly", path };
    let f: Omit<FilePlan, "post">;
    if (doc !== null) f = { path, kind: "open", pre: ed.getText(doc), edits };
    else {
      const shared = renameHooks.sharedDoc(path);
      if (shared) f = { path, kind: "shared", pre: shared.text(), edits };
      else {
        const raw = await fsApi.readFile(path).catch(() => null);
        if (raw === null) return { error: "unreadable", path };
        f = { path, kind: "disk", pre: fromDisk(raw), raw, eol: detectEol(raw), edits };
      }
    }
    const post = applyEdits(f.pre, edits);
    if (post === null) return { error: "bad_edit", path };
    if (post === f.pre) continue;
    files.push({ ...f, post });
    changes += edits.length;
  }
  return { oldName, newName, files, changes };
}

/** The current text of a planned file, or null if it can't be read. */
async function currentText(f: FilePlan): Promise<{ text: string; raw?: string } | null> {
  if (f.kind === "open") {
    const doc = renameHooks.openDoc(f.path);
    return typeof doc === "string" && doc !== "readonly" ? { text: ed.getText(doc) } : null;
  }
  if (f.kind === "shared") {
    const s = renameHooks.sharedDoc(f.path);
    return s ? { text: s.text() } : null;
  }
  const raw = await fsApi.readFile(f.path).catch(() => null);
  return raw === null ? null : { text: fromDisk(raw), raw };
}

/** Puts a file's text to `text`, the way its kind is changed. `from` is what it holds now. */
async function setText(f: FilePlan, from: string, text: string) {
  if (f.kind === "open") {
    const doc = renameHooks.openDoc(f.path);
    if (typeof doc !== "string" || doc === "readonly") throw new Error(f.path);
    // The precise edits when going forward, so the editor keeps cursors and folds around them.
    const offs = from === f.pre && text === f.post ? editOffsets(f.pre, f.edits) : null;
    if (offs) ed.applyChanges(doc, { changes: offs });
    else ed.replaceDocText(doc, text);
    return;
  }
  if (f.kind === "shared") {
    const s = renameHooks.sharedDoc(f.path);
    if (!s) throw new Error(f.path);
    s.replace(text);
    return;
  }
  await fsApi.writeFile(f.path, toDisk(text, f.eol));
}

export interface ApplyResult {
  ok: boolean;
  /** A file that isn't what the server saw anymore (nothing was changed), or that couldn't be written. */
  failed?: string;
  reason?: "changed" | "write";
}

/**
 * Applies a plan: all files or none. A file changed since the plan was made stops it before
 * anything is written; a write that fails puts every file written before it back.
 */
export async function applyPlan(plan: RenamePlan): Promise<ApplyResult> {
  for (const f of plan.files) {
    const now = await currentText(f);
    if (!now || now.text !== f.pre || (f.kind === "disk" && now.raw !== f.raw)) return { ok: false, failed: f.path, reason: "changed" };
  }
  // Each file's text before the rename goes into the local history (#171).
  await Promise.all(plan.files.filter((f) => f.kind !== "shared").map((f) => keepVersion(f.path, "rename", f.kind === "open" ? f.pre : undefined)));
  // Disk files first: they're the ones that can fail. Editors and shared texts can't.
  const order = [...plan.files].sort((a, b) => Number(a.kind !== "disk") - Number(b.kind !== "disk"));
  const done: FilePlan[] = [];
  for (const f of order) {
    try {
      await setText(f, f.pre, f.post);
      done.push(f);
    } catch {
      for (const d of done.reverse()) await setText(d, d.post, d.pre).catch(() => {});
      return { ok: false, failed: f.path, reason: "write" };
    }
  }
  renameHooks.filesChanged(plan.files.filter((f) => f.kind === "disk").map((f) => f.path));
  return { ok: true };
}

/**
 * Undoes an applied plan. Only files that still hold the renamed text go back; one changed since
 * is left alone and named in `skipped`.
 */
export async function undoPlan(plan: RenamePlan): Promise<{ restored: number; skipped: string[] }> {
  const skipped: string[] = [];
  let restored = 0;
  for (const f of plan.files) {
    const now = await currentText(f);
    if (!now || now.text !== f.post) {
      skipped.push(f.path);
      continue;
    }
    try {
      await setText(f, f.post, f.pre);
      restored++;
    } catch {
      skipped.push(f.path);
    }
  }
  renameHooks.filesChanged(plan.files.filter((f) => f.kind === "disk" && !skipped.includes(f.path)).map((f) => f.path));
  return { restored, skipped };
}

/** Changed lines of each file for the preview. */
export const planPreview = (plan: RenamePlan): { path: string; kind: FileKind; count: number; lines: PreviewLine[] }[] =>
  plan.files.map((f) => ({ path: f.path, kind: f.kind, count: f.edits.length, lines: previewLines(f.pre, f.edits) }));

/** The preview on screen (RenamePreview.svelte) and the last rename, for Undo. */
export const rename = $state({
  preview: null as { plan: RenamePlan; label: (p: string) => string; resolve: (apply: boolean) => void } | null,
  last: null as RenamePlan | null,
});

/** Undo Rename: the last rename's files go back, unless they changed since. */
export async function undoLastRename() {
  const plan = rename.last;
  if (!plan) return ui.toast(t("code.rename.nothingToUndo"));
  rename.last = null;
  const { restored, skipped } = await undoPlan(plan);
  if (skipped.length) ui.toast(t("code.rename.undoPartly", { n: String(restored), skipped: skipped.map((p) => p.split("/").pop()).join(", ") }), "error");
  else ui.toast(t("code.rename.undone", { name: plan.oldName }));
}

/** Shows the preview; resolves with the user's choice. */
export function askPreview(plan: RenamePlan, label: (p: string) => string): Promise<boolean> {
  rename.preview?.resolve(false);
  return new Promise((resolve) => {
    rename.preview = {
      plan,
      label,
      resolve: (apply) => {
        rename.preview = null;
        resolve(apply);
      },
    };
  });
}
