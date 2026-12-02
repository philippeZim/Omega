/**
 * Run configurations (#321): named, typed ways to run and debug a project, next to the automatic
 * "Current file". Stored in Omega per project folder, or (if the user wants) in .omega/run.json.
 */
import { invoke } from "@tauri-apps/api/core";
import { fsApi, joinPath, basename, isAbsolute } from "../api";
import { q, runIsRemote, runRel, unlessExists, validEnvName, withEnv } from "../platform";
import type { ToolId } from "../tools.svelte";
import type { Key } from "../i18n/index.svelte";
import { TSX_DLX, cmakeConfigure, type Project } from "./projects";
import { goPrefix, goRunTarget } from "./go";
import { ocamlShellPrefix } from "./ocamlTools";
import { effectiveLang } from "./langOverride.svelte";

export type DebugType = "python" | "node" | "native" | "go" | "java" | "scala" | "ocaml" | "mojo";
export type ConfigType = DebugType | "command";
export const DEBUG_TYPES: DebugType[] = ["python", "node", "native", "go", "java", "scala", "ocaml", "mojo"];
export const CONFIG_TYPES: ConfigType[] = [...DEBUG_TYPES, "command"];

export interface RunConfig {
  id: string;
  name: string;
  type: ConfigType;
  /**
   * What runs, relative to the project folder: Python script or module, Node file, native program,
   * Go package or file, Java/Scala file or main class, OCaml file or dune executable, Mojo file.
   * For a command, what Debug starts (with `debugAs`).
   */
  target: string;
  /** Program arguments, in shell syntax. */
  args: string;
  /** Working folder relative to the project folder ("" = the project folder). */
  cwd: string;
  env: Record<string, string>;
  /** Shell command run first in the Build tab, for Run and Debug ("" = none). */
  build: string;
  /** Type "command": the shell command Run starts. */
  command: string;
  /** Type "command": how Debug starts the program; "" = Debug is off. */
  debugAs: DebugType | "";
  /** Python: the interpreter ("" = uv, i.e. the project's environment). */
  python: string;
}

export const PROJECT_FILE = ".omega/run.json";
const localKey = (root: string) => `runConfigs:${root}`;
const selectedKey = (root: string) => `runConfig:${root}`;

export const runConfigs = $state({
  /** The project folder the list belongs to. */
  root: null as string | null,
  list: [] as RunConfig[],
  /** Id of the selected configuration; "" = Current file. */
  selected: "",
  /** The list lives in .omega/run.json (it exists) instead of Omega's storage. */
  inProject: false,
  /** Bumped on every change, so dependants refresh. */
  version: 0,
  /** The editor dialog, while open: which configuration to show, or to add one from the current file. */
  editor: null as null | { select?: string; add?: "current" | "blank" },
});

export function openRunConfigs(opts: { select?: string; add?: "current" | "blank" } = {}) {
  if (runConfigs.root) runConfigs.editor = opts;
}

export const selectedConfig = (): RunConfig | null => runConfigs.list.find((c) => c.id === runConfigs.selected) ?? null;

export function blankConfig(type: ConfigType = "command", name = ""): RunConfig {
  return { id: newId(), name, type, target: "", args: "", cwd: "", env: {}, build: "", command: "", debugAs: "", python: "" };
}

const newId = () => Math.random().toString(36).slice(2, 10);
const str = (v: unknown) => (typeof v === "string" ? v : "");

/** A configuration as read from storage or a hand-edited file; null if it isn't one. */
export function normalize(raw: unknown): RunConfig | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as Record<string, unknown>;
  const type = CONFIG_TYPES.includes(r.type as ConfigType) ? (r.type as ConfigType) : null;
  const name = str(r.name).trim();
  if (!type || !name) return null;
  const env: Record<string, string> = {};
  if (r.env && typeof r.env === "object") for (const [k, v] of Object.entries(r.env)) if (validEnvName(k) && typeof v === "string") env[k] = v;
  const debugAs = DEBUG_TYPES.includes(r.debugAs as DebugType) ? (r.debugAs as DebugType) : "";
  return { id: str(r.id) || newId(), name, type, target: str(r.target), args: str(r.args), cwd: str(r.cwd), env, build: str(r.build), command: str(r.command), debugAs, python: str(r.python) };
}

const parseList = (text: string | null): RunConfig[] => {
  if (!text) return [];
  try {
    const j = JSON.parse(text);
    const arr = Array.isArray(j) ? j : j?.configurations;
    return Array.isArray(arr) ? arr.map(normalize).filter((c): c is RunConfig => !!c) : [];
  } catch {
    return [];
  }
};

function local(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}
function setLocal(key: string, value: string | null) {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {}
}

let loadSeq = 0;
/** Loads the configurations of a project folder (null: none open). */
export async function loadRunConfigs(root: string | null) {
  const s = ++loadSeq;
  if (!root) {
    Object.assign(runConfigs, { root: null, list: [], selected: "", inProject: false });
    runConfigs.version++;
    return;
  }
  const file = joinPath(root, PROJECT_FILE);
  const inProject = await fsApi.exists(file).catch(() => false);
  const list = parseList(inProject ? await fsApi.readFile(file).catch(() => null) : local(localKey(root)));
  if (s !== loadSeq) return;
  const sel = local(selectedKey(root)) ?? "";
  Object.assign(runConfigs, { root, list, inProject, selected: list.some((c) => c.id === sel) ? sel : "" });
  runConfigs.version++;
}

