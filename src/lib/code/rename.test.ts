// Rename Symbol (#186): planning a rename over open tabs, shared texts and files on disk, applying it
// all or nothing, and undoing it. Editor and disk are faked.
import { beforeEach, describe, expect, test, vi } from "vitest";

const h = vi.hoisted(() => ({
  docs: new Map<string, string>(),
  disk: new Map<string, string>(),
  failWrite: null as string | null,
  writes: [] as string[],
  shared: new Map<string, string>(),
}));
vi.mock("../editor", () => ({
  getText: (id: string) => h.docs.get(id) ?? "",
  applyChanges: (id: string, spec: { changes: { from: number; to: number; insert: string }[] }) => {
    let text = h.docs.get(id)!;
    for (const c of [...spec.changes].sort((a, b) => b.from - a.from)) text = text.slice(0, c.from) + c.insert + text.slice(c.to);
    h.docs.set(id, text);
  },
  replaceDocText: (id: string, text: string) => void h.docs.set(id, text),
}));
vi.mock("../api", () => ({
  fsApi: {
    readFile: async (p: string) => {
      if (!h.disk.has(p)) throw new Error("not found");
      return h.disk.get(p)!;
    },
    writeFile: async (p: string, text: string) => {
      if (h.failWrite === p) throw new Error("disk full");
      h.writes.push(p);
      h.disk.set(p, text);
    },
  },
}));
vi.mock("../ui.svelte", () => ({ ui: { toast: vi.fn() } }));
const keepVersion = vi.hoisted(() => vi.fn(async (..._a: unknown[]) => {}));
vi.mock("../history.svelte", () => ({ keepVersion }));

const { applyPlan, planRename, planPreview, renameHooks, undoPlan, undoLastRename, rename, askPreview } = await import("./rename.svelte");
const { ui } = await import("../ui.svelte");

const e = (l: number, c1: number, c2: number, newText: string) => ({ range: { start: { line: l, character: c1 }, end: { line: l, character: c2 } }, newText });
const filesChanged = vi.fn();

beforeEach(() => {
  h.docs.clear();
  h.disk.clear();
  h.shared.clear();
  h.writes.length = 0;
  h.failWrite = null;
  filesChanged.mockClear();
  // /p/open.ts is open in tab "t1"; /p/shared.ts is open by a guest only; /p/big.log shows only its start.
  renameHooks.openDoc = (p) => (p === "/p/open.ts" ? "t1" : p === "/p/big.log" ? "readonly" : null);
  renameHooks.sharedDoc = (p) => (h.shared.has(p) ? { text: () => h.shared.get(p)!, replace: (next) => void h.shared.set(p, next) } : null);
  renameHooks.filesChanged = filesChanged;
});

function setup() {
  h.docs.set("t1", "foo();\nfoo();\n");
  h.disk.set("/p/open.ts", "stale disk copy");
  h.disk.set("/p/disk.ts", "﻿import { foo } from './x';\r\nfoo();\r\n");
  h.shared.set("/p/shared.ts", "let a = foo;\n");
  return new Map([
    ["/p/open.ts", [e(0, 0, 3, "bar"), e(1, 0, 3, "bar")]],
    ["/p/disk.ts", [e(0, 9, 12, "bar"), e(1, 0, 3, "bar")]],
    ["/p/shared.ts", [e(0, 8, 11, "bar")]],
  ]);
}

describe("planning", () => {
  test("each file is read where it lives: the editor, the shared text, or the disk", async () => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error(plan.error);
    expect(plan.changes).toBe(5);
    expect(plan.files.map((f) => [f.path, f.kind])).toEqual([["/p/open.ts", "open"], ["/p/disk.ts", "disk"], ["/p/shared.ts", "shared"]]);
    expect(plan.files[0].post).toBe("bar();\nbar();\n");
    // The disk file's text without BOM and CRLF; both come back on write.
    expect(plan.files[1].pre).toBe("import { foo } from './x';\nfoo();\n");
    expect(planPreview(plan)[1].lines).toEqual([{ line: 1, before: "import { foo } from './x';", after: "import { bar } from './x';" }, { line: 2, before: "foo();", after: "bar();" }]);
  });

  test("a read-only tab, an unreadable file or edits that don't fit stop it", async () => {
    expect(await planRename(new Map([["/p/big.log", [e(0, 0, 1, "x")]]]), "a", "b")).toEqual({ error: "readonly", path: "/p/big.log" });
    expect(await planRename(new Map([["/p/gone.ts", [e(0, 0, 1, "x")]]]), "a", "b")).toEqual({ error: "unreadable", path: "/p/gone.ts" });
    h.docs.set("t1", "ab");
    expect(await planRename(new Map([["/p/open.ts", [e(4, 0, 1, "x")]]]), "a", "b")).toEqual({ error: "bad_edit", path: "/p/open.ts" });
  });

  test("files whose text doesn't change are left out", async () => {
    h.docs.set("t1", "foo");
    const plan = await planRename(new Map([["/p/open.ts", [e(0, 0, 3, "foo")]]]), "foo", "foo2");
    expect("error" in plan ? null : plan.files).toEqual([]);
  });
});

