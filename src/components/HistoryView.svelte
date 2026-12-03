<script lang="ts">
  // Local history of one file (#171): its kept versions on the left, the chosen one compared with the
  // current text on the right. Chunks can be taken back one by one, or the whole version restored.
  import { onMount, onDestroy, tick } from "svelte";
  import { MergeView } from "@codemirror/merge";
  import { EditorView, lineNumbers, keymap } from "@codemirror/view";
  import { EditorState } from "@codemirror/state";
  import { syntaxHighlighting } from "@codemirror/language";
  import { history, historyKeymap, defaultKeymap } from "@codemirror/commands";
  import { DIFF_CONFIG } from "../lib/git/diff.svelte";
  import { historyView, historySettings, listVersions, readVersion, keepVersion, groupByDay, type Version } from "../lib/history.svelte";
  import { ui } from "../lib/ui.svelte";
  import { app } from "../lib/state.svelte";
  import { fsApi, basename } from "../lib/api";
  import * as ed from "../lib/editor";
  import { detectEol, fromDisk, toDisk, type Eol } from "../lib/eol";
  import { effectiveLang } from "../lib/code/langOverride.svelte";
  import { baseTheme, codeHighlight } from "../lib/theme";
  import { t, type Key } from "../lib/i18n/index.svelte";

  const file = historyView.file!;
  const rel = app.root && file.startsWith(app.root + "/") ? file.slice(app.root.length + 1) : file;

  let host: HTMLDivElement | undefined = $state();
  let view: MergeView | null = null;
  let versions = $state<Version[] | null>(null);
  let selected = $state<Version | null>(null);
  let problem = $state<Key | null>(null);
  let eol: Eol = "\n";
  let writeTimer: number | undefined;
  /** A version of the current text is kept before the first change made here. */
  let keptBeforeEdit = false;
  let loadSeq = 0;

  const groups = $derived(versions ? groupByDay(versions) : []);
  const tab = () => app.tabs.find((x) => x.path === file && !x.viewOf);
  const minute = (time: number) => new Date(time).toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" });
  /** Versions kept within the same minute show their seconds, so they can be told apart. */
  const sameMinute = $derived.by(() => {
    const seen = new Map<string, number>();
    for (const v of versions ?? []) seen.set(minute(v.time), (seen.get(minute(v.time)) ?? 0) + 1);
    return new Set([...seen].filter(([, n]) => n > 1).map(([m]) => m));
  });
  const clock = (time: number) => new Date(time).toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit", second: sameMinute.has(minute(time)) ? "2-digit" : undefined });
  const dayLabel = (day: string) => (day === "today" ? t("app.history.today") : day === "yesterday" ? t("app.history.yesterday") : day);

  function close() {
    historyView.file = null;
    queueMicrotask(() => ed.focus());
  }

  /** The current text (as the editor holds it), or null if it can't be shown as text. */
  async function currentText(): Promise<string | null> {
    const tb = tab();
    if (tb) {
      if (tb.large) return null;
      eol = tb.eol ?? "\n";
      return ed.getText(tb.id);
    }
    try {
      const raw = await fsApi.readFile(file);
      eol = detectEol(raw);
      return fromDisk(raw);
    } catch {
      // Deleted since: restoring brings it back.
      return (await fsApi.exists(file).catch(() => false)) ? null : "";
    }
  }

  function flushWrite() {
    if (writeTimer === undefined || !view) return;
    clearTimeout(writeTimer);
    writeTimer = undefined;
    if (!tab()) fsApi.writeFile(file, toDisk(view.b.state.doc.toString(), eol)).catch((e) => ui.toast(String(e), "error"));
  }

  async function keepCurrent(text: string) {
    if (keptBeforeEdit) return;
    keptBeforeEdit = true;
    await keepVersion(file, "restore", text);
  }

  async function show(v: Version) {
    flushWrite();
    selected = v;
    const seq = ++loadSeq;
    const [old, current] = await Promise.all([readVersion(file, v.id).catch(() => null), currentText()]);
    if (seq !== loadSeq) return;
    view?.destroy();
    view = null;
    problem = old === null ? "app.history.unreadable" : current === null ? "app.history.currentUnreadable" : null;
    await tick(); // the editor's host comes back after a version that couldn't be shown
    if (old === null || current === null || !host || seq !== loadSeq) return;
    const lang = effectiveLang(file);
    const common = [lineNumbers(), lang ? lang.ext() : [], syntaxHighlighting(codeHighlight), baseTheme, EditorView.editorAttributes.of({ class: "mode-code" })];
    view = new MergeView({
      parent: host,
      a: { doc: fromDisk(old), extensions: [...common, EditorState.readOnly.of(true), EditorView.editable.of(false)] },
      b: {
        doc: current,
        extensions: [
          ...common,
          history(),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          EditorView.updateListener.of((u) => {
            if (!u.docChanged) return;
            void keepCurrent(u.startState.doc.toString());
            // Taken-back chunks and edits go into the open tab or (debounced) straight to disk.
            const tb = tab();
            if (tb) {
              for (const tr of u.transactions) if (tr.docChanged) ed.applyChanges(tb.id, { changes: tr.changes });
            } else {
              clearTimeout(writeTimer);
              writeTimer = window.setTimeout(flushWrite, 500);
            }
          }),
        ],
      },
      revertControls: "a-to-b",
      highlightChanges: true,
      gutter: true,
      collapseUnchanged: { margin: 3, minSize: 6 },
      diffConfig: DIFF_CONFIG,
    });
  }

  /** Puts the whole chosen version back. The text it replaces becomes a version itself. */
  async function restore() {
    if (!selected) return;
    const v = selected;
    const [old, current] = await Promise.all([readVersion(file, v.id).catch(() => null), currentText()]);
    if (old === null || current === null) return ui.toast(t("app.history.unreadable"), "error");
    clearTimeout(writeTimer);
    writeTimer = undefined;
    await keepVersion(file, "restore", current);
    const text = fromDisk(old);
    const tb = tab();
    try {
      if (tb) ed.replaceDocText(tb.id, text);
      else {
        await fsApi.writeFile(file, toDisk(text, eol));
        app.treeVersion++;
      }
    } catch (e) {
      return ui.toast(String(e), "error");
    }
    const day = groupByDay([v])[0].day;
    ui.toast(t("app.history.restored", { time: day === "today" ? clock(v.time) : `${dayLabel(day)} ${clock(v.time)}` }));
    close();
  }

  onMount(async () => {
    versions = await listVersions(file).catch(() => []);
    if (versions.length) await show(versions[0]);
  });

  onDestroy(() => {
    flushWrite();
    view?.destroy();
  });
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && (e.preventDefault(), close())} />

