/** Code Together, guest side of language intelligence: the host's server, shown like a local one. */
import type { Extension } from "@codemirror/state";
import { EditorView, ViewPlugin, hoverTooltip, type ViewUpdate } from "@codemirror/view";
import { autocompletion, type CompletionContext, type CompletionResult } from "@codemirror/autocomplete";
import { setDiagnostics, type Action, type Diagnostic } from "@codemirror/lint";
import { collab } from "./collab.svelte";
import { blockedByCapability, guestCan } from "./guard";
import { call, isObj, rpcErrorText, subscribe } from "./rpc.svelte";
import { REMOTE, openRemote, sharedText } from "./share.svelte";
import { isDocEntry, parseWireRefs, stampOf, textHash, type LspDocEntry, type LspDocsPayload, type TextStamp, type WireEdit, type WireFix, type WireItem } from "./lspProtocol";
import { beginLookup, finishLookup, isLatest, resultsWith } from "../code/references.svelte";
import type { LspTarget } from "./lspHost.svelte";
import { applyItem, completionOptions, lspTheme, quickFixAtCursor, renderDoc, severityName, toOffset, toPos } from "../code/lspExtension";
import { remoteLsp } from "../code/remoteLsp";
import * as ed from "../editor";
import { viewActionSupport, viewActions } from "../editorActions";
import { ui } from "../ui.svelte";
import { t } from "../i18n/index.svelte";

declare module "./rpc.svelte" {
  interface RpcTopics {
    "lsp.docs": LspDocsPayload;
  }
}

const errorText = (code: string) =>
  code === "stale" ? t("code.lsp.guestStale") : code === "no_server" ? t("code.lsp.guestNoServer") : code === "host_path" ? t("code.lsp.guestHostPath") : code === "not_open" || code === "unavailable" ? t("ai.collab.fileUnavailable") : rpcErrorText(code);

const entries = new Map<string, LspDocEntry>();
const refreshers = new Set<() => void>();

/** The doc's text if it is exactly what the entry was computed for. */
function matches(rel: string, view: EditorView, e: { hash: string; len: number }) {
  const y = sharedText(rel);
  const len = y ? y.length : view.state.doc.length;
  return len === e.len && textHash(y ? y.toString() : view.state.doc.toString()) === e.hash;
}

/** The guest's text right now, as the host will compare it. */
const stamp = (rel: string, view: EditorView): TextStamp => stampOf(sharedText(rel)?.toString() ?? view.state.doc.toString());

/** Applies edits computed for `base`, through the editor and so the shared text and its undo. */
function applyEdits(rel: string, view: EditorView, base: TextStamp, edits: WireEdit[], userEvent: string) {
  if (!guestCan("edit")) return void blockedByCapability("edit");
  if (!matches(rel, view, base)) return ui.toast(t("code.lsp.guestStale"), "error");
  if (!edits.length) return;
  const doc = view.state.doc;
  view.dispatch({ changes: edits.map((e) => ({ from: toOffset(doc, e.range.start), to: toOffset(doc, e.range.end), insert: e.newText })), userEvent });
}

export function toDiagnostics(view: EditorView, e: Pick<LspDocEntry, "diagnostics" | "truncated">, rel = "", base?: TextStamp, fixes?: WireFix[][]): Diagnostic[] {
  const doc = view.state.doc;
  const out: Diagnostic[] = e.diagnostics.map((d, i) => {
    const from = toOffset(doc, d.range.start);
    let to = toOffset(doc, d.range.end);
    if (from === to) to = Math.min(doc.length, from + 1);
    const actions: Action[] = base ? (fixes?.[i] ?? []).map((f) => ({ name: f.title, apply: (v: EditorView) => applyEdits(rel, v, base, f.edits, "input.quickfix") })) : [];
    return { from, to: Math.max(from, to), severity: severityName(d.severity), message: d.message, source: d.source, ...(actions.length ? { actions } : {}) };
  });
  if (e.truncated) out.push({ from: 0, to: Math.min(1, doc.length), severity: "info", message: t("code.lsp.guestTruncated", { n: String(e.truncated) }) });
  return out;
}

/** Said once per document and reason, not on every update. */
const told = new Set<string>();
function tellUnavailable(rel: string, why: "no_server" | "limit") {
  const key = `${why}:${rel}`;
  if (told.has(key)) return;
  told.add(key);
  ui.toast(t(why === "limit" ? "code.lsp.guestLimit" : "code.lsp.guestNoServer"));
}

