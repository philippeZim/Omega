import { beforeEach, describe, expect, test } from "vitest";
import { mockIPC } from "@tauri-apps/api/mocks";
import { blankConfig, configFromCurrent, debuggerOf, loadRunConfigs, normalize, problem, pythonModule, jvmMainClass, runCommandOf, runConfigs, saveRunConfigs, selectRunConfig, splitArgs, uniqueName, type RunConfig } from "./runConfigs.svelte";
import { detectProject } from "./projects";

let files: Record<string, string> = {};
let installed: string[] = [];
beforeEach(() => {
  files = {};
  installed = ["uv"];
  localStorage.clear();
  mockIPC((cmd, args) => {
    const a = args as { path?: string; content?: string; cmd?: string };
    const path = a?.path ?? "";
    switch (cmd) {
      case "read_file":
        if (path in files) return files[path];
        throw new Error("not found");
      case "write_file":
        files[path] = a.content ?? "";
        return null;
      case "delete_path":
        delete files[path];
        return null;
      case "path_exists":
        return path in files || Object.keys(files).some((f) => f.startsWith(path + "/"));
      case "list_dir":
        return [];
      case "which_cmd":
        return installed.includes(a.cmd ?? "") ? `/usr/bin/${a.cmd}` : null;
      case "platform_info":
        return { os: "linux", arch: "x86_64", home: "/home/me", tmp: "/tmp", tools: "/tools" };
      default:
        return null;
    }
  });
});

const cfg = (c: Partial<RunConfig>): RunConfig => ({ ...blankConfig("command", "x"), ...c });

test("arguments split like a shell: quotes, escapes, empty strings", () => {
  expect(splitArgs(`a "b c" 'd e' f\\ g "" h"i"j`)).toEqual(["a", "b c", "d e", "f g", "", "hij"]);
  expect(splitArgs(`"say \\"hi\\"" '$HOME'`)).toEqual([`say "hi"`, "$HOME"]);
  expect(splitArgs("   ")).toEqual([]);
});

test("Python modules, JVM main classes and what is still missing", () => {
  expect(pythonModule("app.server")).toBe(true);
  expect(pythonModule("main.py")).toBe(false);
  expect(pythonModule("tools/run")).toBe(false);
  expect(jvmMainClass("com.example.Main")).toBe(true);
  expect(jvmMainClass("src/Main.java")).toBe(false);
  expect(problem(cfg({ name: " " }))).toBe("code.rc.needName");
  expect(problem(cfg({ command: "" }))).toBe("code.rc.needCommand");
  expect(problem(cfg({ type: "native", target: "" }))).toBe("code.rc.needTarget");
  expect(problem(cfg({ type: "go", target: "" }))).toBeNull(); // the package in the project folder
  expect(problem(cfg({ command: "make run", debugAs: "native" }))).toBe("code.rc.needDebugTarget");
  expect(debuggerOf(cfg({ command: "make run" }))).toBeNull();
  expect(debuggerOf(cfg({ command: "make run", debugAs: "native", target: "app" }))).toBe("native");
});

test("a hand-edited entry is checked field by field", () => {
  expect(normalize({ name: "a", type: "nope" })).toBeNull();
  expect(normalize({ type: "command" })).toBeNull();
  const c = normalize({ name: " srv ", type: "python", target: "app.py", env: { OK: "1", "BAD-NAME": "x", NUM: 3 }, debugAs: "x" })!;
  expect(c).toMatchObject({ name: "srv", type: "python", target: "app.py", env: { OK: "1" }, debugAs: "", args: "" });
  expect(c.id).toBeTruthy();
});