<div class="backdrop" role="presentation" onclick={close}>
  <div class="sheet" role="dialog" aria-label={t("app.history.title")} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
    <header>
      <span class="title">{t("app.history.title")}: {basename(file)}</span>
      <span class="path">{rel}</span>
      <span class="spacer"></span>
      {#if selected && !problem}<button class="primary" onclick={restore}>{t("app.history.restore")}</button>{/if}
      <button class="close" onclick={close} aria-label={t("common.close")}>
        <svg width="10" height="10" viewBox="0 0 10 10"><path d="M1.5 1.5l7 7M8.5 1.5l-7 7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
      </button>
    </header>
    {#if versions && !versions.length}
      <div class="empty">
        <b>{t("app.history.empty")}</b>
        <span>{historySettings.enabled ? t("app.history.emptyHint") : t("app.history.disabledHint")}</span>
      </div>
    {:else}
      <div class="body">
        <div class="list" role="listbox" aria-label={t("app.history.title")}>
          {#each groups as g (g.day)}
            <div class="day">{dayLabel(g.day)}</div>
            {#each g.versions as v (v.id)}
              <button class="row" class:on={selected?.id === v.id} role="option" aria-selected={selected?.id === v.id} onclick={() => show(v)}>
                <span class="time">{clock(v.time)}</span>
                {#if v.reason !== "save"}<span class="reason">{t(`app.history.reason.${v.reason}` as Key)}</span>{/if}
              </button>
            {/each}
          {/each}
        </div>
        <div class="side">
          {#if selected}<div class="labels"><span>{t("app.history.version", { time: clock(selected.time) })}</span><span>{t("app.history.current")}</span></div>{/if}
          {#if problem}
            <div class="empty"><span>{t(problem)}</span></div>
          {:else}
            <div class="merge" bind:this={host}></div>
          {/if}
        </div>
      </div>
    {/if}
  </div>
</div>

<style>
  .backdrop { position: fixed; inset: 0; z-index: 86; display: grid; place-items: center; background: var(--scrim); }
  .sheet { width: 94vw; height: 90vh; display: flex; flex-direction: column; border-radius: 24px; background: var(--glass-strong); backdrop-filter: var(--blur); box-shadow: var(--glass-highlight), 0 30px 90px rgba(0, 0, 0, 0.7); overflow: hidden; outline: none; /* no open animation: WebKitGTK flashes when glass animates */ }
  header { display: flex; align-items: center; gap: 12px; padding: 14px 16px 10px 22px; }
  .title { font-weight: 700; font-size: 15px; }
  .path { font-family: var(--mono); font-size: 12px; color: var(--label-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .spacer { flex: 1; }
  .primary { height: 32px; padding: 0 16px; border-radius: 999px; font-size: 13px; font-weight: 600; background: var(--accent-fill); color: white; flex-shrink: 0; }
  .close { width: 30px; height: 30px; display: grid; place-items: center; border-radius: 50%; color: var(--label-2); flex-shrink: 0; }
  .close:hover { background: var(--fill-hover); color: var(--label); }
  .body { flex: 1; min-height: 0; display: grid; grid-template-columns: 220px 1fr; }
  .list { overflow: auto; padding: 0 8px 12px 12px; background: var(--well); border-right: 1px solid var(--separator, rgba(var(--fg-rgb), 0.08)); }
  .day { padding: 12px 10px 4px; font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; color: var(--label-3); }
  .row { width: 100%; display: flex; flex-direction: column; align-items: flex-start; gap: 1px; padding: 6px 10px; border-radius: 10px; text-align: left; color: var(--label-2); }
  .row:hover { background: var(--fill-hover); color: var(--label); }
  .row.on { background: rgba(var(--fg-rgb), 0.12); color: var(--label); }
  .time { font-size: 13px; font-variant-numeric: tabular-nums; }
  .reason { font-size: 11.5px; color: var(--label-3); }
  .side { display: flex; flex-direction: column; min-width: 0; min-height: 0; }
  .labels { display: grid; grid-template-columns: 1fr 1fr; padding: 0 22px 6px; font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; color: var(--label-3); }
  .empty { flex: 1; display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 6px; padding: 24px; text-align: center; font-size: 13px; color: var(--label-3); background: var(--well); }
  .empty b { color: var(--label-2); font-size: 14px; }
  .merge { flex: 1; min-height: 0; overflow: auto; background: var(--well); }
  .merge :global(.cm-mergeView) { height: 100%; }
  .merge :global(.cm-mergeViewEditors) { min-height: 100%; }
  .merge :global(.cm-changedLine) { background: rgba(107, 155, 224, 0.1) !important; }
  .merge :global(.cm-deletedChunk), .merge :global(.cm-merge-a .cm-changedLine) { background: rgba(223, 112, 103, 0.12) !important; }
  .merge :global(.cm-merge-b .cm-changedLine) { background: rgba(123, 191, 142, 0.12) !important; }
  .merge :global(.cm-changedText) { background: rgba(var(--fg-rgb), 0.12) !important; }
  .merge :global(.cm-merge-revert button) { color: var(--label-2); background: rgba(var(--fg-rgb), 0.08); border: none; border-radius: 6px; cursor: pointer; }
  .merge :global(.cm-merge-revert) { background: transparent; }
</style>
