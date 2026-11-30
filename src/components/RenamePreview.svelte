<script lang="ts">
  // Rename Symbol (#186): every file and line a rename changes, before anything is written.
  // Enter (or the button) renames, Escape cancels.
  import { tick } from "svelte";
  import { rename, planPreview } from "../lib/code/rename.svelte";
  import { basename, dirname } from "../lib/api";
  import { t } from "../lib/i18n/index.svelte";

  /** Lines shown in all; a larger rename lists the rest as a count. */
  const MAX_LINES = 400;

  const p = $derived(rename.preview);
  const files = $derived(p ? planPreview(p.plan) : []);
  const shown = $derived.by(() => {
    let left = MAX_LINES;
    return files.map((f) => {
      const lines = f.lines.slice(0, Math.max(0, left));
      left -= lines.length;
      return { ...f, lines, hidden: f.lines.length - lines.length };
    });
  });

  let apply: HTMLButtonElement | undefined = $state();
  let cancel: HTMLButtonElement | undefined = $state();
  $effect(() => {
    if (p) void tick().then(() => apply?.focus());
  });

  function key(e: KeyboardEvent) {
    if (!p) return;
    if (e.key === "Escape") p.resolve(false);
    // Enter renames, except on the focused Cancel button. Handled here (not by the button's own
    // activation, which preventDefault stops), so it happens exactly once.
    else if (e.key === "Enter") p.resolve(e.target !== cancel);
    else return;
    e.preventDefault();
    e.stopPropagation();
  }

  const kind = (k: string) => t(k === "open" ? "code.rename.kindOpen" : k === "shared" ? "code.rename.kindShared" : "code.rename.kindDisk");
</script>

<svelte:window onkeydowncapture={key} />

{#if p}
  <div class="backdrop" role="presentation" onclick={() => p.resolve(false)}>
    <div class="sheet" role="dialog" aria-modal="true" aria-label={t("code.rename.previewTitle", { old: p.plan.oldName, name: p.plan.newName })} tabindex="-1" onclick={(e) => e.stopPropagation()} onkeydown={() => {}}>
      <header>
        <h2>{t("code.rename.previewTitle", { old: p.plan.oldName, name: p.plan.newName })}</h2>
        <p>{t("code.rename.previewSummary", { n: String(p.plan.changes), files: String(p.plan.files.length) })}</p>
      </header>
      <div class="files">
        {#each shown as f (f.path)}
          <section>
            <div class="file" title={f.path}>
              <span class="fname">{basename(p.label(f.path))}</span>
              <span class="fpath">{dirname(p.label(f.path))}</span>
              <span class="kind">{kind(f.kind)}</span>
              <span class="n">{f.count}</span>
            </div>
            {#each f.lines as l (l.line)}
              <div class="line old"><span class="ln">{l.line}</span><span class="txt">{l.before}</span></div>
              <div class="line new"><span class="ln"></span><span class="txt">{l.after}</span></div>
            {/each}
            {#if f.hidden > 0}<div class="more">{t("code.rename.more", { n: String(f.hidden) })}</div>{/if}
          </section>
        {/each}
      </div>
      <div class="buttons">
        <button bind:this={cancel} onclick={() => p.resolve(false)}>{t("common.cancel")}</button>
        <button class="primary" bind:this={apply} onclick={() => p.resolve(true)}>{t("code.rename.apply")}</button>
      </div>
    </div>
  </div>
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: 100; display: grid; place-items: center; background: var(--scrim); }
  .sheet {
    width: min(760px, 92vw);
    max-height: 80vh;
    display: flex;
    flex-direction: column;
    border-radius: 22px;
    background: var(--glass-strong);
    backdrop-filter: var(--blur);
    box-shadow: var(--glass-highlight), 0 30px 80px rgba(0, 0, 0, 0.7);
    overflow: hidden;
    outline: none;
    /* No open animation: fading/scaling over the blurred backdrop makes WebKitGTK flash. */
  }
  header { padding: 18px 20px 10px; }
  h2 { margin: 0; font-size: 15px; font-weight: 600; font-family: var(--mono); }
  header p { margin: 4px 0 0; font-size: 12px; color: var(--label-2); }
  .files { flex: 1; min-height: 0; overflow: auto; margin: 0 12px; padding: 6px; border-radius: 14px; background: var(--recess); box-shadow: var(--recess-shadow); }
  section + section { margin-top: 6px; }
  .file { display: flex; align-items: center; gap: 8px; padding: 5px 8px; font-size: 12.5px; }
  .fname { font-weight: 600; flex-shrink: 0; }
  .fpath { color: var(--label-3); font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
  .kind { flex-shrink: 0; padding: 1px 7px; border-radius: 999px; font-size: 10.5px; color: var(--label-2); background: rgba(var(--fg-rgb), 0.08); }
  .n { margin-left: auto; color: var(--label-3); font-size: 11px; }
  .line { display: flex; gap: 10px; padding: 1px 8px 1px 18px; font-family: var(--mono); font-size: 12px; white-space: pre; }
  .ln { width: 36px; flex-shrink: 0; text-align: right; color: var(--label-3); font-variant-numeric: tabular-nums; }
  .txt { overflow: hidden; text-overflow: ellipsis; min-width: 0; }
  .old .txt { color: var(--label-3); text-decoration: line-through; text-decoration-color: rgba(223, 112, 103, 0.6); }
  .new .txt { color: var(--label); }
  .more { padding: 2px 8px 2px 64px; font-size: 11.5px; color: var(--label-3); }
  .buttons { display: flex; justify-content: flex-end; gap: 8px; padding: 12px 14px 14px; }
  .buttons button { height: 36px; padding: 0 18px; border-radius: 999px; font-size: 13.5px; font-weight: 500; background: rgba(var(--fg-rgb), 0.08); }
  .buttons button:hover { background: rgba(var(--fg-rgb), 0.14); }
  .buttons button.primary { font-weight: 600; background: var(--accent-fill); color: white; }
</style>
