<script lang="ts">
  import { app, activeTab } from "../lib/state.svelte";
  import { ui } from "../lib/ui.svelte";
  import { runner, runnerRemote, refreshProject, runAction, stopRun, chooseVersion, runSelected, buildSelected, activeConfig } from "../lib/code/runner.svelte";
  import { runConfigs, selectRunConfig, openRunConfigs, debuggerOf } from "../lib/code/runConfigs.svelte";
  import { startDebugging, stopDebugging } from "../lib/debug/debugger.svelte";
  import { dbg } from "../lib/debug/store.svelte";
  import { effectiveLang, overrideFor } from "../lib/code/langOverride.svelte";
  import { focusTerm } from "../lib/terminal.svelte";
  import { toggleView, isShown } from "../lib/layout.svelte";
  import { t } from "../lib/i18n/index.svelte";
  import { guestCanStop } from "../lib/collab/guard";

  /** Width of the tab bar: below ~640px labels collapse to icons, below ~460px build/test/version move into the "more" menu. */
  /** `path`: the file of this editor group (#219); by default the active tab's. */
  let { width = 1000, path }: { width?: number; path?: string | null } = $props();
  const file = $derived(path === undefined ? (activeTab()?.path ?? null) : path);
  const level = $derived(width < 460 ? 2 : width < 640 ? 1 : 0);

  function terminal() {
    toggleView("terminal");
    if (isShown("terminal")) requestAnimationFrame(() => focusTerm());
  }

  const lang = $derived(effectiveLang(file));
  const cfg = $derived((void runConfigs.version, void runnerRemote.project, activeConfig()));
  const canDebug = $derived(cfg ? !!debuggerOf(cfg) : !!lang?.server);
  const debugging = $derived(dbg.status === "running" || dbg.status === "stopped" || dbg.status === "starting");

  $effect(() => {
    void overrideFor(activeTab()?.path);
    void activeTab()?.path;
    void app.root;
    void app.treeVersion;
    refreshProject();
  });

  const p = $derived(runner.project);

  // A guest runs what the host's project offers: configurations are the host's own.
  const configItems = () => runnerRemote.project ? [{ label: t("code.rc.onHost") }] : [
    { label: t("code.rc.currentFile"), shortcut: cfg ? "" : "✓", action: () => selectRunConfig("") },
    ...(runConfigs.list.length ? [{ label: "", separator: true }] : []),
    ...runConfigs.list.map((c) => ({ label: c.name, shortcut: cfg?.id === c.id ? "✓" : "", action: () => selectRunConfig(c.id) })),
    { label: "", separator: true },
    { label: t("code.rc.saveCurrent"), action: () => openRunConfigs({ add: "current" }) },
    { label: t("code.rc.newConfig"), action: () => openRunConfigs({ add: "blank" }) },
    { label: t("code.rc.edit"), action: () => openRunConfigs(cfg ? { select: cfg.id } : {}) },
  ];

  function configMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    ui.openMenu(new MouseEvent("contextmenu", { clientX: r.left, clientY: r.bottom + 8 }), configItems());
  }
  const showConfigs = $derived(!runnerRemote.project && !!runConfigs.root);
  const build = $derived(cfg?.build.trim() ? { label: t("code.act.build") } : p?.build);

  // Version chip: one setting → pick directly; several (Rust, C+C++) → menu of settings.
  function versionClick(e: MouseEvent) {
    const vs = runner.versions;
    if (vs.length === 1) return chooseVersion(vs[0]);
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    ui.openMenu(new MouseEvent("contextmenu", { clientX: r.left, clientY: r.bottom + 8 }), vs.map((s) => ({
      label: `${s.label}: ${s.current ?? t("code.ver.default")}…`,
      action: () => chooseVersion(s),
    })));
  }

  function moreMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const more = (p?.more ?? []).map((a) => ({ label: a.label, action: () => runAction(a) }));
    const folded = level === 2 ? [...(build ? [{ label: build.label, action: buildSelected }] : []), ...(p?.test ? [{ label: p.test.label, action: () => runAction(p.test) }] : [])] : [];
    ui.openMenu(new MouseEvent("contextmenu", { clientX: r.right - 240, clientY: r.bottom + 8 }), [
      ...folded,
      ...more,
      ...(more.length ? [{ label: "", separator: true }] : []),
      ...runner.versions.map((s) => ({ label: `${s.label}: ${s.current ?? t("code.ver.default")}…`, action: () => chooseVersion(s) })),
      ...(showConfigs ? [{ label: "", separator: true }, { label: t("code.rc.edit"), action: () => openRunConfigs(cfg ? { select: cfg.id } : {}) }] : []),
    ]);
  }

