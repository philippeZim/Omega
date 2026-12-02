<script lang="ts">
  /** Editor for the project's run configurations (#321): list on the left, the selected one on the right. */
  import { untrack } from "svelte";
  import Select from "./Select.svelte";
  import { activeTab } from "../lib/state.svelte";
  import { ui } from "../lib/ui.svelte";
  import { t, type Key } from "../lib/i18n/index.svelte";
  import { runner } from "../lib/code/runner.svelte";
  import { runConfigs, saveRunConfigs, selectRunConfig, blankConfig, configFromCurrent, problem, uniqueName, runCommandOf, CONFIG_TYPES, DEBUG_TYPES, PROJECT_FILE, type ConfigType, type DebugType, type RunConfig } from "../lib/code/runConfigs.svelte";
  import { validEnvName } from "../lib/platform";

  let draft = $state<RunConfig[]>([]);
  let current = $state("");
  let inProject = $state(false);
  let envText = $state("");
  let error = $state<{ id: string; key: Key } | null>(null);
  let preview = $state("");
  let pressedBackdrop = false;
  let sheet = $state<HTMLElement>();

  const sel = $derived(draft.find((c) => c.id === current) ?? null);

  // Opening: a copy of the list, so Cancel leaves everything as it was.
  $effect(() => {
    const e = runConfigs.editor;
    if (e) untrack(() => open(e));
  });

  function open(e: NonNullable<typeof runConfigs.editor>) {
    draft = runConfigs.list.map((c) => ({ ...c, env: { ...c.env } }));
    inProject = runConfigs.inProject;
    error = null;
    current = e.select ?? runConfigs.selected ?? "";
    if (e.add === "blank") add(blankConfig("command", uniqueName(t("code.rc.newName"), draft)));
    else if (e.add === "current") void addCurrent();
    if (!draft.some((c) => c.id === current)) current = draft[0]?.id ?? "";
    queueMicrotask(() => sheet?.querySelector<HTMLInputElement>("input")?.focus());
  }

  // The environment is edited as KEY=value lines.
  $effect(() => {
    void current;
    envText = sel ? Object.entries(sel.env).map(([k, v]) => `${k}=${v}`).join("\n") : "";
  });

  function setEnv(text: string) {
    envText = text;
    if (!sel) return;
    const env: Record<string, string> = {};
    for (const line of text.split("\n")) {
      const i = line.indexOf("=");
      const k = line.slice(0, i).trim();
      if (i > 0 && validEnvName(k)) env[k] = line.slice(i + 1);
    }
    sel.env = env;
  }

  // What Run starts, so typed configurations aren't a black box.
  let previewSeq = 0;
  $effect(() => {
    const c = sel ? { ...sel, env: { ...sel.env } } : null;
    const root = runConfigs.root;
    const s = ++previewSeq;
    if (!c || !root || problem(c)) return void (preview = "");
    runCommandOf(c, root).then((r) => {
      if (s === previewSeq) preview = "viaDebugger" in r ? t("code.rc.viaDebugger") : r.cmd;
    }).catch(() => {});
  });

  function add(c: RunConfig) {
    draft.push(c);
    current = c.id;
  }

  async function addCurrent() {
    const root = runConfigs.root;
    if (!root) return;
    const c = await configFromCurrent(runner.project, activeTab()?.path ?? null, root);
    add({ ...c, name: uniqueName(c.name, draft) });
  }

  function duplicate() {
    if (!sel) return;
    add({ ...sel, env: { ...sel.env }, id: Math.random().toString(36).slice(2, 10), name: uniqueName(sel.name, draft) });
  }

  function remove() {
    const i = draft.findIndex((c) => c.id === current);
    if (i < 0) return;
    draft.splice(i, 1);
    current = draft[Math.min(i, draft.length - 1)]?.id ?? "";
  }

  function close() {
    runConfigs.editor = null;
  }

  async function save() {
    for (const c of draft) {
      c.name = c.name.trim();
      const key = problem(c) ?? (draft.some((o) => o.id !== c.id && o.name === c.name) ? ("code.rc.nameTaken" as Key) : null);
      if (key) {
        current = c.id;
        error = { id: c.id, key };
        return;
      }
    }
    if (inProject !== runConfigs.inProject) {
      const ok = inProject
        ? await ui.confirm(t("code.rc.toProjectTitle"), t("code.rc.toProjectMsg", { file: PROJECT_FILE }), t("code.rc.toProjectOk"))
        : await ui.confirm(t("code.rc.toLocalTitle"), t("code.rc.toLocalMsg", { file: PROJECT_FILE }), t("code.rc.toLocalOk"));
      if (!ok) return;
    }
    const added = !!runConfigs.editor?.add;
    try {
      await saveRunConfigs($state.snapshot(draft) as RunConfig[], inProject);
    } catch (e) {
      return ui.toast(String(e), "error");
    }
    // A configuration just made from the Run bar is the one to run next.
    if (added && sel) selectRunConfig(sel.id);
    close();
  }

  const typeLabel = (k: ConfigType) => t(`code.rc.type.${k}` as Key);
  const typeOptions = CONFIG_TYPES.map((k) => ({ value: k, label: typeLabel(k) }));
  const debugOptions = $derived([{ value: "" as DebugType | "", label: t("code.rc.noDebugAs") }, ...DEBUG_TYPES.map((k) => ({ value: k as DebugType | "", label: typeLabel(k) }))]);
  /** The type whose target field is shown: the configuration's, or what a command debugs as. */
  const targetType = $derived(sel ? (sel.type === "command" ? sel.debugAs : sel.type) : "");
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && runConfigs.editor && !ui.dialog && !e.defaultPrevented && (e.preventDefault(), close())} />