function guestPlugin(rel: string) {
  return ViewPlugin.fromClass(
    class {
      /** Revision on screen; 0: nothing from the host. */
      shown = 0;
      gone = false;
      timer: ReturnType<typeof setTimeout> | undefined;
      refresh = () => this.schedule();
      constructor(readonly view: EditorView) {
        refreshers.add(this.refresh);
        this.schedule();
      }
      /** Outside the update cycle, and after the Yjs binding took the change. */
      schedule() {
        clearTimeout(this.timer);
        this.timer = setTimeout(() => this.sync(), 0);
      }
      sync() {
        const e = entries.get(rel);
        if (!e) {
          if (this.shown) this.view.dispatch(setDiagnostics(this.view.state, []));
          this.shown = 0;
          return;
        }
        if (e.unavailable) {
          if (this.shown) this.view.dispatch(setDiagnostics(this.view.state, []));
          this.shown = e.rev;
          tellUnavailable(rel, e.unavailable);
          return;
        }
        told.delete(`no_server:${rel}`);
        told.delete(`limit:${rel}`);
        // For another version of the text its positions would be wrong: keep what's shown (it
        // moves along with edits) until the entry for this text arrives.
        if (e.rev === this.shown || !matches(rel, this.view, e)) return;
        this.shown = e.rev;
        this.view.dispatch(setDiagnostics(this.view.state, toDiagnostics(this.view, e)));
        void this.addFixes(e);
      }
      /** Like on the host: the marks come right away, their quick fixes when they arrive. */
      async addFixes(e: LspDocEntry) {
        if (!e.diagnostics.length || !e.features.codeActions || !guestCan("edit")) return;
        const docAt = this.view.state.doc;
        const r = await call("lsp.fixes", { path: rel, rev: e.rev }, { timeoutMs: 8000 });
        if (!r.ok || !r.value || !isFixes(r.value.fixes) || this.shown !== e.rev || this.gone || this.view.state.doc !== docAt) return;
        const { base, fixes } = r.value;
        if (!fixes.some((f) => f.length)) return;
        this.view.dispatch(setDiagnostics(this.view.state, toDiagnostics(this.view, e, rel, base, fixes)));
      }
      update(u: ViewUpdate) {
        if (u.docChanged) this.schedule();
      }
      destroy() {
        this.gone = true;
        clearTimeout(this.timer);
        refreshers.delete(this.refresh);
      }
    },
  );
}

const isEdit = (e: any): e is WireEdit => typeof e?.newText === "string" && Number.isSafeInteger(e?.range?.start?.line) && Number.isSafeInteger(e?.range?.start?.character) && Number.isSafeInteger(e?.range?.end?.line) && Number.isSafeInteger(e?.range?.end?.character);
const isFixes = (v: unknown): v is WireFix[][] => Array.isArray(v) && v.every((l) => Array.isArray(l) && l.every((f) => typeof f?.title === "string" && Array.isArray(f.edits) && f.edits.every(isEdit)));

function completionSource(rel: string) {
  return async (ctx: CompletionContext): Promise<CompletionResult | null> => {
    // Nothing could be inserted without `edit`.
    if (!guestCan("edit") || entries.get(rel)?.unavailable) return null;
    const word = ctx.matchBefore(/[\w$]*/);
    const triggers = entries.get(rel)?.features.triggers ?? [".", ":", ">"];
    const charBefore = ctx.state.sliceDoc(ctx.pos - 1, ctx.pos);
    const triggered = triggers.includes(charBefore);
    if (!ctx.explicit && !triggered && (!word || word.from === word.to)) return null;
    const cancel = new AbortController();
    ctx.addEventListener("abort", () => cancel.abort(), { onDocChange: true });
    const at = stampOf(sharedText(rel)?.toString() ?? ctx.state.doc.toString());
    const r = await call(
      "lsp.completion",
      { path: rel, at, pos: toPos(ctx.state.doc, ctx.pos), explicit: ctx.explicit, ...(triggered && word?.from === word?.to ? { trigger: charBefore } : {}) },
      { signal: cancel.signal, timeoutMs: 8000 },
    );
    if (ctx.aborted || !r.ok || !Array.isArray(r.value?.items)) return null;
    const { list, total, incomplete, items } = r.value;
    for (const item of items) if (item.additionalTextEdits) item.editsBase = at;
    const options = completionOptions(items, total, async (item) => {
      if (item.documentation || !entries.get(rel)?.features.resolve) return item;
      const now = stampOf(sharedText(rel)?.toString() ?? ctx.view?.state.doc.toString() ?? "");
      const full = await call("lsp.resolve", { path: rel, list, id: item.id, at: now }, { timeoutMs: 5000 });
      if (!full.ok || !full.value) return item;
      const { base, additionalTextEdits, ...info } = full.value;
      if (base && additionalTextEdits?.every(isEdit)) Object.assign(item, { additionalTextEdits, editsBase: base });
      return { ...item, ...info };
    });
    options.forEach((o, i) => (o.apply = (view, _c, from, to) => void applyGuestItem(rel, list, view, items[i], from, to, ctx.pos)));
    return { from: word ? word.from : ctx.pos, options, validFor: incomplete ? undefined : /^[\w$]*$/, filter: true };
  };
}

