<script lang="ts">
  // Find All References (#185): results grouped by file, with a preview line each. Only the rows in
  // view are rendered, so thousands of references scroll smoothly.
  import { untrack } from "svelte";
  import Glyph from "./Glyph.svelte";
  import * as ed from "../lib/editor";
  import { refs, openRef } from "../lib/code/references.svelte";
  import { refRows, type RefRow } from "../lib/code/referencesData";
  import { basename, dirname } from "../lib/api";
  import { t } from "../lib/i18n/index.svelte";

  const ROW = 24;
  const OVERSCAN = 8;

  const results = $derived(refs.results);
  const rows = $derived(results ? refRows(results.groups, (p) => !!refs.collapsed[p]) : []);
  const shown = $derived(results ? results.groups.reduce((n, g) => n + g.items.length, 0) : 0);

  let list: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let height = $state(0);
  /** Selected row. */
  let sel = $state(0);

  const first = $derived(Math.max(0, Math.floor(scrollTop / ROW) - OVERSCAN));
  const last = $derived(Math.min(rows.length, Math.ceil((scrollTop + height) / ROW) + OVERSCAN));
  const visible = $derived(rows.slice(first, last));

  // New results start at the top.
  let seen: typeof results = null;
  $effect(() => {
    if (results === seen) return;
    seen = results;
    sel = 0;
    if (list) list.scrollTop = 0;
    scrollTop = 0;
  });

  // Next/previous from the editor (F4) moves the selection along; moving in the list doesn't undo that.
  $effect(() => {
    const c = refs.current;
    if (!c) return;
    untrack(() => {
      const i = rows.findIndex((r) => r.kind === "ref" && r.group === c.group && r.item === c.item);
      if (i >= 0 && i !== sel) {
        sel = i;
        reveal(i);
      }
    });
  });

  $effect(() => {
    if (!list) return;
    const ro = new ResizeObserver(() => (height = list!.clientHeight));
    ro.observe(list);
    height = list.clientHeight;
    return () => ro.disconnect();
  });

  function reveal(i: number) {
    if (!list) return;
    const top = i * ROW;
    if (top < list.scrollTop) list.scrollTop = top;
    else if (top + ROW > list.scrollTop + list.clientHeight) list.scrollTop = top + ROW - list.clientHeight;
  }

  function select(i: number) {
    sel = Math.max(0, Math.min(rows.length - 1, i));
    reveal(sel);
  }

  function toggle(path: string, open?: boolean) {
    const collapse = open === undefined ? !refs.collapsed[path] : !open;
    if (collapse) refs.collapsed[path] = true;
    else delete refs.collapsed[path];
  }

  function activate(row: RefRow, focus: boolean) {
    if (!results) return;
    if (row.kind === "file") return toggle(results.groups[row.group].path);
    void openRef({ group: row.group, item: row.item }, focus);
  }

  function click(i: number, row: RefRow) {
    sel = i;
    activate(row, false);
  }

  function key(e: KeyboardEvent) {
    if (!results || !rows.length) return;
    const row = rows[Math.min(sel, rows.length - 1)];
    const page = Math.max(1, Math.floor((list?.clientHeight ?? ROW * 10) / ROW) - 1);
    switch (e.key) {
      case "ArrowDown": select(sel + 1); break;
      case "ArrowUp": select(sel - 1); break;
      case "PageDown": select(sel + page); break;
      case "PageUp": select(sel - page); break;
      case "Home": select(0); break;
      case "End": select(rows.length - 1); break;
      case "ArrowRight":
        if (row.kind === "file" && refs.collapsed[results.groups[row.group].path]) toggle(results.groups[row.group].path, true);
        else if (row.kind === "file") select(sel + 1);
        break;
      case "ArrowLeft":
        if (row.kind === "ref") select(rows.findIndex((r) => r.kind === "file" && r.group === row.group));
        else if (!refs.collapsed[results.groups[row.group].path]) toggle(results.groups[row.group].path, false);
        break;
      case "Enter": activate(row, true); break;
      case " ": activate(row, false); break;
      case "Escape": ed.focus(); break;
      default: return;
    }
    e.preventDefault();
    e.stopPropagation();
  }

  // A collapsed file can leave the selection past the end.
  $effect(() => {
    if (sel >= rows.length && rows.length) sel = rows.length - 1;
  });

  const summary = $derived.by(() => {
    if (!results) return "";
    const name = results.symbol || "…";
    if (results.total === 1) return t("code.refs.summaryOne", { name });
    if (results.groups.length === 1) return t("code.refs.summaryFile", { count: String(results.total), name });
    return t("code.refs.summary", { count: String(results.total), name, files: String(results.groups.length) });
  });
