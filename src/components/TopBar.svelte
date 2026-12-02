<script lang="ts">
  import { app, setMode, openFolder, setRoot, recentFolders } from "../lib/state.svelte";
  import { fsApi } from "../lib/api";
  import { t } from "../lib/i18n/index.svelte";
  import { aheadLabel } from "../lib/git/labels";
  import { git, isGuestGit, guestRefusal, type GuestGitAction, branches, switchBranch, newBranch, pull, push, fetchNow, continueOperation, abortOperation, cloneRepo, publishGitHub, initRepo, connectRemote } from "../lib/git/git.svelte";

  /** Entries a guest would be refused stay visible, disabled, and say why. */
  const allowed = (a: GuestGitAction) => {
    const why = guestRefusal(a);
    return why ? { disabled: true, title: why } : {};
  };

  async function branchMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const b = await branches();
    ui.openMenu(new MouseEvent("contextmenu", { clientX: r.left, clientY: r.bottom + 8 }), [
      ...(git.operation === "rebase"
        ? [{ label: t("git.continueRebase"), action: () => continueOperation(), ...allowed("continue") }, { label: t("git.abortRebase"), action: abortOperation, ...allowed("abort") }, { separator: true, label: "" }]
        : git.operation === "merge"
          ? [{ label: t("git.continueMerge"), action: () => continueOperation(), ...allowed("continue") }, { label: t("git.abortMerge"), action: abortOperation, ...allowed("abort") }, { separator: true, label: "" }]
          : []),
      { label: t("app.newBranch"), action: newBranch, ...allowed("newBranch") },
      { label: t("app.pull") + (git.behind ? t("app.behind", { n: git.behind }) : ""), shortcut: shortcutLabel("git.pull"), action: pull, ...allowed("pull") },
      { label: t("app.fetch"), action: fetchNow, ...allowed("fetch") },
      { label: t("app.push") + (git.ahead ? aheadLabel(git.ahead) : ""), shortcut: shortcutLabel("git.push"), action: push, ...allowed("push") },
      { label: t("app.showChanges"), shortcut: shortcutLabel("git.commit"), action: () => showView("changes") },
      ...(isGuestGit() ? [] : [{ label: git.remoteUrl ? t("app.remoteChange", { url: git.remoteUrl.replace(/^https?:\/\/|^git@/, "").replace(/\.git$/, "") }) : t("app.connectRemote"), action: connectRemote }]),
      { separator: true, label: "" },
      ...b.local.map((n) => ({ label: (n === git.branch ? "✓  " : "     ") + n, action: () => n !== git.branch && switchBranch(n), ...(n === git.branch ? {} : allowed("switch")) })),
      ...(b.remote.length ? [{ separator: true, label: "" }, ...b.remote.map((n) => ({ label: "     " + n, action: () => switchBranch(n, true), ...allowed("switch") }))] : []),
    ]);
  }

  function projectMenu(e: MouseEvent) {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const home = localStorage.getItem("homeDir") ?? "";
    const pretty = (p: string) => (isSshPath(p) ? displayPath(p) : home && p.startsWith(home) ? "~" + p.slice(home.length) : p);
    const recents = recentFolders.filter((f) => f !== app.root).slice(0, 8);
    ui.openMenu(new MouseEvent("contextmenu", { clientX: r.left, clientY: r.bottom + 8 }), [
      { label: t("app.newWindow"), shortcut: shortcutLabel("window.new"), action: () => void newWindow() },
      { separator: true, label: "" },
      { label: t("app.openFolder") + "…", shortcut: shortcutLabel("file.openFolder"), action: openFolder },
      { label: t("remote.open") + "…", action: openManager },
      { label: t("app.newProject") + "…", action: openNewProject },
      { label: t("app.cloneRepo"), action: cloneRepo },
      ...(app.root && !git.repo ? [{ label: t("app.initRepo"), action: initRepo }] : []),
      ...(app.root ? [{ label: t("app.publishGitHub"), action: publishGitHub }] : []),
      ...(recents.length ? [{ separator: true, label: "" }, ...recents.map((f) => ({ label: pretty(f), action: () => openRecent(f) }))] : []),
      ...(app.root ? [{ separator: true, label: "" }, { label: t("app.closeFolder"), action: () => setRoot(null) }] : []),
    ]);
  }
  fsApi.homeDir().then((h) => localStorage.setItem("homeDir", h));

  /** A recent folder; one on an SSH server connects first (#312). */
  async function openRecent(f: string) {
    if (isSshPath(f)) {
      const id = sshParts(f)?.id;
      if (!id || !connById(id)) return ui.toast(t("remote.err.unknown"), "error");
      try {
        await connect(id);
      } catch (e) {
        return ui.toast(t("remote.connectFailed", { name: connLabel(connById(id), id), error: String(e) }), "error");
      }
    }
    if (await fsApi.exists(f)) setRoot(f);
    else ui.toast(t("app.folderGone"), "error");
  }

  /** Asks for a port on the server and forwards it to this computer. */
  async function askForward(id: string) {
    const name = connLabel(connById(id), id);
    const v = await ui.prompt(t("remote.forwardPrompt", { server: name }), "", "3000");
    const port = Number(v);
    if (!v) return;
    if (!Number.isInteger(port) || port < 1 || port > 65535) return ui.toast(t("remote.err.bad_port"), "error");
    try {
      const local = await forwardPort(id, port);
      ui.toast(t("remote.forwarded", { remote: String(port), server: name, local: String(local) }), "info", { label: t("remote.openShort"), run: () => void openUrl(`http://localhost:${local}/`) });
    } catch (err) {
      ui.toast(t("remote.forwardFailed", { error: sshErrorText(err) }), "error");
    }
  }

  // The project's SSH connection: a chip with its state next to the folder name.
  const sshRoot = $derived(isSshPath(app.root) ? sshParts(app.root) : null);
  async function sshMenu(e: MouseEvent) {
    if (!sshRoot) return;
    const id = sshRoot.id;
    const up = ssh.state[id] === "connected";
    const at = below(e);
    await refreshForwards(id);
    const forwards = ssh.forwards[id] ?? [];
    ui.openMenu(at, [
      up ? { label: t("remote.disconnect"), action: () => void disconnect(id) } : { label: t("remote.reconnect"), action: () => void connect(id).catch((err) => ui.toast(t("remote.connectFailed", { name: connLabel(connById(id), id), error: String(err) }), "error")) },
      { label: t("remote.manage"), action: openManager },
      { separator: true, label: "" },
      { label: t("remote.forward"), action: () => void askForward(id), disabled: !up },
      ...forwards.flatMap((f) => [
        { label: t("remote.openForward", { remote: String(f.remote), local: String(f.local) }), action: () => void openUrl(`http://localhost:${f.local}/`) },
        { label: t("remote.stopForward", { remote: String(f.remote) }), action: () => void stopForward(id, f.remote) },
      ]),
      { separator: true, label: "" },
      { label: t("app.closeFolder"), action: () => setRoot(null) },
    ]);
  }
  import { ui } from "../lib/ui.svelte";
  import { report } from "../lib/report.svelte";
  import { MODES } from "../lib/modes";
  import { shortcutLabel, withShortcut } from "../lib/commands.svelte";
  import { newWindow } from "../lib/windowActions";
  import { basename } from "../lib/api";
  import { openNewProject } from "../lib/code/runner.svelte";
  import { settings } from "../lib/settings.svelte";
  import { collab } from "../lib/collab/collab.svelte";
  import { share } from "../lib/collab/share.svelte";
  import { focusTerm } from "../lib/terminal.svelte";
  import { showView, toggleView, isShown, toggleZone, zoneShown } from "../lib/layout.svelte";
  import { ssh, isSshPath, sshParts, displayPath, connById, connLabel, connect, disconnect, openManager, refreshForwards, forwardPort, stopForward } from "../lib/remote/ssh.svelte";
  import { openUrl } from "../lib/native";
  import { sshErrorText } from "../lib/fsError";

  function toggleTerminalPanel() {
    toggleView("terminal");
    if (isShown("terminal")) requestAnimationFrame(() => focusTerm());
  }

  const activeIndex = $derived(MODES.findIndex((m) => m.id === app.mode));

  const below = (e: MouseEvent, alignRight = false) => {
    const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
    return new MouseEvent("contextmenu", { clientX: alignRight ? r.right - 240 : r.left, clientY: r.bottom + 8 });
  };

  // Narrow window: the mode switcher becomes a pill with a menu …
  function modeMenu(e: MouseEvent) {
    ui.openMenu(below(e), MODES.map((m) => ({
      label: (m.id === app.mode ? "✓  " : "     ") + m.label,
      shortcut: shortcutLabel(`mode.${m.id}`),
      action: () => setMode(m.id),
    })));
  }

  // … and the round buttons on the right move into a "more" menu (settings stays).
  function moreMenu(e: MouseEvent) {
    ui.openMenu(below(e, true), [
      { label: t("commands.group.terminal"), shortcut: shortcutLabel("terminal.toggle"), action: toggleTerminalPanel },
      { label: t("app.collab"), action: () => (collab.open = !collab.open) },
      { label: t("app.report.button"), action: () => (report.open = true) },
      { label: t("app.help"), shortcut: shortcutLabel("app.help"), action: () => (ui.help = !ui.help) },
      { label: t("app.settings"), action: () => (settings.open = !settings.open) },
    ]);
  }
