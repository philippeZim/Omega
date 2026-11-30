<script lang="ts">
  import { toolState } from "../lib/tools.svelte";
  import { t } from "../lib/i18n/index.svelte";
  import { updater } from "../lib/updater.svelte";

  const items = $derived(Object.entries(toolState.installing));
  const stage = (s: string) => (s === "extract" ? t("tools.extracting") : s === "install" ? t("tools.installing") : s === "build" ? t("tools.building") : t("tools.downloading"));
  const mb = (n: number) => (n / 1048576).toFixed(n > 10485760 ? 0 : 1);
  // Omega's own update (#310): download with a real bar, then install and restart.
  const update = $derived(
    updater.stage === "download"
      ? { label: t("app.update.downloading", { version: updater.target }), size: updater.done ? `${mb(updater.done)}${updater.total ? ` / ${mb(updater.total)}` : ""} MB` : "", fill: updater.total ? Math.min(100, (updater.done / updater.total) * 100) : null }
      : updater.stage === "install"
        ? { label: t("app.update.installing", { version: updater.target }), size: "", fill: null }
        : updater.stage === "restart"
          ? { label: t("app.update.restarting", { version: updater.target }), size: "", fill: 100 }
          : null,
  );
</script>

{#if items.length || update}
  <div class="tool-progress">
    {#if update}
      <div class="item">
        <div class="row">
          <span class="name">{update.label}</span>
          <span class="size">{update.size}</span>
        </div>
        <div class="bar" class:indeterminate={update.fill === null}>
          <div class="fill" style="width: {update.fill ?? 100}%"></div>
        </div>
      </div>
    {/if}
    {#each items as [id, p] (id)}
      <div class="item">
        <div class="row">
          <span class="name">{stage(p.stage)} · {p.label}</span>
          <span class="size">{p.stage === "build" ? (p.total ? `${p.done} / ${p.total}` : "") : p.done ? `${mb(p.done)}${p.total ? ` / ${mb(p.total)}` : ""} MB` : ""}</span>
        </div>
        <div class="bar" class:indeterminate={!p.total || (p.stage !== "download" && p.stage !== "build")}>
          <div class="fill" style="width: {p.total && (p.stage === 'download' || p.stage === 'build') ? Math.min(100, (p.done / p.total) * 100) : 100}%"></div>
        </div>
      </div>
    {/each}
  </div>
{/if}

<style>
  .tool-progress {
    position: fixed;
    right: 16px;
    bottom: 16px;
    z-index: 121;
    width: min(320px, calc(100vw - 32px));
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding: 12px 14px;
    border-radius: 14px;
    background: var(--glass-strong);
    backdrop-filter: var(--blur);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45);
    font-size: 12px;
  }
  .row { display: flex; justify-content: space-between; gap: 8px; margin-bottom: 6px; }
  .size { opacity: 0.6; font-variant-numeric: tabular-nums; }
  .bar { height: 4px; border-radius: 2px; background: rgba(127, 127, 127, 0.25); overflow: hidden; }
  .fill { height: 100%; background: var(--accent, #6b9be0); transition: width 0.2s; }
  /* Moves the background, not the element: a transform animation on glass flashes in WebKitGTK. */
  .indeterminate .fill { width: 100% !important; background: linear-gradient(var(--accent, #6b9be0), var(--accent, #6b9be0)) no-repeat; background-size: 35% 100%; animation: slide 1.1s ease-in-out infinite; }
  @keyframes slide { from { background-position: -53.85% 0; } to { background-position: 153.85% 0; } }
</style>
