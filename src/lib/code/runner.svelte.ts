/** Glue between the UI and projects.ts: current project, running actions, new-project flow. */
import { invoke } from "@tauri-apps/api/core";
import { detectProject, type Action, type Project, TEMPLATES } from "./projects";
import { versionSettings, type VersionSetting } from "./versions";
import { packageAction } from "./packageInput";
import { runCommand, runTask, cancelTask, interruptRun, type TaskState } from "../terminal.svelte";
import { app, activeTab, save, setRoot, openFile, setMode } from "../state.svelte";
import { ui } from "../ui.svelte";
import { fsApi, joinPath, basename } from "../api";
import { onFilesChanged } from "../fsWatch.svelte";
import { t } from "../i18n/index.svelte";
import { ensureTools } from "../tools.svelte";
import { cd, hasUnquotable, q } from "../platform";
import { blockedAsGuest, keptOutOfSession } from "../collab/guard";

export const runner = $state({
  project: null as Project | null,
  /** Language/runtime versions of the current project (see versions.ts). */
  versions: [] as VersionSetting[],
  newProject: false,
  /** Collab guest: the host's Build/Run state, so the Run bar can offer Stop. */
  remoteTask: null as TaskState | null,
});

/**
 * Collab guest: the project shown is the host's (`project`), and actions run on the host's machine
 * (`run`). Set by collab/session.svelte.ts while connected as a guest.
 */
export const runnerRemote = {
  project: null as (() => Project | null) | null,
  run: null as ((a: Action) => void) | null,
  stop: null as (() => void) | null,
  /** Asks the host what the guest's active file can run, after `project` showed what's known. */
  refresh: null as (() => void) | null,
};

/** Opens the New Project dialog (not during a guest session: it would replace the shared project). */
export function openNewProject() {
  if (!blockedAsGuest()) runner.newProject = true;
}

// Editing a project file outside the editor (or git) can change the actions too.
const PROJECT_FILES = new Set(["Cargo.toml", "pyproject.toml", "package.json", "CMakeLists.txt", "settings.gradle.kts", "settings.gradle", "build.gradle.kts", "build.gradle", "build.sbt", "project.scala", "dune-project", "dune-workspace", "dune", "mojoproject.toml", "pixi.toml", "go.mod", "go.work"]);
onFilesChanged((files) => {
  if (files.some((f) => PROJECT_FILES.has(basename(f)))) refreshProject();
});

let seq = 0;
export async function refreshProject() {
  const s = ++seq;
  if (runnerRemote.project) {
    runner.project = runnerRemote.project();
    runner.versions = [];
    runnerRemote.refresh?.();
    return;
  }
  const p = await detectProject(activeTab()?.path ?? null, app.root);
  if (s !== seq) return;
  runner.project = p && withCustomRun(p, activeTab()?.path ?? null);
  const v = await versionSettings(p);
  if (s === seq) runner.versions = v;
}

// ------------------------------------------------------------------ custom run command (#320)

/**
 * What the user set instead of the detected Run: the command and, unless `build` is undefined
 * (stored before #320: only the command was set), the build step before it; "" = none.
 */
interface RunOverride {
  build?: string;
  run: string;
}

/** A lone file keeps its own command: one per folder would also replace how its neighbours run. */
const runKey = (p: Project, file: string | null) => `runCmd:${p.kind === "file" && file ? file : p.root}`;

function readOverride(key: string): RunOverride | null {
  let raw: string | null = null;
  try {
    raw = localStorage.getItem(key);
  } catch {}
  if (!raw) return null;
  try {
    const o = JSON.parse(raw);
    if (o && typeof o.run === "string" && typeof o.build === "string") return { build: o.build, run: o.run };
  } catch {}
  return { run: raw };
}

const hasPlaceholder = (c: string | undefined) => !!c && /\{(file|out)\}/.test(c);