</script>

<header class="topbar">
  <div class="left">
    <button class="ghost" title={withShortcut(t("app.sidebar"), "app.sidebar")} class:on={zoneShown("left")} onclick={() => toggleZone("left")} aria-label={t("app.sidebar")}>
      <svg width="16" height="16" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.3"/><line x1="6" y1="2.5" x2="6" y2="13.5" stroke="currentColor" stroke-width="1.3"/></svg>
    </button>
    <button class="title" onclick={projectMenu} title={app.root ? displayPath(app.root) : t("app.openFolder")}>
      <span class="name">{collab.role === "guest" && collab.status === "connected" ? t("app.hostSuffix", { name: share.hostRoot || t("app.project") }) : app.root ? basename(app.root) : t("app.noFolder")}</span>
      <svg width="9" height="9" viewBox="0 0 10 10"><path d="M2.5 3.8L5 6.3l2.5-2.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>
    </button>
    {#if sshRoot}
      <button class="ssh" class:off={ssh.state[sshRoot.id] !== "connected"} class:busy={ssh.state[sshRoot.id] === "connecting"} onclick={sshMenu} title={ssh.error[sshRoot.id] || t("remote.status", { name: connLabel(connById(sshRoot.id), sshRoot.id) })}>
        <span class="dot"></span>
        <span>{t("remote.status", { name: connLabel(connById(sshRoot.id), sshRoot.id) })}</span>
      </button>
    {/if}
    {#if git.repo && git.branch}
      <button class="branch" onclick={branchMenu} title={t("app.branchTitle")}>
        <svg width="12" height="12" viewBox="0 0 16 16"><circle cx="4" cy="3.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="4" cy="12.5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.4"/><circle cx="12" cy="5" r="1.8" fill="none" stroke="currentColor" stroke-width="1.4"/><path d="M4 5.3v5.4M12 6.8c0 3-4 2.5-7.2 4.4" fill="none" stroke="currentColor" stroke-width="1.4"/></svg>
        <span>{git.branch}{git.operation === "rebase" ? t("git.rebasing") : git.operation === "merge" ? t("git.merging") : ""}</span>
        {#if git.ahead}<span class="ab">↑{git.ahead}</span>{/if}
        {#if git.behind}<span class="ab">↓{git.behind}</span>{/if}
        {#if git.changes.length}<span class="dirty"></span>{/if}
      </button>
    {/if}
    <span class="divider extra"></span>
    <button class="ghost extra" title={withShortcut(t("app.openFolder"), "file.openFolder")} onclick={openFolder} aria-label={t("app.openFolder")}>
      <svg width="15" height="14" viewBox="0 0 15 14"><path d="M1.5 3.5a1 1 0 0 1 1-1h3l1.3 1.5h5.7a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1h-10a1 1 0 0 1-1-1z" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>
    </button>
    <button class="ghost extra" title={t("app.newProject")} onclick={openNewProject} aria-label={t("app.newProject")}>
      <svg width="14" height="14" viewBox="0 0 14 14"><path d="M7 2.5v9M2.5 7h9" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>
    </button>
  </div>

  <button class="mode-pill" onclick={modeMenu} title={MODES.map((m) => withShortcut(m.label, `mode.${m.id}`)).join(" · ")}>
    <span>{MODES[activeIndex]?.label}</span>
    <svg width="9" height="9" viewBox="0 0 10 10"><path d="M2.5 3.8L5 6.3l2.5-2.5" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>
  </button>
  <div class="segmented" role="tablist" style="--count: {MODES.length}">
    <div class="thumb" style="--index: {activeIndex}"></div>
    {#each MODES as m (m.id)}
      <button role="tab" aria-selected={app.mode === m.id} class:active={app.mode === m.id} title={withShortcut(m.label, `mode.${m.id}`)} onclick={() => setMode(m.id)}>
        {m.label}
      </button>
    {/each}
  </div>

  <div class="right">
    <button class="ghost help wide" class:on={isShown("terminal")} title={t("code.rb.toggleTerminal")} onclick={toggleTerminalPanel} aria-label="Terminal">
      <svg width="16" height="16" viewBox="0 0 16 16"><rect x="1.5" y="2.5" width="13" height="11" rx="2.5" fill="none" stroke="currentColor" stroke-width="1.3"/><path d="M4.5 6.2l2 1.8-2 1.8M8 10h3.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>
    </button>
    <button class="ghost help collab" class:wide={!collab.role && !collab.requests.length} class:on={collab.open} class:live={!!collab.role} title={t("app.collab")} onclick={() => (collab.open = !collab.open)} aria-label={t("app.collab")}>
      {#if collab.role && collab.participants.length > 1}
        <span class="faces">
          {#each collab.participants.slice(0, 3) as p (p.peer)}<span class="face" style="background: {p.color}">{p.name.slice(0, 1).toUpperCase()}</span>{/each}
        </span>
      {:else}
        <svg width="18" height="16" viewBox="0 0 20 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><circle cx="7" cy="5" r="2.6"/><path d="M2 14c.6-2.7 2.6-4.2 5-4.2s4.4 1.5 5 4.2"/><circle cx="14.2" cy="5.6" r="2.1"/><path d="M13.4 9.9c2.1-.2 3.9 1.1 4.6 3.6"/></svg>
      {/if}
      {#if collab.requests.length}<span class="badge">{collab.requests.length}</span>{/if}
    </button>
    <button class="ghost help gear" class:on={settings.open} title={t("app.settings")} onclick={() => (settings.open = !settings.open)} aria-label={t("app.settings")}>
      <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/></svg>
    </button>
    <button class="ghost help wide" class:on={report.open} title={t("app.report.button")} onclick={() => (report.open = true)} aria-label={t("app.report.button")}>
      <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/><path d="M12 7v4"/><path d="M12 14h.01"/></svg>
    </button>
    <button class="ghost help wide" class:on={ui.help} title={withShortcut(t("help.cheatSheet"), "app.help")} onclick={() => (ui.help = !ui.help)} aria-label={t("app.help")}>?</button>
    <button class="ghost help more" title={t("code.rb.more")} onclick={moreMenu} aria-label={t("code.rb.more")}>
      <svg width="16" height="4" viewBox="0 0 16 4"><circle cx="2" cy="2" r="1.6" fill="currentColor"/><circle cx="8" cy="2" r="1.6" fill="currentColor"/><circle cx="14" cy="2" r="1.6" fill="currentColor"/></svg>
    </button>
  </div>
</header>

<style>
  .topbar {
    height: 58px;
    flex-shrink: 0;
    display: grid;
    /* minmax(0, …) lets the side columns shrink below their content so the left pill
       truncates instead of colliding with the mode switcher in narrow windows. */
    grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
    column-gap: 12px;
    align-items: center;
    padding: 0 4px;
  }
  .left, .right { display: flex; align-items: center; gap: 8px; }
  .left {
    justify-self: start;
    min-width: 0;
    max-width: 100%;
    padding: 4px;
    border-radius: 999px;
    background: var(--glass);
    box-shadow: var(--glass-highlight), 0 6px 20px rgba(0, 0, 0, 0.4);
  }
  .right { justify-content: flex-end; gap: 10px; min-width: 0; }
  .left > *, .right > * { flex-shrink: 0; }
  .left > .title, .left > .branch { flex-shrink: 1; min-width: 0; }
  .title .name { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .title svg { flex-shrink: 0; }
  .title { display: flex; align-items: center; gap: 6px; height: 32px; padding: 0 10px; border-radius: 999px; font-weight: 600; font-size: 13px; color: var(--label); transition: background 0.15s; }
  .title:hover { background: var(--fill-hover); }
  .title svg { color: var(--label-3); }
  .branch { display: flex; align-items: center; gap: 6px; height: 32px; padding: 0 10px; border-radius: 999px; font-size: 12.5px; color: var(--label-2); max-width: 220px; transition: background 0.15s; }
  .branch:hover { background: var(--fill-hover); color: var(--label); }
  .ssh { display: flex; align-items: center; gap: 6px; height: 32px; padding: 0 10px; border-radius: 999px; font-size: 12.5px; color: var(--label-2); max-width: 200px; flex-shrink: 1; min-width: 0; transition: background 0.15s; }
  .ssh:hover { background: var(--fill-hover); color: var(--label); }
  .ssh span:not(.dot) { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .ssh .dot { flex: none; width: 7px; height: 7px; border-radius: 50%; background: var(--green); }
  .ssh.off .dot { background: var(--red); }
  .ssh.busy .dot { background: var(--orange, #e0a030); }
  .branch span:not(.ab):not(.dirty) { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .branch .ab { font-size: 11px; color: var(--accent); }
  .branch .dirty { width: 6px; height: 6px; border-radius: 50%; background: var(--accent); flex-shrink: 0; }
  .divider { width: 1px; height: 16px; background: rgba(var(--fg-rgb), 0.09); }
  .ghost {
    width: 32px;
    height: 32px;
    display: grid;
    place-items: center;
    border-radius: 50%;
    color: var(--label-2);
    transition: background 0.12s, color 0.12s;
  }
  .ghost:hover { background: var(--fill-hover); color: var(--label); }
  .help {
    width: 40px;
    height: 40px;
    font-weight: 700;
    font-size: 15px;
    color: var(--label);
    background: var(--glass);
    box-shadow: var(--glass-highlight), 0 6px 20px rgba(0, 0, 0, 0.4);
  }
  .help:hover { background: var(--glass-strong); }
  .help.on { background: rgba(var(--fg-rgb), 0.18); color: var(--label); }
  .collab { position: relative; width: auto; min-width: 40px; padding: 0 9px; border-radius: 999px; gap: 6px; display: flex; align-items: center; justify-content: center; }
  .collab.live::after { content: ""; position: absolute; right: 3px; bottom: 3px; width: 8px; height: 8px; border-radius: 50%; background: var(--green); box-shadow: 0 0 0 2px var(--glass-strong); }
  .faces { display: flex; }
  .face { width: 24px; height: 24px; margin-left: -7px; border-radius: 50%; display: grid; place-items: center; font-size: 10px; font-weight: 700; color: #111; box-shadow: 0 0 0 2px var(--glass-strong); }
  .face:first-child { margin-left: 0; }
  .badge { position: absolute; top: -3px; right: -3px; min-width: 16px; height: 16px; padding: 0 4px; border-radius: 999px; background: var(--red); color: #fff; font-size: 10px; font-weight: 700; display: grid; place-items: center; }

  .segmented {
    position: relative;
    display: grid;
    grid-template-columns: repeat(var(--count), 1fr);
    padding: 4px;
    border-radius: 999px;
    background: var(--glass);
    box-shadow: var(--glass-highlight), 0 8px 24px rgba(0, 0, 0, 0.45);
    width: calc(var(--count) * clamp(84px, 9vw, 104px));
  }
  .segmented::before {
    content: "";
    position: absolute;
    inset: 4px;
    border-radius: 999px;
    background: var(--recess);
    box-shadow: var(--recess-shadow);
  }
  .thumb {
    position: absolute;
    top: 4px;
    bottom: 4px;
    width: calc((100% - 8px) / var(--count));
    /* Animating `left` instead of `transform`: WebKitGTK flashes a stale frame when an
       accelerated transform transition ends. */
    left: calc(4px + var(--index) * (100% - 8px) / var(--count));
    border-radius: 999px;
    background: linear-gradient(180deg, rgba(var(--fg-rgb), 0.2), rgba(var(--fg-rgb), 0.12));
    box-shadow: inset 0 1px 0 rgba(var(--hl-rgb), 0.18), 0 4px 12px rgba(0, 0, 0, 0.45);
    transition: left 0.3s cubic-bezier(0.3, 0.9, 0.3, 1);
  }
  .segmented button {
    position: relative;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    padding: 0 6px;
    z-index: 1;
    height: 32px;
    font-size: 13px;
    font-weight: 500;
    color: var(--label-2);
    transition: color 0.2s;
  }
  .segmented button.active { color: var(--label); font-weight: 600; }

  /* ---- Liquid Glass: the track keeps the regular look; the moving thumb becomes a small
     slab of thick glass: dark glossy core, clear rim with specular hits, a bright lower lip
     where light leaves the glass, and light falling through onto the track below it. ---- */
  :global(:root[data-material="liquid"]) .thumb {
    top: 2px;
    bottom: 2px;
    background:
      linear-gradient(180deg, rgba(255, 255, 255, 0.14) 0%, rgba(255, 255, 255, 0.04) 46%, rgba(255, 255, 255, 0) 54%, rgba(255, 255, 255, 0.06) 100%),
      linear-gradient(180deg, #2e2e33, #1b1b1f);
    box-shadow:
      /* rim: bright outer surface, clear body, dark seam where it meets the core */
      inset 0 0 0 1px rgba(255, 255, 255, 0.3),
      inset 0 1.5px 0.5px 0 rgba(255, 255, 255, 0.9),
      inset 0 -2px 1px 0 rgba(255, 255, 255, 0.7),
      inset 0 -6px 7px -3px rgba(255, 255, 255, 0.28),
      inset 0 5px 5px -4px rgba(255, 255, 255, 0.3),
      inset 0 0 0 4.5px rgba(150, 150, 165, 0.2),
      inset 0 0 0 5.5px rgba(0, 0, 0, 0.5),
      /* edge against air, contact shadow, depth */
      0 0 0 1px rgba(0, 0, 0, 0.6),
      0 2px 3px rgba(0, 0, 0, 0.5),
      0 8px 16px -4px rgba(0, 0, 0, 0.7);
    transition: left 0.55s cubic-bezier(0.34, 1.45, 0.5, 1);
  }
  /* Specular hits on the rim. */
  :global(:root[data-material="liquid"]) .thumb::before {
    content: "";
    position: absolute;
    inset: 0;
    border-radius: inherit;
    padding: 5px;
    background:
      radial-gradient(34px 7px at 22% 0%, rgba(255, 255, 255, 0.95), transparent 70%),
      radial-gradient(7px 14px at 2% 50%, rgba(255, 255, 255, 0.5), transparent 70%),
      radial-gradient(50px 7px at 62% 100%, rgba(255, 255, 255, 0.8), transparent 70%),
      radial-gradient(7px 14px at 98% 55%, rgba(255, 255, 255, 0.4), transparent 70%);
    /* Rim only. Order matters: the `mask` shorthand resets the composite in WebKit. */
    -webkit-mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000 0 0);
    mask: linear-gradient(#000 0 0) content-box, linear-gradient(#000 0 0);
    -webkit-mask-composite: xor;
    mask-composite: exclude;
  }
  /* Light passing through the glass, landing on the track just below it. */
  :global(:root[data-material="liquid"]) .thumb::after {
    content: "";
    position: absolute;
    left: 16%;
    right: 16%;
    bottom: -5px;
    height: 8px;
    border-radius: 50%;
    background: radial-gradient(50% 50% at 50% 40%, rgba(225, 230, 245, 0.35), rgba(225, 230, 245, 0));
    filter: blur(2px);
  }
  :global(:root[data-material="liquid"]) .segmented button.active { color: #fff; text-shadow: 0 1px 2px rgba(0, 0, 0, 0.5); }

  /* Light: a bright, milky glass knob – white core, clear rim with a soft grey seam. */
  :global(:root[data-material="liquid"][data-theme="light"]) .thumb {
    background:
      linear-gradient(180deg, rgba(255, 255, 255, 0.9) 0%, rgba(255, 255, 255, 0.4) 46%, rgba(255, 255, 255, 0.15) 54%, rgba(255, 255, 255, 0.5) 100%),
      linear-gradient(180deg, #f7f7fa, #e4e5ec);
    box-shadow:
      inset 0 0 0 1px rgba(255, 255, 255, 0.95),
      inset 0 1.5px 0.5px 0 #fff,
      inset 0 -2px 1px 0 #fff,
      inset 0 -6px 7px -3px rgba(255, 255, 255, 0.9),
      inset 0 0 0 4.5px rgba(205, 208, 222, 0.45),
      inset 0 0 0 5.5px rgba(120, 125, 150, 0.28),
      0 0 0 1px rgba(30, 30, 60, 0.16),
      0 2px 3px rgba(30, 30, 60, 0.14),
      0 8px 16px -4px rgba(30, 30, 60, 0.28);
  }
  :global(:root[data-material="liquid"][data-theme="light"]) .thumb::after {
    background: radial-gradient(50% 50% at 50% 40%, rgba(255, 255, 255, 1), rgba(255, 255, 255, 0));
  }
  :global(:root[data-material="liquid"][data-theme="light"]) .segmented button.active { color: #1d1d1f; text-shadow: 0 1px 0 rgba(255, 255, 255, 0.8); }

  .mode-pill {
    display: none;
    align-items: center;
    gap: 7px;
    height: 40px;
    padding: 0 16px 0 18px;
    border-radius: 999px;
    font-size: 13px;
    font-weight: 600;
    color: var(--label);
    background: var(--glass);
    box-shadow: var(--glass-highlight), 0 8px 24px rgba(0, 0, 0, 0.45);
    white-space: nowrap;
  }
  .mode-pill:hover { background: var(--glass-strong); }
  .mode-pill svg { color: var(--label-3); flex-shrink: 0; }
  .more { display: none; }

  /* Narrower windows: things fold away step by step instead of overlapping. */
  @media (max-width: 1100px) {
    .extra { display: none; }
  }
  @media (max-width: 900px) {
    .right > .wide { display: none; }
    .more { display: grid; }
  }
  @media (max-width: 760px) {
    .branch span:not(.ab):not(.dirty) { display: none; }
  }
  @media (max-width: 860px) {
    .segmented { display: none; }
    .mode-pill { display: flex; }
    .topbar { column-gap: 8px; }
  }
  @media (max-width: 440px) {
    .right > .gear { display: none; }
  }
  @media (max-width: 520px) {
    .branch { display: none; }
    /* Too narrow to keep the mode pill centred: the project name gets the room instead. */
    .topbar { grid-template-columns: minmax(0, 1fr) auto auto; column-gap: 6px; }
    .right { gap: 6px; }
    .title { padding: 0 8px; }
    .mode-pill { padding: 0 12px 0 14px; }
  }
</style>
