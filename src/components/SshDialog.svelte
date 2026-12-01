<script lang="ts">
  // SSH connections (#312): the saved list, the form for one connection, and the folder picker on
  // the server that opens a remote folder as the project.
  import { tick } from "svelte";
  import { ssh, connLabel, connById, browse, saveConnection, deleteConnection, disconnect, configHosts, sshPath, sshParts, type SshConn, type ConfigHost } from "../lib/remote/ssh.svelte";
  import { setRoot } from "../lib/state.svelte";
  import { fsApi, basename, dirname, isRoot, type Entry } from "../lib/api";
  import { openDialog } from "../lib/native";
  import { sshErrorText } from "../lib/fsError";
  import { t } from "../lib/i18n/index.svelte";
  import { ui } from "../lib/ui.svelte";

  let sheet: HTMLDivElement | undefined = $state();
  let hosts = $state<ConfigHost[]>([]);
  // Form
  let form = $state<SshConn>({ id: "", name: "", host: "" });
  let portText = $state("");
  let formError = $state("");
  let saving = $state(false);
  // Folder picker
  let pathInput = $state("");
  let folders = $state<Entry[] | null>(null);
  let browseError = $state("");
  let selected = $state<string | null>(null);

  const view = $derived(ssh.view);
  const unsaved = $derived(hosts.filter((h) => !ssh.conns.some((c) => c.host === h.alias)));

  $effect(() => {
    if (view?.kind === "list") void configHosts().then((h) => (hosts = h));
    if (view) tick().then(() => sheet?.querySelector<HTMLElement>("[data-autofocus]")?.focus() ?? sheet?.focus());
  });

  $effect(() => {
    if (view?.kind !== "edit") return;
    form = { ...view.conn };
    portText = view.conn.port ? String(view.conn.port) : "";
    formError = "";
  });

  $effect(() => {
    if (view?.kind !== "browse") return;
    const path = view.path;
    pathInput = sshParts(path)?.path ?? path;
    folders = null;
    browseError = "";
    selected = null;
    fsApi
      .listDir(path)
      .then((all) => {
        if (ssh.view?.kind === "browse" && ssh.view.path === path) folders = all.filter((e) => e.is_dir);
      })
      .catch((e) => {
        if (ssh.view?.kind === "browse" && ssh.view.path === path) {
          folders = [];
          browseError = String(e);
        }
      });
  });

  function close() {
    ssh.view = null;
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === "Escape") {
      e.preventDefault();
      if (view?.kind === "list") close();
      else ssh.view = { kind: "list" };
    }
  }

  const describe = (c: SshConn) => `${c.user ? c.user + "@" : ""}${c.host}${c.port ? ":" + c.port : ""}`;

  function add(h?: ConfigHost) {
    ssh.view = { kind: "edit", conn: h ? { id: "", name: h.alias, host: h.alias } : { id: "", name: "", host: "" } };
  }

  async function remove(c: SshConn) {
    const ok = await ui.confirm(t("remote.deleteConfirm", { name: connLabel(c) }), describe(c), t("remote.delete"), true);
    if (ok) await deleteConnection(c.id).catch((e) => ui.toast(String(e), "error"));
  }

  async function chooseKey() {
    const f = await openDialog({ directory: false, defaultPath: form.identity || undefined });
    if (typeof f === "string") form.identity = f;
  }

  async function submit() {
    const port = portText.trim() ? Number(portText.trim()) : null;
    if (port !== null && !(Number.isInteger(port) && port > 0 && port < 65536)) {
      formError = t("remote.err.bad_port");
      return;
    }
    saving = true;
    formError = "";
    try {
      const saved = await saveConnection({ ...form, port, name: form.name.trim() || form.host.trim() });
      ssh.view = { kind: "list" };
      // A new connection goes straight on to picking a folder.
      if (!form.id) void browse(saved.id);
    } catch (e) {
      formError = sshErrorText(e);
    } finally {
      saving = false;
    }
  }

  function go(path: string) {
    if (view?.kind === "browse") ssh.view = { kind: "browse", id: view.id, path };
  }

  function goTyped() {
    if (view?.kind !== "browse") return;
    const p = pathInput.trim();
    if (p) go(sshPath(view.id, p.replace(/\\/g, "/")));
  }

  async function goHome() {
    if (view?.kind !== "browse") return;
    // connect() returns the existing connection's info right away.
    const { connect } = await import("../lib/remote/ssh.svelte");
    const info = await connect(view.id).catch(() => null);
    if (info) go(info.home);
  }

  function openHere(path = view?.kind === "browse" ? (selected ?? view.path) : null) {
    if (!path) return;
    close();
    setRoot(path);
  }
</script>