/** Replaces the detected run action with the user's command, keeping the original for "reset". */
function withCustomRun(p: Project, file: string | null): Project {
  // A lone file without a path has no key of its own, and an isolated one doesn't take the folder's.
  const o = p.isolated || (p.kind === "file" && !file) ? null : readOverride(runKey(p, file));
  if (!o) return p;
  const keepBuild = o.build === undefined;
  const pre = keepBuild ? p.run?.pre : o.build!.trim() || undefined;
  return {
    ...p,
    defaultRun: p.run,
    run: {
      id: "run",
      label: t("common.run"),
      cmd: o.run,
      pre,
      // CMake configure belongs to the build step: without one, nothing is built.
      setup: pre ? p.run?.setup : undefined,
      prepare: p.run?.prepare,
      out: p.run?.out,
      shortcut: p.run?.shortcut ?? "Shift+F10",
      usesFile: hasPlaceholder(o.run) || hasPlaceholder(pre) || (keepBuild && !!pre && !!p.run?.usesFile),
    },
  };
}

/** A command as the dialog shows it: the open file and the program built from it as placeholders. */
export function asTemplate(cmd: string | undefined, file: string | null, out: string | undefined): string {
  if (!cmd) return "";
  let s = cmd;
  if (out) s = s.replaceAll(q(out), "{out}");
  if (file) s = s.replaceAll(q(file), "{file}");
  return s;
}

export async function editRunCommand() {
  const p = runner.project;
  if (!p) return;
  // A guest's project is the host's: a command stored here would never run.
  if (runnerRemote.project) return ui.toast(t("code.rb.runCmdOnHost"));
  // It would be stored for the folder and replace how the project's own files run.
  if (p.isolated) return ui.toast(t("code.lang.noCustomRun"));
  const file = activeTab()?.path ?? null;
  if (p.kind === "file" && !file) return;
  const out = p.run?.out ?? p.defaultRun?.out;
  const tpl = (c: string | undefined) => asTemplate(c, file, out);
  const v = await ui.form(t("code.rb.runCmdTitle"), t(out ? "code.rb.runCmdHintOut" : "code.rb.runCmdHint"), [
    { label: t("code.rb.buildField"), value: tpl(p.run?.pre), placeholder: t("code.rb.buildPlaceholder") },
    { label: t("code.rb.runField"), value: tpl(p.run?.cmd), placeholder: t("code.rb.runCmdPlaceholder") },
  ]);
  if (!v) return;
  const [build, run] = v;
  if (!run) return;
  const def = p.defaultRun !== undefined ? p.defaultRun : p.run;
  const key = runKey(p, file);
  try {
    if (build === tpl(def?.pre) && run === tpl(def?.cmd)) localStorage.removeItem(key);
    else localStorage.setItem(key, JSON.stringify({ build, run } satisfies RunOverride));
  } catch {}
  await refreshProject();
}

export async function resetRunCommand() {
  const p = runner.project;
  if (!p) return;
  try {
    localStorage.removeItem(runKey(p, activeTab()?.path ?? null));
  } catch {}
  await refreshProject();
}

// ------------------------------------------------------------------ language versions

/** Lets the user pick a version for one setting and applies it (file edit and/or terminal command). */
export async function chooseVersion(s: VersionSetting) {
  const p = runner.project;
  if (!p) return;
  let opts: Promise<Awaited<ReturnType<VersionSetting["options"]>>> | null = null;
  const v = await ui.prompt(t("code.ver.choose", { label: s.label }), "", s.current ?? "", undefined, async (q) => {
    const all = await (opts ??= s.options());
    const n = q.trim().toLowerCase();
    return n ? all.filter((o) => o.value.toLowerCase().includes(n)) : all;
  });
  // The dialog trims what it returns, so the file's own value (e.g. a range) may come back changed.
  const plain = (x: string | null) => x?.trim().replace(/\s+/g, " ");
  if (!v || plain(v) === plain(s.current)) return;
  try {
    const cmd = await s.apply(v);
    if (cmd) {
      if (!(await ensureTools(p.needs, t("tools.purpose.run")))) return;
      runCommand(cmd, p.root, `${s.label} ${v}`);
      setTimeout(refreshProject, 4000);
    } else if (s.note) ui.toast(t(s.note, { label: s.label, version: v }));
  } catch (e) {
    ui.toast(String(e), "error");
  }
  await refreshProject();
}

async function saveAll() {
  for (const x of app.tabs) {
    if (!x.dirty || !x.path || x.deleted) continue;
    // Large files are only saved by hand (#174).
    if (x.large) ui.toast(t("app.large.notSaved", { name: x.name }));
    else await save(x.id);
  }
}