/**
 * Inserts a completion. Its extra edits (an import, usually) are only valid for the text they were
 * computed on: if that moved on they're asked for again, and left out if that doesn't work.
 */
async function applyGuestItem(rel: string, list: number, view: EditorView, item: WireItem, from: number, to: number, requestPos: number) {
  if (item.additionalTextEdits?.length && item.editsBase && !matches(rel, view, item.editsBase)) {
    const doc = view.state.doc;
    const r = await call("lsp.resolve", { path: rel, list, id: item.id, at: stamp(rel, view) }, { timeoutMs: 3000 });
    if (view.state.doc !== doc) return ui.toast(t("code.lsp.guestStale"), "error");
    if (r.ok && r.value?.base && r.value.additionalTextEdits?.every(isEdit) && matches(rel, view, r.value.base)) {
      item.additionalTextEdits = r.value.additionalTextEdits;
      item.editsBase = r.value.base;
    } else {
      delete item.additionalTextEdits;
      ui.toast(t("code.lsp.guestStale"), "error");
    }
  }
  applyItem(view, item, from, to, requestPos);
}

/**
 * Opens a shared file at a position. `to`: the end of a range to select on that line (a reference),
 * and whether the editor takes the focus. A file that isn't open yet gets it once the host sent it.
 */
async function gotoRemote(rel: string, line: number, character: number, to?: { endLine: number; endCh: number; focus: boolean }) {
  const wasOpen = !!sharedText(rel);
  // A range over several lines is shown up to the end of its first one.
  const end = to ? (to.endLine > line ? Number.MAX_SAFE_INTEGER : Math.max(character, to.endCh)) : character;
  await openRemote(rel, line + 1, [character, end]);
  if (!wasOpen || to?.focus === false) return;
  ed.getView()?.focus();
}

/** The guest's lookup still running: a new one cancels it on the host too. */
let refsLookup: AbortController | null = null;

/** Find All References through the host's server; files the host doesn't share are only counted. */
async function findReferences(rel: string, view: EditorView) {
  if (entries.get(rel)?.features.references === false) return ui.toast(t("code.lsp.refsUnsupported"));
  const pos = view.state.selection.main.head;
  const word = view.state.wordAt(pos);
  const symbol = word ? view.state.sliceDoc(word.from, word.to) : "";
  refsLookup?.abort();
  const ctl = (refsLookup = new AbortController());
  const id = beginLookup(symbol);
  const r = await call("lsp.references", { path: rel, at: stamp(rel, view), pos: toPos(view.state.doc, pos) }, { timeoutMs: REFERENCES_MS, signal: ctl.signal });
  if (refsLookup === ctl) refsLookup = null;
  if (!isLatest(id)) return;
  if (!r.ok) {
    finishLookup(id, null);
    if (r.error.code === "cancelled") return;
    return ui.toast(r.error.code === "unsupported" ? t("code.lsp.refsUnsupported") : errorText(r.error.code), "error");
  }
  const got = parseWireRefs(r.value);
  if (!got) {
    finishLookup(id, null);
    return ui.toast(t("code.lsp.refsFailed"), "error");
  }
  if (!got.refs.length) {
    finishLookup(id, null);
    return ui.toast(got.hidden ? t("code.refs.hidden", { n: String(got.hidden) }) : (symbol ? t("code.lsp.refsNone", { name: symbol }) : t("code.lsp.gotoNone")));
  }
  const locs = got.refs.map((x) => ({ path: REMOTE + x.path, line: x.range.start.line, character: x.range.start.character, endLine: x.range.end.line, endCharacter: x.range.end.character, preview: x.preview }));
  const results = resultsWith(locs, REMOTE + rel, {
    symbol,
    hidden: got.hidden,
    open: (item, focus) => gotoRemote(item.path.slice(REMOTE.length), item.line, item.character, { endLine: item.endLine, endCh: item.endCharacter, focus }),
    label: (p) => p.slice(REMOTE.length),
  });
  finishLookup(id, { ...results, total: Math.max(results.total, got.total) });
}