describe("applying", () => {
  test("all files change, the disk file keeps its BOM and CRLF, servers hear about it", async () => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error();
    expect(await applyPlan(plan)).toEqual({ ok: true });
    expect(h.docs.get("t1")).toBe("bar();\nbar();\n");
    expect(h.shared.get("/p/shared.ts")).toBe("let a = bar;\n");
    expect(h.disk.get("/p/disk.ts")).toBe("﻿import { bar } from './x';\r\nbar();\r\n");
    // The open tab's disk copy is its autosave's business.
    expect(h.disk.get("/p/open.ts")).toBe("stale disk copy");
    expect(filesChanged).toHaveBeenCalledWith(["/p/disk.ts"]);
  });

  test("the text before the rename goes into the local history first (#171)", async () => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error();
    keepVersion.mockClear();
    keepVersion.mockImplementation(async () => void expect(h.writes).toEqual([]));
    await applyPlan(plan);
    // Open tab: its editor text; disk file: read by the backend; shared text: the host's business.
    expect(keepVersion.mock.calls.sort()).toEqual([
      ["/p/disk.ts", "rename", undefined],
      ["/p/open.ts", "rename", "foo();\nfoo();\n"],
    ]);
  });

  test.each([
    ["an open tab", () => h.docs.set("t1", "foo();\nfoo(); // typed\n")],
    ["a shared text", () => h.shared.set("/p/shared.ts", "let a = foo; // guest typed\n")],
    ["a file on disk", () => h.disk.set("/p/disk.ts", "changed outside")],
    ["only the line endings on disk", () => h.disk.set("/p/disk.ts", "﻿import { foo } from './x';\nfoo();\n")],
  ])("%s that changed since stops everything before anything is written", async (_n, change) => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error();
    change();
    const after = { docs: new Map(h.docs), shared: new Map(h.shared), disk: new Map(h.disk) };
    const r = await applyPlan(plan);
    expect(r.ok).toBe(false);
    expect(r.reason).toBe("changed");
    expect(h.writes).toEqual([]);
    expect(h.docs).toEqual(after.docs);
    expect(h.shared).toEqual(after.shared);
    expect(h.disk).toEqual(after.disk);
  });

  test("a write that fails puts back every file written before it", async () => {
    const files = setup();
    h.disk.set("/p/disk2.ts", "foo\n");
    files.set("/p/disk2.ts", [e(0, 0, 3, "bar")]);
    const plan = await planRename(files, "foo", "bar");
    if ("error" in plan) throw new Error();
    h.failWrite = "/p/disk2.ts";
    const r = await applyPlan(plan);
    expect(r).toEqual({ ok: false, failed: "/p/disk2.ts", reason: "write" });
    expect(h.disk.get("/p/disk.ts")).toBe("﻿import { foo } from './x';\r\nfoo();\r\n");
    expect(h.disk.get("/p/disk2.ts")).toBe("foo\n");
    // Disk files go first, so editors and shared texts were never touched.
    expect(h.docs.get("t1")).toBe("foo();\nfoo();\n");
    expect(h.shared.get("/p/shared.ts")).toBe("let a = foo;\n");
    expect(filesChanged).not.toHaveBeenCalled();
  });
});

describe("undo", () => {
  test("puts every file back", async () => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error();
    const original = { t1: h.docs.get("t1"), disk: h.disk.get("/p/disk.ts"), shared: h.shared.get("/p/shared.ts") };
    await applyPlan(plan);
    expect(await undoPlan(plan)).toEqual({ restored: 3, skipped: [] });
    expect({ t1: h.docs.get("t1"), disk: h.disk.get("/p/disk.ts"), shared: h.shared.get("/p/shared.ts") }).toEqual(original);
  });

  test("leaves a file alone that changed since, and says so", async () => {
    const plan = await planRename(setup(), "foo", "bar");
    if ("error" in plan) throw new Error();
    await applyPlan(plan);
    h.docs.set("t1", "bar();\nbar(); // more work\n");
    rename.last = plan;
    await undoLastRename();
    expect(h.docs.get("t1")).toBe("bar();\nbar(); // more work\n");
    expect(h.disk.get("/p/disk.ts")).toContain("{ foo }");
    expect(ui.toast).toHaveBeenLastCalledWith(expect.stringContaining("open.ts"), "error");
    expect(rename.last).toBeNull();
    // Nothing left to undo.
    await undoLastRename();
    expect(ui.toast).toHaveBeenLastCalledWith("There's no rename to undo.");
  });
});

test("the preview resolves with the choice; a second one cancels the first", async () => {
  const plan = { oldName: "a", newName: "b", files: [], changes: 0 };
  const first = askPreview(plan, (p) => p);
  const second = askPreview(plan, (p) => p);
  expect(await first).toBe(false);
  rename.preview!.resolve(true);
  expect(await second).toBe(true);
  expect(rename.preview).toBeNull();
});