/** Actions whose output belongs in the Build tab. */
const BUILD_ACTIONS = new Set(["build", "release", "check", "clippy", "jar"]);

/**
 * The project's run/build/test after saving and detecting the project again: a just-saved
 * CMakeLists.txt, package.json or pyproject.toml can change them (e.g. a renamed executable).
 * Other actions (menu entries, ad-hoc ones) come back unchanged.
 */
async function current(a: Action, p: Project): Promise<[Action | null | undefined, Project | null]> {
  const slot = (["run", "build", "test"] as const).find((k) => p[k] === a);
  if (!slot) return [a, p];
  await saveAll();
  await refreshProject();
  const fresh = runner.project;
  return fresh?.root === p.root ? [fresh[slot], fresh] : [a, p];
}

/** `checkedArg`: the ready, shell-safe argument of an `ask` action (Code Together guest); no prompt then. */
export async function runAction(action: Action | null | undefined, checkedArg?: string) {
  if (!action?.cmd || !runner.project) return;
  if (runnerRemote.run) return runnerRemote.run(action);
  if (activeTab()?.large && fileDependent(action)) return ui.toast(t("code.large.noRun"), "error");
  const [a, p] = await current(action, runner.project);
  if (!a?.cmd || !p) return;
  await launch(a, p, () => activeTab()?.path, checkedArg);
}

/** Whether the action's command changes with the file it's started for. */
export const fileDependent = (a: Action) => !!a.usesFile || hasPlaceholder(a.cmd) || hasPlaceholder(a.pre);

/** Code Together host: the project as seen from `file`, without looking at the host's active tab. */
export async function projectFor(file: string | null, workspace: string | null) {
  const p = await detectProject(file, workspace);
  return p && withCustomRun(p, file);
}

/** Code Together host: saves like Run does. False if the text of `file` didn't reach the disk. */
export async function saveForGuestRun(file: string | null) {
  await saveAll();
  const tab = file ? app.tabs.find((x) => x.path === file) : undefined;
  return !tab || (!tab.dirty && !tab.deleted);
}

/**
 * Code Together host: runs an action resolved for a guest. The host keeps its tab, panel and focus.
 * `allowed` is asked right before the start, since installing a missing tool can take a while.
 */
export const runGuestAction = (a: Action, p: Project, file: string | null, guest: { arg?: string; allowed: () => Promise<boolean> }) =>
  launch(a, p, () => file, guest.arg, guest.allowed);

async function launch(a: Action, p: Project, activeFile: () => string | null | undefined, checkedArg?: string, allowed?: () => Promise<boolean>) {
  let cmd = a.cmd!;
  if (a.ask && checkedArg !== undefined) cmd = cmd.replace("{}", () => checkedArg);
  else if (a.ask) {
    const v = await ui.prompt(a.label.replace("…", ""), "", a.ask, undefined, a.suggest);
    if (!v) return;
    let arg = v;
    try {
      if (a.arg) arg = await a.arg(v);
    } catch (e) {
      return ui.toast(e instanceof Error ? e.message : String(e), "error");
    }
    cmd = cmd.replace("{}", () => arg);
  }
  let pre = a.pre;
  // `{file}` in a (custom) command = the file open in the editor; `{out}` = the program built from it.
  if ([cmd, pre].some((c) => c?.includes("{file}"))) {
    const file = activeFile();
    if (!file) return ui.toast(t("code.rb.noFileOpen"), "error");
    // A function: `$&` or `$'` in a file name must not count as a replacement pattern.
    cmd = cmd.replaceAll("{file}", () => q(file));
    pre = pre?.replaceAll("{file}", () => q(file));
  }
  if (a.out) {
    const out = q(a.out);
    cmd = cmd.replaceAll("{out}", () => out);
    pre = pre?.replaceAll("{out}", () => out);
  }
  // Before anything starts: otherwise a build could run and only its program be refused.
  if ([cmd, pre, a.setup?.cmd].some((c) => c && hasUnquotable(c))) return ui.toast(t("code.rb.unsafeName"), "error");
  if (!(await ensureTools([...p.needs, ...(a.needs ?? [])], t("tools.purpose.run")))) return;
  await saveAll();
  // One-time setup (CMake configure) only while its marker is missing, so it's visible when it runs.
  if (a.setup && !(await fsApi.exists(joinPath(p.root, a.setup.unless)))) {
    if (pre) pre = `${a.setup.cmd} && ${pre}`;
    else cmd = `${a.setup.cmd} && ${cmd}`;
  }
  if (allowed && !(await allowed())) return;
  try {
    await a.prepare?.();
  } catch (e) {
    return ui.toast(t("code.lang.copyFailed", { error: e instanceof Error ? e.message : String(e) }), "error");
  }
  const title = `${p.label}: ${a.label.replace("…", "")}`;
  const view = allowed ? { focus: false, background: true } : {};
  if (pre) {
    // Build in the Build tab; the program only starts (in the Run tab) when that succeeded.
    cancelTask("run");
    runTask("build", pre, p.root, t("code.act.build"), { ...view, onExit: (code) => code === 0 && runTask("run", cmd, p.root, title, view) });
  } else if (BUILD_ACTIONS.has(a.id)) runTask("build", cmd, p.root, a.id === "build" ? t("code.act.build") : title, view);
  else if (packageAction(p.kind, a.id)) runCommand(cmd, p.root, title, !allowed, { packageTask: true, ...(allowed ? { background: true } : {}) });
  else if (allowed) runCommand(cmd, p.root, title, false, { background: true });
  else runCommand(cmd, p.root, title);
  // Dependency changes may alter the project (e.g. new scripts).
  if (a.ask) setTimeout(refreshProject, 3000);
}