const serialize = (list: RunConfig[]) => JSON.stringify({ configurations: list }, null, 2) + "\n";

/** Stores the list where it lives (or moves it: `inProject` changes between Omega and the file). */
export async function saveRunConfigs(list: RunConfig[], inProject = runConfigs.inProject) {
  const root = runConfigs.root;
  if (!root) return;
  const file = joinPath(root, PROJECT_FILE);
  if (inProject) {
    await fsApi.createDir(joinPath(root, ".omega")).catch(() => {});
    await fsApi.writeFile(file, serialize(list));
    setLocal(localKey(root), null);
  } else {
    setLocal(localKey(root), list.length ? serialize(list) : null);
    if (runConfigs.inProject) await fsApi.remove(file).catch(() => {});
  }
  runConfigs.list = list;
  runConfigs.inProject = inProject;
  if (!list.some((c) => c.id === runConfigs.selected)) selectRunConfig("");
  runConfigs.version++;
}

export function selectRunConfig(id: string) {
  runConfigs.selected = id;
  if (runConfigs.root) setLocal(selectedKey(runConfigs.root), id || null);
  runConfigs.version++;
}

// ------------------------------------------------------------------ what a configuration means

/** Python: a target ending in .py (or with a slash) is a script, anything else a module. */
export const pythonModule = (target: string) => !/\.pyw?$/i.test(target) && !target.includes("/") && !target.includes("\\");
/** Java / Scala: a source file, else a main class. */
export const jvmMainClass = (target: string) => !/\.(java|scala|sc)$/i.test(target);
const isTs = (f: string) => /\.[cm]?tsx?$/i.test(f);

/** The debugger a configuration uses; null = no Debug. */
export const debuggerOf = (c: RunConfig): DebugType | null => (c.type === "command" ? c.debugAs || null : c.type);

/** What's missing before the configuration can run; null when it can. */
export function problem(c: RunConfig): Key | null {
  if (!c.name.trim()) return "code.rc.needName";
  if (c.type === "command" ? !c.command.trim() : !c.target.trim() && c.type !== "go") return c.type === "command" ? "code.rc.needCommand" : "code.rc.needTarget";
  if (c.type === "command" && c.debugAs && !c.target.trim() && c.debugAs !== "go") return "code.rc.needDebugTarget";
  return null;
}

export function absIn(root: string, p: string): string {
  if (isAbsolute(p)) return p;
  const rel = p.replace(/^(\.\/)+/, "").replace(/\/+$/, "");
  return !rel || rel === "." ? root : joinPath(root, rel);
}

/** Splits arguments like a POSIX shell does (quotes and backslashes), for the debugger. */
export function splitArgs(s: string): string[] {
  const out: string[] = [];
  let cur = "", has = false, quote: "'" | '"' | null = null;
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (quote === "'") {
      if (c === "'") quote = null;
      else cur += c;
    } else if (quote === '"') {
      if (c === '"') quote = null;
      else if (c === "\\" && i + 1 < s.length && '"\\$`'.includes(s[i + 1])) cur += s[++i];
      else cur += c;
    } else if (c === "'" || c === '"') {
      quote = c;
      has = true;
    } else if (c === "\\" && i + 1 < s.length) {
      cur += s[++i];
      has = true;
    } else if (/\s/.test(c)) {
      if (cur || has) out.push(cur);
      cur = "";
      has = false;
    } else cur += c;
  }
  if (cur || has) out.push(cur);
  return out;
}

const which = (c: string) => invoke<string | null>("which_cmd", { cmd: c }).catch(() => null);

/**
 * How Run starts a configuration: a shell command for the Run tab, or `viaDebugger` for Java and
 * Scala (the JVM needs the language server's classpath, so it starts like Debug, without breakpoints).
 */