</script>

<div class="runbar">
  {#if showConfigs && (p || cfg || runConfigs.list.length)}
    <div class="gcap">
      <button class="gbtn neutral cfg" class:compact={level > 0} title={t("code.rc.switchTitle")} onclick={configMenu} aria-haspopup="menu">
        <span>{cfg?.name ?? t("code.rc.currentFile")}</span>
        <svg width="8" height="5" viewBox="0 0 8 5"><path d="M1 1l3 3 3-3" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>
      </button>
    </div>
  {/if}
  {#if p || cfg}
    <div class="gcap">
      {#if cfg}
        <button class="gbtn icon run" title="{cfg.name} (⇧F10) · {t('code.rb.runRightClick')}" onclick={runSelected} oncontextmenu={(e) => ui.openMenu(e, configItems())} aria-label={t("common.run")}>
          <svg class="ico" width="11" height="12" viewBox="0 0 11 12"><path d="M1.5 1.2v9.6a.6.6 0 0 0 .9.5l7.8-4.8a.6.6 0 0 0 0-1L2.4.7a.6.6 0 0 0-.9.5z" fill="currentColor"/></svg>
        </button>
      {:else if p?.run}
        <button class="gbtn icon run" title="{p.run.pre ? `${p.run.pre} → ` : ""}{p.run.cmd} (⇧F10) · {t('code.rb.runRightClick')}" onclick={() => runAction(p.run)} oncontextmenu={(e) => ui.openMenu(e, configItems())} aria-label={p.run.label}>
          <svg class="ico" width="11" height="12" viewBox="0 0 11 12"><path d="M1.5 1.2v9.6a.6.6 0 0 0 .9.5l7.8-4.8a.6.6 0 0 0 0-1L2.4.7a.6.6 0 0 0-.9.5z" fill="currentColor"/></svg>
        </button>
      {/if}
      {#if runner.remoteTask?.running}
        <button class="gbtn icon stop hoststop" disabled={!guestCanStop(runner.remoteTask)} title={guestCanStop(runner.remoteTask) ? t("ai.collab.stopOnHost") : t("ai.collab.capMissing", { cap: t("ai.collab.cap.run") })} onclick={stopRun} aria-label={t("ai.collab.stopOnHost")}>
          <svg class="ico" width="10" height="10" viewBox="0 0 10 10"><rect width="10" height="10" rx="2.4" fill="currentColor"/></svg>
        </button>
      {/if}
      {#if canDebug}
        <button class="gbtn icon debug" class:live={debugging} title={debugging ? t("code.rb.debugging") : `${t("code.debug")} (⇧F9)`} onclick={startDebugging} aria-label={t("code.debug")}>
          <svg class="ico" width="14" height="14" viewBox="0 0 16 16"><path d="M8 3.2c-1.6 0-2.8 1.3-2.8 2.9v.4h5.6v-.4C10.8 4.5 9.6 3.2 8 3.2zM4.6 7.5v2.8a3.4 3.4 0 0 0 6.8 0V7.5z" fill="currentColor"/><path d="M2.5 8.5h2M11.5 8.5h2M3 5l1.8 1.3M13 5l-1.8 1.3M3 12.5l1.8-1M13 12.5l-1.8-1" stroke="currentColor" stroke-width="1.3" stroke-linecap="round"/></svg>
        </button>
      {/if}
      {#if debugging}
        <button class="gbtn icon stop appear" title={t("code.rb.stopDebuggingTitle")} onclick={stopDebugging} aria-label={t("code.rb.stopDebugging")}>
          <svg class="ico" width="10" height="10" viewBox="0 0 10 10"><rect width="10" height="10" rx="2.4" fill="currentColor"/></svg>
        </button>
      {/if}
    </div>

    {#if runner.versions.length && level < 2 && !cfg}
      <div class="gcap">
        <button class="gbtn neutral ver" class:compact={level === 1} title={t("code.ver.chipTitle")} onclick={versionClick}>
          <span>{runner.versions.map((s) => s.chip).join(" · ")}</span>
        </button>
      </div>
    {/if}

    {#if (build || (p?.test && !cfg)) && level < 2}
      <div class="gcap">
        {#if build}
          <button class="gbtn neutral" class:icon={level === 1} title={t("code.rb.buildTitle", { label: build.label })} onclick={buildSelected}>
            <svg class="ico" width="13" height="13" viewBox="0 0 14 14"><path d="M8.6 1.6a3.4 3.4 0 0 0-3.9 4.6L1.4 9.5a1.4 1.4 0 0 0 2 2l3.3-3.3a3.4 3.4 0 0 0 4.6-3.9L9.4 6.2 7.8 6.1 7.7 4.5z" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>
            {#if level === 0}{build.label}{/if}
          </button>
        {/if}
        {#if p?.test && !cfg}
          <button class="gbtn neutral" class:icon={level === 1} title={p.test.label} onclick={() => runAction(p.test)}>
            <svg class="ico" width="13" height="13" viewBox="0 0 14 14"><path d="M5 1.5h4M6 1.5v4L2.3 11a1 1 0 0 0 .8 1.5h7.8a1 1 0 0 0 .8-1.5L8 5.5v-4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>
            {#if level === 0}{p.test.label}{/if}
          </button>
        {/if}
      </div>
    {/if}
  {/if}

  <div class="gcap">
    <button class="gbtn icon" class:on={isShown("terminal")} title={t("code.rb.toggleTerminal")} onclick={terminal} aria-label="Terminal">
      <svg width="15" height="15" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M4.5 6.2l2 1.8-2 1.8M8 10h3.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>
    </button>
    {#if debugging}
      <button class="gbtn icon appear" class:on={isShown("debug")} title={t("code.rb.toggleDebugPanel")} onclick={() => toggleView("debug")} aria-label={t("code.rb.debugPanel")}>
        <svg width="15" height="15" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.3"/><line x1="10" y1="2.5" x2="10" y2="13.5" stroke="currentColor" stroke-width="1.3"/></svg>
      </button>
    {/if}
    {#if p || cfg}
      <button class="gbtn icon" title={t("code.rb.moreActions")} onclick={moreMenu} aria-label={t("code.rb.more")}>
        <svg width="14" height="4" viewBox="0 0 14 4"><circle cx="2" cy="2" r="1.5" fill="currentColor"/><circle cx="7" cy="2" r="1.5" fill="currentColor"/><circle cx="12" cy="2" r="1.5" fill="currentColor"/></svg>
      </button>
    {/if}
  </div>
</div>

<style>
  .runbar { display: flex; align-items: center; gap: 8px; margin-left: auto; padding-left: 8px; flex-shrink: 0; }
  .ver span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ver.compact { max-width: 110px; }
  .cfg { gap: 6px; max-width: 200px; }
  .cfg span { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .cfg.compact { max-width: 120px; }
  .cfg svg { flex-shrink: 0; color: var(--label-3); }
  /* Sits on glass: no transform or opacity animation (WebKitGTK flashes). */
  .gbtn.stop.hoststop, .gbtn.stop.hoststop::before, .gbtn.stop.hoststop svg { transition: none; }
  .gbtn.stop.hoststop:active:not(:disabled), .gbtn.stop.hoststop:hover:not(:disabled) svg { transform: none; }
</style>