export const stopRun = () => (runnerRemote.stop ? runnerRemote.stop() : interruptRun());

export async function createProject(templateId: string, parent: string, name: string) {
  const tpl = TEMPLATES.find((x) => x.id === templateId);
  if (!tpl) return;
  const dir = joinPath(parent, name);
  if (await fsApi.exists(dir)) return ui.toast(t("code.existsAlready", { name }), "error");
  if (tpl.id === "empty") {
    await fsApi.createDir(dir);
    runner.newProject = false;
    if (keptOutOfSession(dir)) return;
    setRoot(dir);
    refreshProject();
    return;
  }
  // Templates run `git init` (cargo new does it by itself): not inside a bare repository.
  if (await invoke<boolean>("git_in_bare_repo", { path: dir }).catch(() => false)) return ui.toast(t("git.initBareRepo"), "error");
  const needs = typeof tpl.needs === "function" ? await tpl.needs() : tpl.needs;
  if (!(await ensureTools(needs, t("tools.purpose.create")))) return;
  const plan = await tpl.create(name);
  if (!plan.inParent) {
    await fsApi.createDir(dir);
    for (const [rel, content] of Object.entries(plan.files ?? {})) await fsApi.writeFile(joinPath(dir, rel), content);
  }
  runner.newProject = false;
  // Became a guest meanwhile: an in-parent tool hasn't created anything yet, so don't start it.
  if (plan.inParent ? blockedAsGuest() : keptOutOfSession(dir)) return;
  setMode(tpl.mode ?? "code");
  const cmd = plan.cmds.join(" && ");
  if (cmd) runCommand(plan.inParent ? cmd : `${cd(dir)} && ${cmd}`, plan.inParent ? parent : null, t("code.newProjectTitle", { name }));
  // Open the folder as soon as the project file exists (tools differ in which source files they create).
  for (let i = 0; i < 240; i++) {
    if (i) await new Promise((r) => setTimeout(r, 500));
    const created = await fsApi.exists(joinPath(dir, tpl.marker));
    if (keptOutOfSession(dir)) return;
    if (!created) continue;
    setRoot(dir);
    // Give the tool a moment to write its source files, then open the best candidate.
    for (let j = 0; j < 20; j++) {
      for (const rel of tpl.open) {
        const f = joinPath(dir, rel.replace("{name}", name.toLowerCase().replace(/[-_.]+/g, "_")));
        const found = await fsApi.exists(f);
        if (keptOutOfSession(dir)) return;
        if (found) {
          await openFile(f);
          refreshProject();
          return;
        }
      }
      await new Promise((r) => setTimeout(r, 500));
    }
    refreshProject();
    return;
  }
  ui.toast(t("code.projectNotCreated"), "error");
}