export async function runCommandOf(c: RunConfig, root: string): Promise<{ cmd: string; needs: ToolId[] } | { viaDebugger: true }> {
  // Paths are relative to the project: from another working folder they go in absolute.
  const elsewhere = !!c.cwd.trim() && absIn(root, c.cwd.trim()) !== root;
  const raw = c.target.trim();
  const target = elsewhere && raw && !isAbsolute(raw) && !(c.type === "python" && pythonModule(raw)) ? absIn(root, raw) : raw;
  const args = c.args.trim() ? ` ${c.args.trim()}` : "";
  const env = (cmd: string) => withEnv(c.env, cmd);
  switch (c.type) {
    case "command":
      return { cmd: env(c.command.trim()), needs: [] };
    case "python": {
      // A server without uv still runs a script with its own Python (#314).
      const own = c.python.trim() ? q(c.python.trim()) : runIsRemote() && !(await which("uv")) && (await which("python3")) ? "python3" : null;
      const what = pythonModule(target) ? `-m ${q(target)}` : q(target);
      return { cmd: env(`${own ?? "uv run python"} ${what}${args}`), needs: own ? [] : ["uv"] };
    }
    case "node": {
      if (!isTs(target)) return { cmd: env(`node ${q(target)}${args}`), needs: ["node"] };
      const tsx = (await fsApi.exists(joinPath(root, "node_modules/.bin/tsx"))) ? "pnpm exec tsx" : TSX_DLX;
      return { cmd: env(`${tsx} ${q(target)}${args}`), needs: ["node", "pnpm"] };
    }
    case "native":
      return { cmd: env(`${isAbsolute(target) ? q(target) : runRel(target.replace(/^\.\//, ""))}${args}`), needs: [] };
    case "go":
      return { cmd: env(`${await goPrefix()}go run ${q(target || (elsewhere ? root : "."))}${args}`), needs: ["go"] };
    case "ocaml": {
      const prefix = await ocamlShellPrefix();
      if (/\.ml$/i.test(target)) return { cmd: env(`${prefix}ocaml ${q(target)}${args}`), needs: ["ocaml"] };
      // dune finds the target from the project, whatever folder it runs in.
      return { cmd: env(`${prefix}dune exec --root ${q(root)} ${q(`./${raw.replace(/^\.\//, "").replace(/\.(exe|bc)$/, "")}.exe`)} --${args}`), needs: ["ocaml"] };
    }
    case "mojo":
      return { cmd: env(`mojo run ${q(target)}${args}`), needs: ["mojo", "cc"] };
    case "java":
    case "scala":
      return { viaDebugger: true };
  }
}

// ------------------------------------------------------------------ from the current file

const rel = (f: string, root: string) => (f.startsWith(root + "/") ? f.slice(root.length + 1) : f);

/** Name of the binary `cargo build` writes for a package (its [[bin]] or package name). */
async function cargoBin(root: string): Promise<string | null> {
  const toml = await fsApi.readFile(joinPath(root, "Cargo.toml")).catch(() => "");
  const bin = /^\[\[bin\]\][^[]*?^\s*name\s*=\s*"([^"]+)"/m.exec(toml)?.[1];
  const pkg = /^\[package\][^[]*?^\s*name\s*=\s*"([^"]+)"/m.exec(toml)?.[1];
  return bin ?? pkg ?? null;
}

/**
 * The automatic behaviour for `file` as an editable configuration: the same program, now with a
 * name, arguments, environment and its own build command. Paths are relative to `root`.
 */
export async function configFromCurrent(project: Project | null, file: string | null, root: string): Promise<RunConfig> {
  const lang = file ? effectiveLang(file)?.id : undefined;
  const name = file ? basename(file) : (project?.label ?? "Run");
  const c = blankConfig("command", name);
  const relFile = file ? rel(file, root) : "";
  const kind = project?.kind;
  if (kind === "cmake" && project?.run?.cmd) {
    const cfg = await cmakeConfigure("build", "Debug");
    return { ...c, name: project.label, type: "native", target: project.run.cmd.replace(/^['"]?\.[\\/]/, "").replace(/['"]$/, ""), build: `${unlessExists("build/CMakeCache.txt", cfg.cmd)} && cmake --build build` };
  }
  if (kind === "cargo") {
    const bin = await cargoBin(project!.root);
    if (bin) return { ...c, name: bin, type: "native", target: rel(joinPath(project!.root, `target/debug/${bin}`), root), build: "cargo build" };
  }
  // A lone compiled file: the build that writes the program, then the program.
  // The file goes in relative to the project, so the command stays readable and moves with it.
  if (kind === "file" && project?.run?.out && project.run.pre)
    return { ...c, type: "native", target: project.run.out, build: file ? project.run.pre.replaceAll(q(file), () => q(relFile)) : project.run.pre };
  switch (lang) {
    case "python": return { ...c, type: "python", target: relFile };
    case "javascript":
    case "typescript": return { ...c, type: "node", target: relFile };
    case "go": {
      const pkg = kind === "go" && file ? await goRunTarget(project!.root, file) : null;
      return { ...c, type: "go", target: pkg ? rel(joinPath(project!.root, pkg.replace(/^\.\/?/, "")), root) || "." : relFile };
    }
    case "java": return { ...c, type: "java", target: relFile };
    case "scala": return { ...c, type: "scala", target: relFile };
    case "ocaml": if (relFile.endsWith(".ml")) return { ...c, type: "ocaml", target: relFile }; break;
    case "mojo": return { ...c, type: "mojo", target: relFile };
  }
  // Anything else: the detected command as it is (Gradle, sbt, pnpm scripts …).
  return { ...c, name: project?.label ?? name, command: project?.run?.cmd ?? "", build: project?.run?.pre ?? "", cwd: project && project.root !== root ? rel(project.root, root) : "" };
}

/** A name not used yet in the list ("app", "app (2)", …). */
export function uniqueName(name: string, list: RunConfig[], except?: string): string {
  const taken = (n: string) => list.some((c) => c.id !== except && c.name === n);
  if (!taken(name)) return name;
  for (let i = 2; ; i++) if (!taken(`${name} (${i})`)) return `${name} (${i})`;
}