</script>

<div class="dock">
  <div class="head" aria-live="polite">
    {#if refs.loading}
      {t("code.refs.searching", { name: refs.loading.symbol || "…" })}
    {:else if results}
      {summary}
      {#if results.total > shown}<span class="note">{t("code.refs.more", { shown: String(shown), total: String(results.total) })}</span>{/if}
      {#if results.hidden}<span class="note">{t("code.refs.hidden", { n: String(results.hidden) })}</span>{/if}
    {/if}
  </div>
  {#if results}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="list" bind:this={list} role="tree" tabindex="0" aria-label={summary} aria-activedescendant={rows.length ? `ref-row-${sel}` : undefined}
      onscroll={() => (scrollTop = list!.scrollTop)} onkeydown={key}>
      <div class="pad" style="height: {rows.length * ROW}px">
        {#each visible as row, k (first + k)}
          {@const i = first + k}
          {@const g = results.groups[row.group]}
          {#if row.kind === "file"}
            <div id="ref-row-{i}" class="row file" class:sel={i === sel} style="top: {i * ROW}px" role="treeitem" tabindex="-1" aria-selected={i === sel} aria-expanded={!refs.collapsed[g.path]}
              onclick={() => click(i, row)} onkeydown={() => {}} title={g.path}>
              <span class="chev" class:open={!refs.collapsed[g.path]}><Glyph name="chevron" size={8} /></span>
              <span class="fname">{basename(results.label(g.path))}</span>
              <span class="fpath">{dirname(results.label(g.path))}</span>
              <span class="n">{g.items.length}</span>
            </div>
          {:else}
            {@const it = g.items[row.item]}
            <div id="ref-row-{i}" class="row ref" class:sel={i === sel} class:current={refs.current?.group === row.group && refs.current?.item === row.item} style="top: {i * ROW}px"
              role="treeitem" tabindex="-1" aria-selected={i === sel} onclick={() => click(i, row)} ondblclick={() => activate(row, true)} onkeydown={() => {}}>
              <span class="ln">{it.line + 1}</span>
              {#if it.preview}
                <span class="text">{it.preview.text.slice(0, it.preview.from)}<span class="m">{it.preview.text.slice(it.preview.from, it.preview.to)}</span>{it.preview.text.slice(it.preview.to)}</span>
              {:else}
                <span class="text none">{t("code.refs.noPreview")}</span>
              {/if}
            </div>
          {/if}
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .dock { position: absolute; inset: 0; display: flex; flex-direction: column; }
  .head { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; padding: 8px 16px; font-size: 12px; color: var(--label-2); border-bottom: 1px solid rgba(var(--fg-rgb), 0.05); }
  .note { color: var(--label-3); }
  .list { flex: 1; overflow: auto; position: relative; outline: none; }
  .pad { position: relative; margin: 4px 8px 10px; }
  .row { position: absolute; left: 0; right: 0; height: 24px; display: flex; align-items: center; gap: 8px; padding: 0 8px; border-radius: 8px; cursor: default; white-space: nowrap; overflow: hidden; }
  .row:hover { background: rgba(var(--fg-rgb), 0.06); }
  .row.sel { background: rgba(var(--fg-rgb), 0.08); }
  .list:focus .row.sel { background: rgba(var(--fg-rgb), 0.16); color: var(--label); }
  .file { font-size: 12.5px; }
  .chev { display: inline-grid; place-items: center; width: 10px; height: 10px; flex-shrink: 0; color: var(--label-3); }
  .chev.open { transform: rotate(90deg); }
  .fname { font-weight: 600; flex-shrink: 0; }
  .fpath { color: var(--label-3); font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .n { margin-left: auto; color: var(--label-3); font-size: 11px; flex-shrink: 0; }
  .ref { padding-left: 30px; gap: 12px; font-family: var(--mono); font-size: 12px; }
  .ref.current .ln { color: var(--label); }
  .ln { width: 40px; text-align: right; color: var(--label-3); flex-shrink: 0; font-variant-numeric: tabular-nums; }
  .text { color: var(--label-2); white-space: pre; overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .text.none { font-family: var(--font); font-style: italic; color: var(--label-3); }
  .m { color: var(--label); background: rgba(216, 194, 122, 0.28); border-radius: 3px; }
</style>