{#if view}
  <div class="backdrop" role="presentation" onmousedown={(e) => e.target === e.currentTarget && close()}>
    <div class="sheet" role="dialog" aria-modal="true" tabindex="-1" bind:this={sheet} onkeydown={onKey}>
      {#if view.kind === "list"}
        <h2>{t("remote.title")}</h2>
        <div class="list">
          {#each ssh.conns as c (c.id)}
            <div class="conn">
              <button class="main" onclick={() => browse(c.id)} title={t("remote.connect")}>
                <span class="dot" class:on={ssh.state[c.id] === "connected"} class:busy={ssh.state[c.id] === "connecting"}></span>
                <span class="text">
                  <span class="name">{connLabel(c)}</span>
                  <span class="sub">{ssh.state[c.id] === "connecting" ? t("remote.connecting") : ssh.error[c.id] || describe(c)}</span>
                </span>
              </button>
              {#if ssh.state[c.id] === "connected"}
                <button class="icon" onclick={() => disconnect(c.id)} title={t("remote.disconnect")} aria-label={t("remote.disconnect")}>
                  <svg width="14" height="14" viewBox="0 0 14 14"><path d="M4 4l6 6M10 4l-6 6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/></svg>
                </button>
              {/if}
              <button class="icon" onclick={() => (ssh.view = { kind: "edit", conn: { ...c } })} title={t("remote.edit")} aria-label={t("remote.edit")}>
                <svg width="14" height="14" viewBox="0 0 14 14"><path d="M9.5 2.5l2 2-6.5 6.5H3v-2z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>
              </button>
              <button class="icon" onclick={() => remove(c)} title={t("remote.delete")} aria-label={t("remote.delete")}>
                <svg width="14" height="14" viewBox="0 0 14 14"><path d="M3 4h8M5.5 4V2.8h3V4M4.2 4l.6 7.2h4.4l.6-7.2" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>
              </button>
            </div>
          {:else}
            <p class="muted">{t("remote.empty")}</p>
          {/each}
        </div>
        {#if unsaved.length}
          <span class="label">{t("remote.fromConfig")}</span>
          <div class="hosts">
            {#each unsaved as h (h.alias)}
              <button class="chip" onclick={() => add(h)} title={h.hostName ?? h.alias}>{h.alias}</button>
            {/each}
          </div>
        {/if}
        <div class="buttons">
          <button class="btn" onclick={close}>{t("common.close")}</button>
          <button class="btn primary" data-autofocus onclick={() => add()}>{t("remote.add")}</button>
        </div>
      {:else if view.kind === "edit"}
        <h2>{view.conn.id ? connLabel(view.conn) : t("remote.add")}</h2>
        <form onsubmit={(e) => { e.preventDefault(); void submit(); }}>
          <label>
            <span>{t("remote.host")}</span>
            <input bind:value={form.host} data-autofocus spellcheck="false" autocomplete="off" placeholder="server.example.com" />
            <small>{t("remote.hostHint")}</small>
          </label>
          <div class="row">
            <label class="grow">
              <span>{t("remote.user")} <em>{t("remote.optional")}</em></span>
              <input bind:value={form.user} spellcheck="false" autocomplete="off" />
            </label>
            <label class="port">
              <span>{t("remote.port")}</span>
              <input bind:value={portText} inputmode="numeric" placeholder="22" spellcheck="false" autocomplete="off" />
            </label>
          </div>
          <label>
            <span>{t("remote.name")} <em>{t("remote.optional")}</em></span>
            <input bind:value={form.name} spellcheck="false" autocomplete="off" placeholder={form.host} />
          </label>
          <label>
            <span>{t("remote.identity")} <em>{t("remote.optional")}</em></span>
            <div class="row">
              <input class="grow" bind:value={form.identity} spellcheck="false" autocomplete="off" placeholder="~/.ssh/id_ed25519" />
              <button type="button" class="btn" onclick={chooseKey}>{t("common.choose")}</button>
            </div>
            <small>{t("remote.identityHint")}</small>
          </label>
          {#if formError}<p class="error">{formError}</p>{/if}
          <div class="buttons">
            <button type="button" class="btn" onclick={() => (ssh.view = { kind: "list" })}>{t("common.cancel")}</button>
            <button type="submit" class="btn primary" disabled={saving || !form.host.trim()}>{t("remote.save")}</button>
          </div>
        </form>
      {:else if view.kind === "browse"}
        <h2>{t("remote.pickFolder", { name: connLabel(connById(view.id), view.id) })}</h2>
        <div class="row nav">
          <button class="icon" onclick={() => go(dirname(view.path))} disabled={isRoot(view.path)} title={t("remote.up")} aria-label={t("remote.up")}>
            <svg width="14" height="14" viewBox="0 0 14 14"><path d="M7 11.5V3M3.5 6.5L7 3l3.5 3.5" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>
          </button>
          <button class="icon" onclick={goHome} title={t("remote.home")} aria-label={t("remote.home")}>
            <svg width="14" height="14" viewBox="0 0 14 14"><path d="M2.5 6.5L7 2.5l4.5 4v5h-3v-3h-3v3h-3z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>
          </button>
          <input class="grow" bind:value={pathInput} spellcheck="false" autocomplete="off" onkeydown={(e) => { if (e.key === "Enter") { e.preventDefault(); goTyped(); } }} />
        </div>
        <div class="folders" role="listbox" aria-label={t("remote.pickFolder", { name: connLabel(connById(view.id), view.id) })}>
          {#if folders === null}
            <p class="muted">{t("common.loading")}</p>
          {:else if browseError}
            <p class="error">{browseError}</p>
          {:else}
            {#each folders as f (f.path)}
              <button class="folder" class:on={selected === f.path} role="option" aria-selected={selected === f.path} onclick={() => (selected = f.path)} ondblclick={() => go(f.path)}>
                <svg width="15" height="14" viewBox="0 0 15 14"><path d="M1.5 3.5a1 1 0 0 1 1-1h3l1.3 1.5h5.7a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-10a1 1 0 0 1-1-1z" fill="none" stroke="currentColor" stroke-width="1.2"/></svg>
                <span>{f.name}</span>
              </button>
            {:else}
              <p class="muted">{t("remote.noFolders")}</p>
            {/each}
          {/if}
        </div>
        <p class="hint">{basename(selected ?? view.path) || (sshParts(selected ?? view.path)?.path ?? "")}</p>
        <div class="buttons">
          <button class="btn" onclick={() => (ssh.view = { kind: "list" })}>{t("remote.back")}</button>
          <button class="btn primary" data-autofocus onclick={() => openHere()} disabled={!!browseError}>{t("remote.openHere")}</button>
        </div>
      {/if}
    </div>
  </div>
{/if}

<style>
  .backdrop { position: fixed; inset: 0; z-index: 100; display: grid; place-items: center; background: var(--scrim); }
  .sheet {
    width: min(560px, calc(100vw - 32px));
    max-height: calc(100vh - 48px);
    display: flex; flex-direction: column;
    padding: 22px 24px 24px;
    border-radius: 28px;
    background: var(--glass-strong);
    backdrop-filter: var(--blur);
    box-shadow: var(--glass-highlight), 0 30px 80px rgba(0, 0, 0, 0.7);
    outline: none;
  }
  h2 { margin: 0 0 16px 4px; font-size: 16px; font-weight: 650; }
  .list { display: flex; flex-direction: column; gap: 2px; padding: 4px; border-radius: 18px; background: var(--well); max-height: 320px; overflow: auto; margin-bottom: 14px; }
  .conn { display: flex; align-items: center; gap: 2px; border-radius: 14px; }
  .conn:hover { background: rgba(var(--fg-rgb), 0.05); }
  .main { flex: 1; min-width: 0; display: flex; align-items: center; gap: 10px; padding: 8px 10px; border-radius: 14px; text-align: left; }
  .text { display: flex; flex-direction: column; min-width: 0; }
  .name { font-size: 13px; font-weight: 600; }
  .sub { font-size: 11.5px; color: var(--label-3); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .dot { flex: none; width: 8px; height: 8px; border-radius: 50%; background: rgba(var(--fg-rgb), 0.2); transition: background 0.2s; }
  .dot.on { background: var(--green); }
  .dot.busy { background: var(--orange, #e0a030); }
  .icon { flex: none; width: 30px; height: 30px; display: grid; place-items: center; border-radius: 10px; color: var(--label-2); }
  .icon:hover:not(:disabled) { background: rgba(var(--fg-rgb), 0.08); color: var(--label); }
  .icon:disabled { opacity: 0.35; }
  .label, label > span { display: block; font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; color: var(--label-2); margin: 0 0 6px 4px; }
  label > span em { font-style: normal; font-weight: 500; text-transform: none; letter-spacing: 0; color: var(--label-3); }
  .hosts { display: flex; flex-wrap: wrap; gap: 6px; margin-bottom: 16px; }
  .chip { padding: 4px 12px; border-radius: 999px; font-size: 12px; background: rgba(var(--fg-rgb), 0.07); color: var(--label-2); }
  .chip:hover { background: rgba(var(--fg-rgb), 0.12); color: var(--label); }
  label { display: block; margin-bottom: 12px; }
  label input { width: 100%; }
  label small { display: block; margin: 5px 4px 0; font-size: 11.5px; color: var(--label-3); }
  .row { display: flex; gap: 8px; align-items: flex-end; }
  .grow { flex: 1; min-width: 0; }
  .port { width: 96px; }
  .nav { align-items: center; margin-bottom: 10px; }
  .folders { flex: 1; min-height: 160px; max-height: 300px; overflow: auto; padding: 4px; border-radius: 18px; background: var(--well); }
  .folder { width: 100%; display: flex; align-items: center; gap: 8px; padding: 6px 10px; border-radius: 10px; text-align: left; font-size: 13px; color: var(--label-2); }
  .folder:hover { background: rgba(var(--fg-rgb), 0.06); }
  .folder.on { background: rgba(var(--fg-rgb), 0.13); color: var(--label); }
  .muted { color: var(--label-3); font-size: 12px; margin: 8px 10px; }
  .hint { font-size: 12px; color: var(--label-3); margin: 8px 4px 14px; min-height: 1em; }
  .error { font-size: 12px; color: var(--red); margin: 4px 4px 12px; white-space: pre-wrap; overflow-wrap: anywhere; }
  .buttons { display: flex; justify-content: flex-end; gap: 8px; }
  .btn:disabled { opacity: 0.4; }
</style>