/** As long as the host's own lookup may take, and a little more. */
const REFERENCES_MS = 65_000;

async function gotoDefinition(rel: string, view: EditorView, pos = view.state.selection.main.head) {
  const r = await call("lsp.definition", { path: rel, at: stamp(rel, view), pos: toPos(view.state.doc, pos) });
  if (!r.ok) return ui.toast(errorText(r.error.code), "error");
  const target: LspTarget | null = r.value;
  if (!target) return;
  if ("outside" in target) return ui.toast(t("code.lsp.guestOutside", { name: String(target.outside) }));
  if (typeof target.path === "string") await gotoRemote(target.path, target.line, target.character);
}

async function format(rel: string, view: EditorView) {
  if (blockedByCapability("edit")) return;
  const r = await call("lsp.format", { path: rel, at: stamp(rel, view) });
  if (!r.ok) return r.error.code === "unsupported" ? undefined : ui.toast(errorText(r.error.code), "error");
  if (Array.isArray(r.value?.edits) && r.value.edits.every(isEdit)) applyEdits(rel, view, r.value.base, r.value.edits, "input.format");
}

export function guestLspExtension(rel: string): Extension {
  const hover = hoverTooltip(async (view, pos) => {
    if (entries.get(rel)?.features.hover === false) return null;
    const r = await call("lsp.hover", { path: rel, at: stamp(rel, view), pos: toPos(view.state.doc, pos) }, { timeoutMs: 6000 });
    if (!r.ok || !r.value) return null;
    const el = renderDoc(r.value.contents);
    if (!el) return null;
    const range = r.value.range;
    return {
      pos: range ? toOffset(view.state.doc, range.start) : pos,
      end: range ? toOffset(view.state.doc, range.end) : pos,
      above: true,
      create: () => ({ dom: el }),
    };
  }, { hoverTime: 350 });

  return [
    guestPlugin(rel),
    autocompletion({ override: [completionSource(rel)], icons: true, activateOnTypingDelay: 60 }),
    hover,
    viewActions.of({
      "lsp.gotoDefinition": (v) => (void gotoDefinition(rel, v), true),
      "lsp.findReferences": (v) => (void findReferences(rel, v), true),
      "lsp.format": (v) => (void format(rel, v), true),
      "lsp.quickFix": quickFixAtCursor,
    }),
    viewActionSupport.of({ "lsp.findReferences": () => entries.get(rel)?.features.references !== false }),
    EditorView.domEventHandlers({
      mousedown(e, view) {
        if (!(e.ctrlKey || e.metaKey) || e.button !== 0) return false;
        const pos = view.posAtCoords({ x: e.clientX, y: e.clientY });
        if (pos === null) return false;
        e.preventDefault();
        void gotoDefinition(rel, view, pos);
        return true;
      },
    }),
    lspTheme,
  ];
}

remoteLsp.extension = guestLspExtension;
remoteLsp.openAt = (path, line, col) => gotoRemote(path.slice(REMOTE.length), line - 1, col - 1);
remoteLsp.symbols = async (query) => {
  if (collab.role !== "guest") return null;
  const r = await call("lsp.symbols", { query }, { timeoutMs: 6000 });
  if (!r.ok || !Array.isArray(r.value)) return [];
  return r.value.filter((s) => typeof s?.path === "string" && typeof s.name === "string").map((s) => ({ ...s, path: REMOTE + s.path }));
};

/** Applies a message of the `lsp.docs` topic. Anything malformed is ignored. */
export function applyDocs(payload: unknown) {
  if (payload === null) {
    entries.clear();
    told.clear();
  } else if (isObj(payload) && isObj(payload.docs)) {
    if (payload.full === true) entries.clear();
    for (const [rel, e] of Object.entries(payload.docs)) {
      if (e === null) entries.delete(rel);
      else if (isDocEntry(e)) entries.set(rel, e);
    }
  } else return;
  for (const r of refreshers) r();
}

subscribe("lsp.docs", applyDocs);

export const guestEntry = (rel: string) => entries.get(rel) ?? null;

if (import.meta.hot) import.meta.hot.accept(() => location.reload());