describe("what Run starts per type", () => {
  const run = async (c: Partial<RunConfig>) => {
    const r = await runCommandOf(cfg(c), "/p");
    return "cmd" in r ? r.cmd : "debugger";
  };

  test("each language with arguments and environment", async () => {
    expect(await run({ type: "python", target: "main.py", args: "-v" })).toBe("uv run python main.py -v");
    expect(await run({ type: "python", target: "app.server" })).toBe("uv run python -m app.server");
    expect(await run({ type: "python", target: "main.py", python: "/opt/py/bin/python" })).toBe("/opt/py/bin/python main.py");
    expect(await run({ type: "node", target: "index.js", args: "1" })).toBe("node index.js 1");
    expect(await run({ type: "node", target: "src/a.ts" })).toBe("pnpm dlx --allow-build=esbuild tsx src/a.ts");
    files["/p/node_modules/.bin/tsx"] = "";
    expect(await run({ type: "node", target: "src/a.ts" })).toBe("pnpm exec tsx src/a.ts");
    expect(await run({ type: "native", target: "build/app", args: "--x" })).toBe("./build/app --x");
    expect(await run({ type: "native", target: "/opt/app" })).toBe("/opt/app");
    expect(await run({ type: "go", target: "" })).toMatch(/(^|" )go run \.$/);
    expect(await run({ type: "ocaml", target: "bin/main", args: "a" })).toBe("dune exec --root /p ./bin/main.exe -- a");
    expect(await run({ type: "ocaml", target: "x.ml" })).toBe("ocaml x.ml");
    expect(await run({ type: "mojo", target: "m.mojo" })).toBe("mojo run m.mojo");
    expect(await run({ type: "java", target: "Main.java" })).toBe("debugger");
    expect(await run({ type: "scala", target: "a.Main" })).toBe("debugger");
    // From another working folder, project paths go in absolute (a module stays a module).
    expect(await run({ type: "python", target: "tools/a.py", cwd: "tools" })).toBe("uv run python /p/tools/a.py");
    expect(await run({ type: "python", target: "pkg.mod", cwd: "tools" })).toBe("uv run python -m pkg.mod");
    expect(await run({ type: "native", target: "build/app", cwd: "data" })).toBe("/p/build/app");
    expect(await run({ type: "native", target: "build/app", cwd: "." })).toBe("./build/app");
    expect(await run({ command: "make run", env: { A: "1", B: "two words", "1X": "no" } })).toBe("export A=1 B='two words'; make run");
  });
});

describe("storage", () => {
  test("in Omega by default; the selection survives a reload", async () => {
    await loadRunConfigs("/p");
    await saveRunConfigs([cfg({ id: "a", name: "A", command: "x" })]);
    selectRunConfig("a");
    expect(files["/p/.omega/run.json"]).toBeUndefined();
    await loadRunConfigs("/other");
    expect(runConfigs.list).toEqual([]);
    await loadRunConfigs("/p");
    expect(runConfigs.list.map((c) => c.name)).toEqual(["A"]);
    expect(runConfigs.selected).toBe("a");
  });

  test("moved into .omega/run.json and back; a file already in the project is used as it is", async () => {
    await loadRunConfigs("/p");
    await saveRunConfigs([cfg({ id: "a", name: "A", command: "x" })], true);
    expect(JSON.parse(files["/p/.omega/run.json"]).configurations[0]).toMatchObject({ name: "A", command: "x" });
    expect(localStorage.getItem("runConfigs:/p")).toBeNull();
    await loadRunConfigs("/p");
    expect(runConfigs.inProject).toBe(true);
    await saveRunConfigs(runConfigs.list, false);
    expect(files["/p/.omega/run.json"]).toBeUndefined();
    expect(runConfigs.list.map((c) => c.name)).toEqual(["A"]);
    files["/q/.omega/run.json"] = JSON.stringify({ configurations: [{ name: "From git", type: "command", command: "make" }, { broken: true }] });
    await loadRunConfigs("/q");
    expect(runConfigs).toMatchObject({ inProject: true, selected: "" });
    expect(runConfigs.list.map((c) => c.name)).toEqual(["From git"]);
  });

  test("a deleted selection falls back to Current file", async () => {
    await loadRunConfigs("/p");
    await saveRunConfigs([cfg({ id: "a", name: "A", command: "x" })]);
    selectRunConfig("a");
    await saveRunConfigs([]);
    expect(runConfigs.selected).toBe("");
  });
});

test("names stay unique", () => {
  const list = [cfg({ id: "1", name: "app" }), cfg({ id: "2", name: "app (2)" })];
  expect(uniqueName("app", list)).toBe("app (3)");
  expect(uniqueName("app", list, "1")).toBe("app");
  expect(uniqueName("other", list)).toBe("other");
});

describe("Save current file as configuration", () => {
  test("a lone C++ file: its compile step and the program it writes", async () => {
    const p = await detectProject("/w/main.cpp", "/w");
    const c = await configFromCurrent(p, "/w/main.cpp", "/w");
    expect(c).toMatchObject({ type: "native", name: "main.cpp", target: p!.run!.out });
    expect(c.build).toMatch(/ main\.cpp -o /);
    expect(c.build).not.toContain("/w/main.cpp");
  });

  test("CMake: configure when needed, build, then the executable", async () => {
    files["/c/CMakeLists.txt"] = "project(x)\nadd_executable(hello main.cpp)\n";
    const p = await detectProject("/c/main.cpp", "/c");
    const c = await configFromCurrent(p, "/c/main.cpp", "/c");
    expect(c).toMatchObject({ type: "native", target: "build/hello" });
    expect(c.build).toMatch(/^\{ \[ -e build\/CMakeCache.txt \] \|\| cmake -S \. -B build .*; \} && cmake --build build$/);
  });

  test("cargo: the package's binary in target/debug", async () => {
    files["/r/Cargo.toml"] = `[package]\nname = "demo"\nversion = "0.1.0"\n`;
    const p = await detectProject("/r/src/main.rs", "/r");
    expect(await configFromCurrent(p, "/r/src/main.rs", "/r")).toMatchObject({ type: "native", target: "target/debug/demo", build: "cargo build" });
  });

  test("Python and TypeScript files by language, anything else as the detected command", async () => {
    expect(await configFromCurrent(await detectProject("/w/a/b.py", "/w"), "/w/a/b.py", "/w")).toMatchObject({ type: "python", target: "a/b.py" });
    expect(await configFromCurrent(await detectProject("/w/x.ts", "/w"), "/w/x.ts", "/w")).toMatchObject({ type: "node", target: "x.ts" });
    files["/g/build.gradle.kts"] = "";
    const g = await detectProject("/g/README.md", "/g");
    expect(await configFromCurrent(g, "/g/README.md", "/g")).toMatchObject({ type: "command", command: "gradle run -q --console=plain", build: "gradle classes --console=plain" });
  });
});
