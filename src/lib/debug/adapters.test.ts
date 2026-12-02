import { describe, expect, test, vi } from "vitest";

vi.mock("../code/lsp.svelte", () => ({ toolsDir: async () => "/tools", clientFor: async () => null, javaDebugBundles: async () => [] }));
vi.mock("../tools.svelte", () => ({ ensureTools: async () => {}, withInstallProgress: async () => {} }));
import { cmakeProgram, withConfig, type Plan } from "./adapters";

describe("cmakeProgram", () => {
  test("expands ${PROJECT_NAME} like Run does", () => {
    expect(cmakeProgram("/p/folder", "project(demo)\nadd_executable(${PROJECT_NAME} main.cpp)\n")).toBe("/p/folder/build/demo");
  });

  test("skips commented-out targets", () => {
    expect(cmakeProgram("/p/folder", "# add_executable(old main.cpp)\nadd_executable(app main.cpp)\n")).toBe("/p/folder/build/app");
  });

  test("falls back to the folder name", () => {
    expect(cmakeProgram("/p/folder", "")).toBe("/p/folder/build/folder");
  });
});

test("a run configuration (#321) reaches the debugger: the configuration's arguments, environment and folder in its own format", () => {
  const plan = (launch: object): Plan => ({ label: "x", cwd: "/p", adapter: { kind: "port", port: 1 }, launch });
  const c = { type: "native" as const, target: "app", root: "/p", args: ["a b", "c"], env: { K: "v" }, cwd: "/p/run" };
  expect(withConfig(plan({ type: "lldb", env: { A: "1" } }), c).launch).toMatchObject({ args: ["a b", "c"], env: { A: "1", K: "v" }, cwd: "/p/run" });
  expect(withConfig(plan({ type: "java" }), c).launch.args).toBe(`"a b" c`);
  expect(withConfig(plan({ type: "ocaml.earlybird" }), c).launch.arguments).toEqual(["a b", "c"]);
  expect(withConfig(plan({ type: "scala" }), c).launch).toEqual({ type: "scala" });
});