{#if runConfigs.editor}
  <div class="backdrop" role="presentation" onmousedown={(e) => (pressedBackdrop = e.target === e.currentTarget)} onclick={() => pressedBackdrop && close()}>
    <div class="sheet" role="dialog" aria-label={t("code.rc.title")} tabindex="-1" bind:this={sheet} onclick={(e) => e.stopPropagation()} onkeydown={(e) => { if (e.key === "Enter" && (e.target as HTMLElement).tagName === "INPUT") save(); }}>
      <h2>{t("code.rc.title")}</h2>
      <div class="cols">
        <div class="side">
          <div class="list" role="listbox">
            {#each draft as c (c.id)}
              <button class="item" class:on={c.id === current} class:bad={error?.id === c.id} role="option" aria-selected={c.id === current} onclick={() => (current = c.id)}>
                <span class="iname">{c.name || "…"}</span>
                <span class="itype">{typeLabel(c.type)}</span>
              </button>
            {:else}
              <p class="muted">{t("code.rc.empty")}</p>
            {/each}
          </div>
          <div class="tools">
            <button class="btn small" onclick={addCurrent} title={t("code.rc.fromCurrentTitle")}>{t("code.rc.fromCurrent")}</button>
            <button class="btn small" onclick={() => add(blankConfig("command", uniqueName(t("code.rc.newName"), draft)))}>{t("code.rc.new")}</button>
            <button class="btn small" onclick={duplicate} disabled={!sel}>{t("code.rc.duplicate")}</button>
            <button class="btn small danger" onclick={remove} disabled={!sel}>{t("common.delete")}</button>
          </div>
        </div>

        <div class="form">
          {#if sel}
            <div class="two">
              <label><span>{t("code.rc.name")}</span><input bind:value={sel.name} spellcheck="false" /></label>
              <label><span>{t("code.rc.type")}</span><Select value={sel.type} options={typeOptions} width="100%" onchange={(v) => (sel.type = v)} /></label>
            </div>
            {#if sel.type === "command"}
              <label><span>{t("code.rc.command")}</span><input class="mono" bind:value={sel.command} placeholder={t("code.rc.commandPh")} spellcheck="false" /></label>
              <label><span>{t("code.rc.debugAs")}</span><Select value={sel.debugAs} options={debugOptions} width="100%" onchange={(v) => (sel.debugAs = v)} /></label>
            {/if}
            {#if targetType}
              <label>
                <span>{t(`code.rc.target.${targetType}` as Key)}</span>
                <input class="mono" bind:value={sel.target} placeholder={t(`code.rc.targetPh.${targetType}` as Key)} spellcheck="false" />
              </label>
            {/if}
            {#if targetType === "python"}
              <label><span>{t("code.rc.python")}</span><input class="mono" bind:value={sel.python} placeholder={t("code.rc.pythonPh")} spellcheck="false" /></label>
            {/if}
            <div class="two">
              <label><span>{t("code.rc.args")}</span><input class="mono" bind:value={sel.args} placeholder={t("code.rc.argsPh")} spellcheck="false" /></label>
              <label><span>{t("code.rc.cwd")}</span><input class="mono" bind:value={sel.cwd} placeholder={t("code.rc.cwdPh")} spellcheck="false" /></label>
            </div>
            <label><span>{t("code.rc.build")}</span><input class="mono" bind:value={sel.build} placeholder={t("code.rc.buildPh")} spellcheck="false" /></label>
            <label><span>{t("code.rc.env")}</span><textarea class="mono" rows="3" value={envText} oninput={(e) => setEnv(e.currentTarget.value)} placeholder="KEY=value" spellcheck="false"></textarea></label>
            {#if error?.id === sel.id}
              <p class="hint err">{t(error.key)}</p>
            {:else if preview}
              <p class="hint"><span class="lbl">{t("code.rc.runs")}</span> <code>{preview}</code></p>
            {:else if sel.type === "command" && !sel.debugAs}
              <p class="hint">{t("code.rc.noDebugHint")}</p>
            {/if}
          {:else}
            <p class="muted center">{t("code.rc.pick")}</p>
          {/if}
        </div>
      </div>

      <div class="foot">
        <div class="where">
          <button class="switch" class:on={inProject} onclick={() => (inProject = !inProject)} role="switch" aria-checked={inProject} aria-label={t("code.rc.inProject", { file: PROJECT_FILE })}><span></span></button>
          <span>{t("code.rc.inProject", { file: PROJECT_FILE })}</span>
        </div>
        <div class="buttons">
          <button class="btn" onclick={close}>{t("common.cancel")}</button>
          <button class="btn primary" onclick={save}>{t("common.save")}</button>
        </div>
      </div>
    </div>
  </div>
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: 100; display: grid; place-items: center; background: var(--scrim); }
  /* No open animation: fading or scaling over the blurred backdrop makes WebKitGTK flash. */
  .sheet { width: min(820px, 94vw); max-height: 90vh; display: flex; flex-direction: column; padding: 20px 22px 18px; border-radius: 28px; background: var(--glass-strong); backdrop-filter: var(--blur); box-shadow: var(--glass-highlight), 0 30px 80px rgba(0, 0, 0, 0.7); outline: none; }
  h2 { margin: 0 0 14px 4px; font-size: 15px; font-weight: 600; }
  .cols { display: grid; grid-template-columns: 230px 1fr; gap: 18px; min-height: 0; flex: 1; }
  .side { display: flex; flex-direction: column; gap: 8px; min-height: 0; }
  .list { flex: 1; min-height: 220px; overflow: auto; padding: 4px; border-radius: 18px; background: var(--recess); box-shadow: var(--recess-shadow); }
  .item { width: 100%; display: flex; flex-direction: column; gap: 1px; padding: 7px 12px; border-radius: 14px; text-align: left; transition: background 0.2s, box-shadow 0.2s; }
  .item:hover:not(.on) { background: rgba(var(--fg-rgb), 0.05); }
  .item.on { background: var(--raised-bg); box-shadow: var(--raised-shadow); }
  .item.bad .iname { color: var(--red); }
  .iname { font-size: 13px; font-weight: 600; color: var(--label); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .itype { font-size: 11px; color: var(--label-3); }
  .tools { display: grid; grid-template-columns: 1fr 1fr; gap: 6px; }
  .btn.small { height: 28px; padding: 0 10px; font-size: 12px; }
  .btn.danger { color: var(--red); }
  .btn:disabled { opacity: 0.4; }
  .form { overflow: auto; min-height: 0; padding-right: 2px; }
  .two { display: grid; grid-template-columns: 1fr 1fr; gap: 10px; }
  label { display: block; margin-bottom: 10px; }
  label > span { display: block; font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; color: var(--label-2); margin: 0 0 5px 4px; }
  label input, label textarea { width: 100%; }
  .mono { font-family: var(--mono); font-size: 12.5px; }
  textarea { display: block; resize: vertical; min-height: 58px; padding: 8px 14px; border: none; border-radius: 16px; color: var(--label); background: var(--recess); box-shadow: var(--recess-shadow); outline: none; }
  .hint { font-size: 12px; color: var(--label-3); margin: 2px 4px 4px; overflow-wrap: anywhere; }
  .hint .lbl { color: var(--label-2); }
  .hint code { font-family: var(--mono); color: var(--label-2); }
  .hint.err { color: var(--red); }
  .muted { color: var(--label-3); font-size: 12px; margin: 8px; }
  .muted.center { text-align: center; margin-top: 60px; }
  .foot { display: flex; align-items: center; justify-content: space-between; gap: 12px; margin-top: 14px; }
  .where { display: flex; align-items: center; gap: 10px; font-size: 12px; color: var(--label-2); }
  .buttons { display: flex; gap: 8px; }
  .switch { position: relative; width: 42px; height: 26px; border-radius: 999px; background: rgba(120, 120, 128, 0.32); transition: background 0.25s; flex-shrink: 0; }
  /* Slides via `left`, not transform (WebKitGTK flash). */
  .switch span { position: absolute; top: 2px; left: 2px; width: 22px; height: 22px; border-radius: 50%; background: #fff; box-shadow: 0 2px 6px rgba(0, 0, 0, 0.35); transition: left 0.35s cubic-bezier(0.34, 1.56, 0.64, 1); }
  .switch.on { background: var(--green); }
  .switch.on span { left: 18px; }
</style>
