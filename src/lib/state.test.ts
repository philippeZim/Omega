// Regression tests for #2 (external changes overwritten on save), #3/#4 (what reaches write_file)
// and #6 (New File truncated existing files). The editor and dialogs are faked; the file system is
// an in-memory map behind mockIPC (see src/test/fakes.ts).
import { afterEach, beforeAll, beforeEach, describe, expect, onTestFinished, test, vi } from "vitest";
import { EditorState } from "@codemirror/state";
import { mockIPC } from "@tauri-apps/api/mocks";
import { deferred, fakeFs, flush, type FakeEditor, type FakeFs, type FakeUi } from "../test/fakes";

vi.mock("./editor", async () => (await import("../test/fakes")).fakeEditor());
vi.mock("./ui.svelte", async () => ({ ui: (await import("../test/fakes")).fakeUi() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(async () => null), save: vi.fn(async () => null) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
const win = vi.hoisted(() => ({ onClose: null as null | ((e: { preventDefault(): void }) => Promise<void>) }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: async (fn: typeof win.onClose) => ((win.onClose = fn), () => {}),
    destroy: async () => {},
  }),
}));
vi.mock("./latex/controller.svelte", () => ({ schedule: vi.fn() }));
vi.mock("./code/lspExtension", () => ({ setLspHooks: vi.fn() }));
const lspDocs = vi.hoisted(() => ({ close: vi.fn(), save: vi.fn(async () => {}) }));
vi.mock("./code/lsp.svelte", () => ({ allClients: () => [], fileUri: (p: string) => "file://" + p, closeLspDoc: lspDocs.close, saveLspDoc: lspDocs.save, notifyFilesChanged: vi.fn() }));
vi.mock("./markdown/livePreview", () => ({ setLinkHandler: vi.fn(), resolvePath: vi.fn() }));
// Off by default; the tab mode tests (#302) switch it on.
const modeMap = vi.hoisted(() => ({ on: false }));
vi.mock("./modes", () => ({
  modeForPath: (p: string) => (!modeMap.on ? null : p.endsWith(".md") ? "markdown" : p.endsWith(".ts") ? "code" : p.endsWith(".txt") ? "text" : null),
}));
vi.mock("./fsWatch.svelte", () => ({ onFilesChanged: vi.fn(), watchRoot: vi.fn() }));
vi.mock("./i18n/index.svelte", () => ({ t: (k: string, p?: object) => (p ? `${k} ${JSON.stringify(p)}` : k) }));

let fs: FakeFs;
let ed: FakeEditor;
let ui: FakeUi;
let st: typeof import("./state.svelte");

async function setup(files: Record<string, string>) {
  vi.resetModules();
  fs = fakeFs(files);
  ed = (await import("./editor")) as unknown as FakeEditor;
  ui = ((await import("./ui.svelte")) as unknown as { ui: FakeUi }).ui;
  // Mocked modules survive vi.resetModules(): start from a clean fake.
  ed.reset();
  ui.reset();
  st = await import("./state.svelte");
}

async function open(path: string) {
  await st.openFile(path);
  const tab = st.app.tabs.find((t) => t.path === path);
  if (!tab) throw new Error("tab not opened");
  return tab;
}

const writes = () => fs.calls.filter((c) => c.cmd === "write_file").map((c) => c.args);

// The first import of state.svelte transforms its whole dependency graph, which takes seconds on
// a loaded machine. Do it once here, so it doesn't count against the first test's timeout (a timed
// out test keeps running and writes into the next test's fakes). Later imports after
// vi.resetModules() reuse the transform cache.
beforeAll(async () => {
  await import("./state.svelte");
}, 60_000);

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
});

describe("syncFromDisk (#2)", () => {
  test("clean tab reloads from disk, keeping the new line ending", async () => {
    await setup({ "/p/a.txt": "one\n" });
    const tab = await open("/p/a.txt");
    fs.files.set("/p/a.txt", "two\r\nthree\r\n");
    await st.syncFromDisk();
    expect(ed.getText(tab.id)).toBe("two\nthree\n");
    expect(ed.savedText(tab.id)).toBe("two\nthree\n");
    expect(tab.dirty).toBe(false);
    expect(tab.eol).toBe("\r\n");
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("only the given paths are checked", async () => {
    await setup({ "/p/a.txt": "a", "/p/b.txt": "b" });
    const a = await open("/p/a.txt");
    const b = await open("/p/b.txt");
    fs.files.set("/p/a.txt", "A");
    fs.files.set("/p/b.txt", "B");
    await st.syncFromDisk(["/p/b.txt"]);
    expect(ed.getText(a.id)).toBe("a");
    expect(ed.getText(b.id)).toBe("B");
  });

  test("disk unchanged except line endings: buffer untouched, eol updated", async () => {
    await setup({ "/p/a.txt": "x\ny\n" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "x\ny\nmine");
    fs.files.set("/p/a.txt", "x\r\ny\r\n");
    await st.syncFromDisk();
    expect(ed.getText(tab.id)).toBe("x\ny\nmine");
    expect(tab.dirty).toBe(true);
    expect(tab.eol).toBe("\r\n");
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("dirty tab whose text equals the new disk content is just marked saved", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "new");
    expect(tab.dirty).toBe(true);
    fs.files.set("/p/a.txt", "new");
    await st.syncFromDisk();
    expect(tab.dirty).toBe(false);
    expect(ed.savedText(tab.id)).toBe("new");
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("dirty tab differing from disk asks once; repeated syncs don't ask again", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    fs.files.set("/p/a.txt", "theirs");
    await st.syncFromDisk();
    await flush();
    await st.syncFromDisk();
    await st.syncFromDisk(["/p/a.txt"]);
    await flush();
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(ed.getText(tab.id)).toBe("mine"); // never overwritten silently
    expect(writes()).toEqual([]);
  });

  test("conflict answered 'reload' loads the disk version", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    fs.files.set("/p/a.txt", "theirs\r\n");
    await st.syncFromDisk();
    await flush();
    ui.answer("reload");
    await flush();
    expect(ed.getText(tab.id)).toBe("theirs\n");
    expect(tab.dirty).toBe(false);
    expect(tab.eol).toBe("\r\n");
    expect(writes()).toEqual([]);
  });

  test("conflict answered 'keep' overwrites the file with the buffer", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    fs.files.set("/p/a.txt", "theirs");
    await st.syncFromDisk();
    await flush();
    ui.answer("keep");
    await flush();
    expect(fs.files.get("/p/a.txt")).toBe("mine");
    expect(tab.dirty).toBe(false);
  });

  test("conflict dismissed: buffer stays dirty, asked again on the next sync", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    fs.files.set("/p/a.txt", "theirs");
    await st.syncFromDisk();
    await flush();
    ui.answer(null);
    await flush();
    expect(tab.dirty).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("theirs");
    await st.syncFromDisk();
    await flush();
    expect(ui.choose).toHaveBeenCalledTimes(2);
  });

  test("two conflicting tabs are asked one after the other (queued)", async () => {
    await setup({ "/p/a.txt": "a", "/p/b.txt": "b" });
    const a = await open("/p/a.txt");
    const b = await open("/p/b.txt");
    ed.type(a.id, "a mine");
    ed.type(b.id, "b mine");
    fs.files.set("/p/a.txt", "a theirs");
    fs.files.set("/p/b.txt", "b theirs");
    await st.syncFromDisk();
    await flush();
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(ui.choose.mock.calls[0][0]).toContain("a.txt");
    ui.answer("reload");
    await flush();
    expect(ed.getText(a.id)).toBe("a theirs");
    expect(ui.choose).toHaveBeenCalledTimes(2);
    expect(ui.choose.mock.calls[1][0]).toContain("b.txt");
    ui.answer("keep");
    await flush();
    expect(fs.files.get("/p/b.txt")).toBe("b mine");
  });

  test("a call during a running sync is not lost: it sets syncAgain and every tab is rechecked", async () => {
    await setup({ "/p/a.txt": "a", "/p/b.txt": "b" });
    const a = await open("/p/a.txt");
    const b = await open("/p/b.txt");
    const gate = deferred();
    fs.beforeRead = (p) => (p === "/p/a.txt" ? gate.promise : undefined);
    const first = st.syncFromDisk(["/p/a.txt"]);
    await flush();
    // While the first run waits for a.txt, b.txt changes and its event arrives.
    fs.files.set("/p/b.txt", "B");
    await st.syncFromDisk(["/p/b.txt"]); // returns immediately (run in progress)
    expect(ed.getText(b.id)).toBe("b");
    fs.beforeRead = () => {};
    gate.resolve();
    await first;
    expect(ed.getText(b.id)).toBe("B");
    expect(ed.getText(a.id)).toBe("a");
  });

  test("a tab that is being written is skipped", async () => {
    await setup({ "/p/a.txt": "old" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    const gate = deferred();
    fs.beforeWrite = () => gate.promise;
    const saving = st.save(tab.id);
    await flush();
    expect(fs.calls.some((c) => c.cmd === "write_file")).toBe(true);
    fs.files.set("/p/a.txt", "half-written");
    await st.syncFromDisk();
    await flush();
    expect(ui.choose).not.toHaveBeenCalled();
    expect(ed.getText(tab.id)).toBe("mine");
    gate.resolve();
    expect(await saving).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("mine");
    expect(tab.dirty).toBe(false);
  });

  test("deleted file: buffer kept", async () => {
    await setup({ "/p/a.txt": "a" });
    const tab = await open("/p/a.txt");
    fs.files.delete("/p/a.txt");
    await st.syncFromDisk();
    expect(ed.getText(tab.id)).toBe("a");
    expect(st.app.tabs).toHaveLength(1);
  });
});

describe("save()", () => {
  test("plain save writes the buffer and marks the tab saved", async () => {
    await setup({ "/p/a.txt": "a" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "b");
    const saved = vi.fn();
    window.addEventListener("omega:saved", saved);
    expect(await st.save(tab.id)).toBe(true);
    window.removeEventListener("omega:saved", saved);
    expect(writes()).toEqual([{ path: "/p/a.txt", content: "b" }]);
    expect(tab.dirty).toBe(false);
    expect(ed.savedText(tab.id)).toBe("b");
    expect(saved).toHaveBeenCalledTimes(1);
  });

  test("refuses to overwrite a file changed on disk; asks instead (#2)", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "hello!");
    fs.files.set("/p/a.txt", "changed externally\n");
    const res = st.save(tab.id);
    await flush();
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
    ui.answer(null);
    expect(await res).toBe(false);
    expect(fs.files.get("/p/a.txt")).toBe("changed externally\n");
  });

  test("a save while the question is open returns false without asking again", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "hello!");
    fs.files.set("/p/a.txt", "other");
    void st.save(tab.id);
    await flush();
    expect(await st.save(tab.id)).toBe(false);
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
  });

  test("'keep' passes overwrite=true and writes", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "hello!");
    fs.files.set("/p/a.txt", "other");
    const res = st.save(tab.id);
    await flush();
    ui.answer("keep");
    expect(await res).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("hello!");
    expect(ui.choose).toHaveBeenCalledTimes(1);
  });

  test("explicit overwrite=true skips the disk check", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "mine");
    fs.files.set("/p/a.txt", "other");
    expect(await st.save(tab.id, false, true)).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("mine");
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("disk already equal to the buffer: writes without asking", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "same");
    fs.files.set("/p/a.txt", "same");
    expect(await st.save(tab.id)).toBe(true);
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("file deleted on disk: written again (nothing to protect)", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "x");
    fs.files.delete("/p/a.txt");
    expect(await st.save(tab.id)).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("x");
  });

  test("never writes without a live document", async () => {
    await setup({ "/p/a.txt": "content" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "content2");
    ed.dropLive = true;
    expect(await st.save(tab.id)).toBe(false);
    expect(writes()).toEqual([]);
    expect(fs.files.get("/p/a.txt")).toBe("content");
  });

  test("failed write: error toast, returns false, tab stays dirty", async () => {
    await setup({ "/p/a.txt": "a" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "b");
    fs.failWrite = "disk full";
    expect(await st.save(tab.id)).toBe(false);
    expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("disk full"), "error");
    expect(tab.dirty).toBe(true);
    expect(ed.savedText(tab.id)).toBe("a");
  });

  test("CRLF file is written back as CRLF (#4)", async () => {
    await setup({ "/p/crlf.txt": "line1\r\nline2\r\n" });
    const tab = await open("/p/crlf.txt");
    expect(tab.eol).toBe("\r\n");
    expect(ed.getText(tab.id)).toBe("line1\nline2\n");
    ed.type(tab.id, "line1x\nline2\n");
    expect(await st.save(tab.id)).toBe(true);
    expect(writes()).toEqual([{ path: "/p/crlf.txt", content: "line1x\r\nline2\r\n" }]);
    // The CRLF file on disk is not seen as an external change afterwards.
    ed.type(tab.id, "line1x\nline2\nline3\n");
    expect(await st.save(tab.id)).toBe(true);
    expect(fs.files.get("/p/crlf.txt")).toBe("line1x\r\nline2\r\nline3\r\n");
    expect(ui.choose).not.toHaveBeenCalled();
  });

  test("LF file stays LF", async () => {
    await setup({ "/p/lf.txt": "a\nb\n" });
    const tab = await open("/p/lf.txt");
    ed.type(tab.id, "a\nb\nc\n");
    await st.save(tab.id);
    expect(fs.files.get("/p/lf.txt")).toBe("a\nb\nc\n");
  });

  test("lone surrogate in the buffer: save succeeds with U+FFFD (#3)", async () => {
    await setup({ "/p/e.txt": "emoji 😀 x" });
    const tab = await open("/p/e.txt");
    ed.type(tab.id, "emoji \uD83DY\uDE00 x");
    expect(await st.save(tab.id)).toBe(true);
    expect(fs.files.get("/p/e.txt")).toBe("emoji �Y� x");
  });

  // After saving a buffer with a lone surrogate, the saved snapshot keeps the surrogate while
  // the disk holds U+FFFD; the next save (or focus sync) must not see an "external change".
  test("next save after a lone-surrogate save does not report a false conflict (#21)", async () => {
    await setup({ "/p/e.txt": "emoji 😀 x" });
    const tab = await open("/p/e.txt");
    ed.type(tab.id, "emoji \uD83DY\uDE00 x");
    expect(await st.save(tab.id)).toBe(true);
    ed.type(tab.id, "emoji \uD83DY\uDE00 x!");
    ui.nextChoice = null; // a dialog, if shown, is dismissed
    expect(await st.save(tab.id)).toBe(true);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(fs.files.get("/p/e.txt")).toBe("emoji �Y� x!");
  });

  test("focus sync on a dirty tab after a lone-surrogate save asks nothing (#21)", async () => {
    await setup({ "/p/e.txt": "emoji 😀 x" });
    const tab = await open("/p/e.txt");
    ed.type(tab.id, "emoji \uD83DY\uDE00 x");
    expect(await st.save(tab.id)).toBe(true);
    ed.type(tab.id, "emoji \uD83DY\uDE00 x!");
    await st.syncFromDisk();
    await flush();
    expect(ui.choose).not.toHaveBeenCalled();
    expect(ed.getText(tab.id)).toBe("emoji \uD83DY\uDE00 x!");
  });

  test("autosave writes shortly after typing stops", async () => {
    await setup({ "/p/a.txt": "a" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "ab");
    await vi.advanceTimersByTimeAsync(500);
    expect(writes()).toEqual([]);
    ed.type(tab.id, "abc"); // restarts the timer
    await vi.advanceTimersByTimeAsync(500);
    expect(writes()).toEqual([]);
    await vi.advanceTimersByTimeAsync(400);
    await flush();
    expect(writes()).toEqual([{ path: "/p/a.txt", content: "abc" }]);
    expect(tab.dirty).toBe(false);
  });

  test("autosave does not overwrite an external change (#2)", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "hello!");
    fs.files.set("/p/a.txt", "changed externally\n");
    await vi.advanceTimersByTimeAsync(1000);
    await flush();
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
    expect(fs.files.get("/p/a.txt")).toBe("changed externally\n");
  });
});

describe("createEntry: New File (#6)", () => {
  test("creates a new file with create_file (never write_file) and opens it", async () => {
    await setup({});
    expect(await st.createEntry("/p", "new.txt", false)).toBe(true);
    await flush();
    expect(fs.calls.find((c) => c.cmd === "create_file")?.args).toEqual({ path: "/p/new.txt" });
    expect(writes()).toEqual([]);
    expect(st.app.tabs.map((t) => t.path)).toEqual(["/p/new.txt"]);
  });

  test("existing name: file untouched, 'already exists' toast, nothing opened", async () => {
    await setup({ "/p/main.c": "int main() { return 0; }\n" });
    const before = st.app.treeVersion;
    expect(await st.createEntry("/p", "main.c", false)).toBe(false);
    await flush();
    expect(fs.files.get("/p/main.c")).toBe("int main() { return 0; }\n");
    expect(writes()).toEqual([]);
    expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("code.existsAlready"), "error");
    expect(ui.toast.mock.calls[0][0]).toContain("main.c");
    expect(st.app.tabs).toHaveLength(0);
    expect(st.app.treeVersion).toBe(before);
  });

  test("other create errors are shown as is", async () => {
    await setup({});
    // create_file fails for a reason other than "exists" (path_exists stays false).
    mockIPC((cmd) => {
      if (cmd === "create_file") throw "Permission denied (os error 13)";
      if (cmd === "path_exists") return false;
      return null;
    });
    expect(await st.createEntry("/p", "x.txt", false)).toBe(false);
    expect(ui.toast).toHaveBeenCalledWith("Permission denied (os error 13)", "error");
  });

  test("New Folder uses create_dir", async () => {
    await setup({});
    expect(await st.createEntry("/p", "sub", true)).toBe(true);
    expect(fs.calls.map((c) => c.cmd)).toContain("create_dir");
    expect(fs.calls.map((c) => c.cmd)).not.toContain("create_file");
    expect(st.app.tabs).toHaveLength(0);
  });
});

describe("createEntry: names that leave the folder (#35)", () => {
  test.each(["../escape.txt", "a/../../x.txt", "/abs.txt", "trailing/", "a//b.txt", ".", ".."])(
    "rejects %s with a translated toast and creates nothing",
    async (name) => {
      await setup({});
      expect(await st.createEntry("/p", name, false)).toBe(false);
      expect(await st.createEntry("/p", name, true)).toBe(false);
      const cmds = fs.calls.map((c) => c.cmd);
      expect(cmds).not.toContain("create_file");
      expect(cmds).not.toContain("create_dir");
      expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("app.invalidEntryName"), "error");
      expect(st.app.tabs).toHaveLength(0);
    },
  );

  test("sub/inner.txt is still allowed", async () => {
    await setup({});
    expect(await st.createEntry("/p", "sub/inner.txt", false)).toBe(true);
    expect(fs.calls.find((c) => c.cmd === "create_file")?.args).toEqual({ path: "/p/sub/inner.txt" });
  });

  test("inRoot resolves .. segments", async () => {
    await setup({});
    expect(st.inRoot("/p/../escape.txt", "/p")).toBe(false);
    expect(st.inRoot("/p/sub/../a.txt", "/p")).toBe(true);
    expect(st.inRoot("/p/./a.txt", "/p")).toBe(true);
    expect(st.resolveDots("/..")).toBe("/");
    expect(st.resolveDots("C:/a/..")).toBe("C:/");
    // SSH remote paths stay on their connection (#312).
    expect(st.resolveDots("ssh://box1/home/me/../x")).toBe("ssh://box1/home/x");
    expect(st.resolveDots("ssh://box1/home/../..")).toBe("ssh://box1/");
    expect(st.resolveDots("ssh://w/C:/a/..")).toBe("ssh://w/C:/");
  });

  test("openFile normalises .. in the tab path", async () => {
    await setup({ "/x.txt": "hi" });
    await st.openFile("/p/../x.txt");
    expect(st.app.tabs.map((t) => t.path)).toEqual(["/x.txt"]);
  });
});

describe("Markdown heading anchor links (#42)", () => {
  async function linkHandler() {
    const lp = (await import("./markdown/livePreview")) as unknown as {
      setLinkHandler: { mock: { calls: [(href: string, from: string | null) => Promise<void>][] } };
      resolvePath: { mockImplementation(fn: (href: string) => string): void };
    };
    lp.resolvePath.mockImplementation((href) => "/p/" + href.split("#")[0]);
    return lp.setLinkHandler.mock.calls.at(-1)![0];
  }
  /** Minimal CodeMirror view over the fake editor's text of the active tab. */
  function fakeView() {
    const dispatch = vi.fn();
    const view = {
      state: {
        doc: {
          line: (n: number) => {
            const lines = ed.getText(st.app.activeId!).split("\n");
            return { from: lines.slice(0, n - 1).reduce((a, l) => a + l.length + 1, 0) };
          },
        },
      },
      dispatch,
      focus: vi.fn(),
    };
    (ed as unknown as { getView: () => unknown }).getView = () => view;
    return dispatch;
  }
  afterEach(() => {
    (ed as unknown as { getView: () => unknown }).getView = () => null;
  });

  test("[x](#sec-two) moves the cursor to the heading", async () => {
    await setup({ "/p/a.md": "# T\n\n## Sec two\n\n[jump](#sec-two)" });
    await open("/p/a.md");
    const dispatch = fakeView();
    await (await linkHandler())("#sec-two", "/p/a.md");
    expect(dispatch).toHaveBeenCalledWith(expect.objectContaining({ selection: { anchor: 5 } }));
  });

  test("unknown anchor: toast instead of silence", async () => {
    await setup({ "/p/a.md": "# T" });
    await open("/p/a.md");
    const dispatch = fakeView();
    await (await linkHandler())("#nope", "/p/a.md");
    expect(dispatch).not.toHaveBeenCalled();
    expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("app.headingNotFound"), "error");
  });

  test("other.md#second opens the file and jumps to the heading", async () => {
    await setup({ "/p/a.md": "[x](second.md#second)", "/p/second.md": "intro\n\n# Second" });
    await open("/p/a.md");
    const dispatch = fakeView();
    await (await linkHandler())("second.md#second", "/p/a.md");
    expect(st.activeTab()?.path).toBe("/p/second.md");
    expect(dispatch).toHaveBeenCalledWith(expect.objectContaining({ selection: { anchor: 7 } }));
  });
});

describe("file deleted outside Omega (#32)", () => {
  test("clean tab: marked deleted and dirty, closing asks first", async () => {
    await setup({ "/p/a.txt": "keep me" });
    const tab = await open("/p/a.txt");
    fs.files.delete("/p/a.txt");
    await st.syncFromDisk();
    expect(tab.deleted).toBe(true);
    expect(tab.dirty).toBe(true);
    expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("app.deletedOnDisk"));
    ui.nextChoice = "cancel";
    await st.closeTab(tab.id);
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(st.app.tabs).toHaveLength(1);
    expect(writes()).toEqual([]);
    expect(fs.files.has("/p/a.txt")).toBe(false);
  });

  test("dirty tab: autosave does not recreate the file, Ctrl+S does", async () => {
    await setup({ "/p/a.txt": "hello" });
    const tab = await open("/p/a.txt");
    ed.type(tab.id, "hello!");
    fs.files.delete("/p/a.txt"); // before the watcher noticed
    await vi.advanceTimersByTimeAsync(1000);
    await flush();
    expect(fs.files.has("/p/a.txt")).toBe(false);
    expect(tab.deleted).toBe(true);
    await st.flushAutosave();
    expect(fs.files.has("/p/a.txt")).toBe(false);
    expect(await st.save(tab.id)).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("hello!");
    expect(tab.deleted).toBe(false);
    expect(tab.dirty).toBe(false);
  });

  test("file comes back unchanged: the mark is cleared", async () => {
    await setup({ "/p/a.txt": "same" });
    const tab = await open("/p/a.txt");
    fs.files.delete("/p/a.txt");
    await st.syncFromDisk();
    fs.files.set("/p/a.txt", "same");
    await st.syncFromDisk();
    expect(tab.deleted).toBe(false);
    expect(tab.dirty).toBe(false);
  });
});

describe("quit with a tab deleted outside Omega (#32)", () => {
  test("asks before quitting instead of losing the buffer", async () => {
    await setup({ "/p/a.txt": "keep me", "/p/b.txt": "fine" });
    await open("/p/b.txt");
    const tab = await open("/p/a.txt");
    fs.files.delete("/p/a.txt");
    await st.syncFromDisk();
    expect(st.unsavedTabs().map((t) => t.id)).toEqual([tab.id]);
    const preventDefault = vi.fn();
    await win.onClose!({ preventDefault });
    expect(preventDefault).toHaveBeenCalled();
    expect(ui.confirm).toHaveBeenCalledWith(expect.stringContaining("app.quitUnsavedTitle"), expect.anything(), expect.anything(), true);
    expect(fs.files.has("/p/a.txt")).toBe(false);
  });
});

describe("spell check language per file (#45)", () => {
  beforeEach(() => localStorage.clear());

  test("choosing a language for one file leaves other files alone", async () => {
    await setup({ "/p/README.md": "a", "/p/notes/über.md": "b" });
    await open("/p/README.md");
    st.setSpellLang("en");
    st.setSpellLang("fr");
    expect(st.spellLangFor("/p/README.md")).toBe("fr");
    expect(st.spellLangFor("/p/notes/über.md")).toBe("de");
    expect(st.app.spellDefault).toBe("de");
  });

  test("without a file the choice sets the default", async () => {
    await setup({});
    st.newFile();
    st.setSpellLang("en");
    expect(st.app.spellDefault).toBe("en");
    expect(st.spellLangFor("/p/other.md")).toBe("en");
  });
});

describe("Markdown link to a folder (#48)", () => {
  async function linkHandler() {
    const lp = (await import("./markdown/livePreview")) as unknown as {
      setLinkHandler: { mock: { calls: [(href: string, from: string | null) => Promise<void>][] } };
      resolvePath: { mockImplementation(fn: (href: string) => string): void };
    };
    lp.resolvePath.mockImplementation((href) => "/p/" + href);
    return lp.setLinkHandler.mock.calls.at(-1)![0];
  }

  test("[Folder](notes): friendly toast, no read of the folder", async () => {
    await setup({ "/p/a.md": "[Folder](notes)", "/p/notes/x.md": "x" });
    await open("/p/a.md");
    await (await linkHandler())("notes", "/p/a.md");
    expect(ui.toast).toHaveBeenCalledWith(expect.stringContaining("app.linkIsFolder"), "error");
    expect(fs.calls.filter((c) => c.cmd === "read_file").map((c) => c.args.path)).toEqual(["/p/a.md"]);
    expect(st.app.tabs).toHaveLength(1);
  });

  test("a link to a file still opens it", async () => {
    await setup({ "/p/a.md": "[x](b.md)", "/p/b.md": "b" });
    await open("/p/a.md");
    await (await linkHandler())("b.md", "/p/a.md");
    await flush();
    expect(st.activeTab()?.path).toBe("/p/b.md");
    expect(ui.toast).not.toHaveBeenCalled();
  });
});

describe("LaTeX: background tab changing on disk (#50)", () => {
  test("is not compiled with the active tab's path", async () => {
    await setup({ "/p/chapters/one.tex": "\\section{Chapter one}", "/p/main.tex": "\\input{chapters/one}" });
    const one = await open("/p/chapters/one.tex");
    const main = await open("/p/main.tex");
    st.app.mode = "latex";
    const latexCtl = (await import("./latex/controller.svelte")) as unknown as { schedule: ReturnType<typeof vi.fn> };
    latexCtl.schedule.mockClear();
    fs.files.set("/p/chapters/one.tex", "\\section{Chapter one AGAIN}");
    await st.syncFromDisk();
    expect(ed.getText(one.id)).toBe("\\section{Chapter one AGAIN}");
    expect(latexCtl.schedule).not.toHaveBeenCalledWith(one.id, expect.anything());
    expect(latexCtl.schedule).not.toHaveBeenCalledWith(one.id, expect.anything(), expect.anything());
    // Edits in the active tab still compile it.
    ed.type(main.id, "\\input{chapters/one}\n");
    expect(latexCtl.schedule).toHaveBeenCalledWith(main.id, "/p/main.tex");
  });
});

describe("guest text in an unsaved tab and Metals", () => {
  const saveAs = async (id: string, path: string) => {
    const { save: dialog } = await import("@tauri-apps/plugin-dialog");
    vi.mocked(dialog).mockResolvedValueOnce(path);
    return st.save(id);
  };

  test("the project is paused before the host's Save As writes build.sbt", async () => {
    await setup({});
    const g = await import("./collab/guestChanges");
    st.newFile();
    const id = st.app.activeId!;
    ed.type(id, "evil := 1");
    g.noteGuestChange("g", null, `tab:${id}`);
    let pausedAtWrite: string | null = null;
    fs.beforeWrite = () => void (pausedAtWrite = g.metalsPausedBy("/w"));
    expect(await saveAs(id, "/w/build.sbt")).toBe(true);
    expect(fs.files.get("/w/build.sbt")).toBe("evil := 1");
    expect(pausedAtWrite).not.toBeNull();
  });

  test("a failed write keeps the pause pending for the next target", async () => {
    await setup({});
    const g = await import("./collab/guestChanges");
    st.newFile();
    const id = st.app.activeId!;
    ed.type(id, "evil := 1");
    g.noteGuestChange("g", null, `tab:${id}`);
    fs.failWrite = "disk full";
    expect(await saveAs(id, "/bad/build.sbt")).toBe(false);
    fs.failWrite = null;
    expect(await saveAs(id, "/w/build.sbt")).toBe(true);
    expect(g.metalsPausedBy("/w")).not.toBeNull();
  });
});

describe("language server documents follow the tab", () => {
  test("closing, saving and renaming go through the path, which maps to a private copy", async () => {
    await setup({ "/p/a": "x", "/p/b": "y" });
    lspDocs.close.mockClear();
    lspDocs.save.mockClear();
    const a = await open("/p/a");
    const b = await open("/p/b");
    await st.save(b.id);
    expect(lspDocs.save).toHaveBeenCalledWith("/p/b", "y");

    // `a` is in the background when it's renamed.
    st.pathMoved("/p/a", "/p/c");
    expect(lspDocs.close).toHaveBeenCalledWith("/p/a");
    expect(ed.refreshLanguage).toHaveBeenCalledWith(a.id, "/p/c");

    await st.closeTab(b.id);
    expect(lspDocs.close).toHaveBeenCalledWith("/p/b");
  });
});

describe("too large files (#174)", () => {
  const SIZE = 1024 * 1024 * 1024;
  /** `path` is refused by read_file; its start is "head text". */
  function tooLarge(path: string) {
    const read = fs.other;
    fs.other = (cmd: string, args: any) => {
      if (cmd === "file_info") return args.path === path ? { size: SIZE, too_large: true, preview: true, modified: 1 } : { size: 1, too_large: false, preview: false, modified: 1 };
      if (cmd === "read_file_head") return { text: "head text", size: SIZE };
      return read(cmd, args);
    };
    fs.beforeRead = async (p: string) => {
      if (p === path) throw "fs:too_large";
    };
  }
  const headTab = () => st.app.tabs.find((t) => t.headOf === "/p/big.log");

  test("warns, and Cancel opens nothing", async () => {
    await setup({ "/p/big.log": "" });
    tooLarge("/p/big.log");
    ui.nextChoice = "cancel";
    await st.openFile("/p/big.log");
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(ui.choose.mock.calls[0][1]).toContain("1 GB");
    expect(st.app.tabs).toHaveLength(0);
    expect(fs.calls.some((c) => c.cmd === "read_file_head")).toBe(false);
  });

  describe("going to a place in it from the language server", () => {
    async function navigator() {
      const { setLspHooks } = await import("./code/lspExtension");
      const hooks = vi.mocked(setLspHooks).mock.calls.at(-1)![0];
      const view = { state: EditorState.create({ doc: "one\ntwo\n" }), dispatch: vi.fn(), focus: vi.fn() };
      const getView = vi.spyOn(ed as any, "getView").mockReturnValue(view);
      onTestFinished(() => getView.mockRestore());
      return { navigate: hooks.navigate, view };
    }

    test("a cancelled warning leaves the cursor in the open file alone", async () => {
      await setup({ "/p/a.txt": "one\ntwo\n", "/p/big.log": "" });
      await open("/p/a.txt");
      tooLarge("/p/big.log");
      ui.nextChoice = "cancel";
      const { navigate, view } = await navigator();
      await navigate("/p/big.log", 1, 2);
      expect(st.activeTab()?.path).toBe("/p/a.txt");
      expect(view.dispatch).not.toHaveBeenCalled();
    });

    test("a failed open leaves it alone too", async () => {
      await setup({ "/p/a.txt": "one\ntwo\n" });
      await open("/p/a.txt");
      const { navigate, view } = await navigator();
      await navigate("/p/missing.txt", 1, 2);
      expect(st.activeTab()?.path).toBe("/p/a.txt");
      expect(view.dispatch).not.toHaveBeenCalled();
    });

    test("an opened file gets the cursor, also through a path with dots", async () => {
      await setup({ "/p/a.txt": "one\ntwo\n", "/p/b.txt": "one\ntwo\n" });
      await open("/p/a.txt");
      const { navigate, view } = await navigator();
      await navigate("/p/x/../b.txt", 1, 2);
      expect(st.activeTab()?.path).toBe("/p/b.txt");
      expect(view.dispatch).toHaveBeenCalledWith({ selection: { anchor: 6 }, scrollIntoView: true });
    });

    test("a reference selects its range, and can leave the keyboard where it is (#185)", async () => {
      await setup({ "/p/b.txt": "one\ntwo\n" });
      const { navigate, view } = await navigator();
      await navigate("/p/b.txt", 1, 0, { endLine: 1, endCh: 3, focus: false });
      expect(view.dispatch).toHaveBeenCalledWith({ selection: { anchor: 4, head: 7 }, scrollIntoView: true });
      expect(view.focus).not.toHaveBeenCalled();
      await navigate("/p/b.txt", 0, 1, { endLine: 0, endCh: 99 });
      expect(view.dispatch).toHaveBeenLastCalledWith({ selection: { anchor: 1, head: 3 }, scrollIntoView: true });
      expect(view.focus).toHaveBeenCalled();
    });

    test("an open tab's text is what previews read, else the disk's (#185)", async () => {
      await setup({ "/p/a.txt": "disk a\r\n", "/p/b.txt": "disk b\r\nline" });
      const tab = await open("/p/a.txt");
      ed.type(tab.id, "edited a");
      const { setLspHooks } = await import("./code/lspExtension");
      const hooks = vi.mocked(setLspHooks).mock.calls.at(-1)![0];
      expect(await hooks.readText!("/p/a.txt")).toBe("edited a");
      expect(await hooks.readText!("/p/b.txt")).toBe("disk b\nline");
      await expect(hooks.readText!("/p/none.txt")).rejects.toBeDefined();
    });

    test("the read-only start of the file counts as that file", async () => {
      await setup({ "/p/big.log": "" });
      tooLarge("/p/big.log");
      ui.nextChoice = "head";
      const { navigate, view } = await navigator();
      await navigate("/p/big.log", 0, 1);
      expect(headTab()).toBeTruthy();
      expect(view.dispatch).toHaveBeenCalledWith({ selection: { anchor: 1 }, scrollIntoView: true });
    });
  });

  test("a rename can't change a tab that shows only the start of its file (#186)", async () => {
    await setup({ "/p/a.txt": "one", "/p/big.log": "" });
    const a = await open("/p/a.txt");
    tooLarge("/p/big.log");
    ui.nextChoice = "head";
    await st.openFile("/p/big.log");
    const { renameHooks } = await import("./code/rename.svelte");
    expect(renameHooks.openDoc("/p/a.txt")).toBe(a.id);
    expect(renameHooks.openDoc("/p/big.log")).toBe("readonly");
    expect(renameHooks.openDoc("/p/closed.txt")).toBeNull();
  });

  test("the read-only start has no path and can never be saved over the file", async () => {
    await setup({ "/p/big.log": "original" });
    tooLarge("/p/big.log");
    ui.nextChoice = "head";
    await st.openFile("/p/big.log");
    const tab = headTab()!;
    expect(tab.path).toBeNull();
    expect(ed.getText(tab.id)).toBe("head text");
    expect(await st.save(tab.id)).toBe(false);
    expect(await st.save(tab.id, true)).toBe(false);
    await st.flushAutosave();
    expect(writes()).toEqual([]);
    expect(fs.files.get("/p/big.log")).toBe("original");
    // Opening it again finds the same tab, without asking.
    await st.openFile("/p/big.log");
    expect(st.app.tabs).toHaveLength(1);
    expect(ui.choose).toHaveBeenCalledTimes(1);
  });

  test("session restore doesn't ask, it only reports the file", async () => {
    await setup({ "/p/big.log": "" });
    tooLarge("/p/big.log");
    await st.openFile("/p/big.log", true);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(ui.toast).toHaveBeenCalledTimes(1);
    expect(st.app.tabs).toHaveLength(0);
  });

  test("a file that grew past the limit isn't overwritten by a save", async () => {
    await setup({ "/p/big.log": "small" });
    const tab = await open("/p/big.log");
    ed.type(tab.id, "small edit");
    tooLarge("/p/big.log");
    ui.nextChoice = null;
    expect(await st.save(tab.id)).toBe(false);
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
  });

  test("a large file we wrote ourselves saves without a question", async () => {
    await setup({ "/p/big.log": "small" });
    const tab = await open("/p/big.log");
    ed.type(tab.id, "small edit");
    const read = fs.other;
    fs.other = (cmd: string, args: any) => (cmd === "file_info" ? { size: 5, too_large: true, preview: true, modified: 1 } : read(cmd, args));
    fs.beforeRead = async () => {
      throw "fs:too_large";
    };
    expect(await st.save(tab.id)).toBe(true);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(writes()).toHaveLength(1);
  });
});

describe("large files opened in full, 8 to 64 MiB (#174)", () => {
  const MIB = 1024 * 1024;
  const PATH = "/p/mid.log";
  const bytes = (s: string) => new TextEncoder().encode(s).buffer;
  /** read_file refuses PATH; read_file_large returns what is in the fake file system. */
  function midSize(info: { size?: number; preview?: boolean; modified?: number } = {}) {
    const state = { size: 50 * MIB, preview: false, modified: 1, ...info };
    const other = fs.other;
    fs.other = (cmd: string, args: any) => {
      if (args?.path !== PATH) return other(cmd, args);
      if (cmd === "file_info") return { size: state.size, too_large: true, preview: state.preview, modified: state.modified };
      if (cmd === "read_file_large") {
        if (state.preview) throw "fs:too_large";
        return bytes(fs.files.get(PATH)!);
      }
      if (cmd === "read_file_head") return { text: "head", size: state.size };
      return other(cmd, args);
    };
    fs.beforeRead = async (p: string) => {
      if (p === PATH) throw "fs:too_large";
    };
    return state;
  }
  async function openMid(content = "one\ntwo\n", info = {}) {
    await setup({ [PATH]: content });
    const state = midSize(info);
    ui.nextChoice = "full";
    await st.openFile(PATH);
    ui.nextChoice = undefined;
    ui.choose.mockClear();
    const tab = st.app.tabs.find((t) => t.path === PATH)!;
    return { tab, state };
  }
  const largeReads = () => fs.calls.filter((c) => c.cmd === "read_file_large").length;

  test("warns first, Cancel reads nothing", async () => {
    await setup({ [PATH]: "x" });
    midSize();
    ui.nextChoice = "cancel";
    await st.openFile(PATH);
    expect(ui.choose.mock.calls[0][1]).toContain("app.large.fullMessage");
    expect(largeReads()).toBe(0);
    expect(st.app.tabs).toHaveLength(0);
  });

  test.each([
    [8 * MIB + 1, false, "app.large.fullMessage"],
    [64 * MIB, false, "app.large.fullMessage"],
    [64 * MIB + 1, true, "app.large.message"],
  ])("%d bytes get the matching offer", async (size, preview, message) => {
    await setup({ [PATH]: "x" });
    midSize({ size, preview });
    ui.nextChoice = "cancel";
    await st.openFile(PATH);
    expect(ui.choose.mock.calls[0][1]).toContain(message);
  });

  test("a file past 64 MiB by the time it's read falls back to the preview offer", async () => {
    await setup({ [PATH]: "x" });
    const state = midSize();
    ui.choose.mockImplementationOnce(async () => {
      state.preview = true;
      return "full";
    });
    ui.nextChoice = "head";
    await st.openFile(PATH);
    expect(st.app.tabs[0].headOf).toBe(PATH);
    expect(st.app.tabs[0].path).toBeNull();
  });

  test("keeps its real path, and Save round-trips CRLF and the BOM", async () => {
    const { tab } = await openMid("\uFEFFone\r\ntwo\r\n");
    expect(tab.path).toBe(PATH);
    expect(tab.large).toBe(true);
    expect(ed.getText(tab.id)).toBe("one\ntwo\n");
    ed.type(tab.id, "one\nTWO\n");
    expect(await st.save(tab.id)).toBe(true);
    expect(fs.files.get(PATH)).toBe("\uFEFFone\r\nTWO\r\n");
    expect(tab.dirty).toBe(false);
  });

  test("is never autosaved, and counts as unsaved when quitting", async () => {
    const { tab } = await openMid();
    ed.type(tab.id, "edited\n");
    await vi.advanceTimersByTimeAsync(5000);
    await st.flushAutosave();
    expect(writes()).toEqual([]);
    expect(st.unsavedTabs().map((t) => t.id)).toEqual([tab.id]);
  });

  test("an outside change is not overwritten without asking", async () => {
    const { tab } = await openMid();
    ed.type(tab.id, "mine\n");
    fs.files.set(PATH, "theirs\n");
    ui.nextChoice = null;
    expect(await st.save(tab.id)).toBe(false);
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
  });

  test("a file grown past 64 MiB is not overwritten without asking", async () => {
    const { tab, state } = await openMid();
    ed.type(tab.id, "mine\n");
    state.preview = true;
    state.size = 65 * MIB;
    ui.nextChoice = null;
    expect(await st.save(tab.id)).toBe(false);
    expect(ui.choose).toHaveBeenCalledTimes(1);
    expect(writes()).toEqual([]);
  });

  test("session restore only reports it and reads nothing", async () => {
    await setup({ [PATH]: "x" });
    midSize();
    await st.openFile(PATH, true);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(ui.toast).toHaveBeenCalledTimes(1);
    expect(largeReads()).toBe(0);
    expect(st.app.tabs).toHaveLength(0);
  });

  test("an outside change shows one notice, without re-reading the file", async () => {
    const { tab, state } = await openMid();
    const reads = largeReads();
    await st.syncFromDisk();
    expect(ui.toast).not.toHaveBeenCalled();
    state.modified = 2;
    await st.syncFromDisk();
    state.modified = 3;
    await st.syncFromDisk();
    expect(ui.toasts.filter((x) => x.text.includes("app.large.changedOnDisk"))).toHaveLength(1);
    expect(largeReads()).toBe(reads);
    expect(ed.getText(tab.id)).toBe("one\ntwo\n");
  });

  test("our own save doesn't count as an outside change", async () => {
    const { tab, state } = await openMid();
    ed.type(tab.id, "edited\n");
    state.modified = 2;
    await st.save(tab.id);
    await st.syncFromDisk();
    expect(ui.toast).not.toHaveBeenCalled();
  });

  test("a clean normal tab whose file grew past the limit shows one notice", async () => {
    await setup({ [PATH]: "small" });
    const tab = await open(PATH);
    midSize();
    await st.syncFromDisk();
    await st.syncFromDisk();
    expect(ui.toasts.filter((x) => x.text.includes("app.large.changedOnDisk"))).toHaveLength(1);
    expect(ed.getText(tab.id)).toBe("small");
  });

  test("a normal tab holding a 8-64 MiB text it wrote itself saves normally", async () => {
    await setup({ [PATH]: "small" });
    const tab = await open(PATH);
    ed.type(tab.id, "bigger");
    await st.save(tab.id);
    midSize();
    ed.type(tab.id, "bigger still");
    fs.files.set(PATH, "bigger");
    expect(await st.save(tab.id)).toBe(true);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(fs.files.get(PATH)).toBe("bigger still");
  });
});


describe("viewer tabs (#159)", () => {
  /** `file_info` answers from this stamp; null means the file is gone. */
  let modified: number | null;
  async function viewerSetup(files: Record<string, string>) {
    await setup(files);
    modified = 1;
    fs.other = (cmd: string, args: any) => {
      if (cmd !== "file_info") return null;
      if (modified === null || !fs.files.has(args.path)) throw "fs:not_found";
      return { size: 10, too_large: false, preview: false, modified };
    };
  }
  const viewer = (path: string) => st.app.tabs.find((t) => t.viewOf === path)!;

  test("images and PDFs open as viewers without reading text, in any case", async () => {
    await viewerSetup({ "/p/a.PNG": "\x89", "/p/b.pdf": "%PDF" });
    await st.openFile("/p/a.PNG");
    await st.openFile("/p/b.pdf");
    expect(viewer("/p/a.PNG").viewer).toBe("image");
    expect(viewer("/p/b.pdf").viewer).toBe("pdf");
    expect(viewer("/p/b.pdf").path).toBeNull();
    expect(fs.calls.some((c) => c.cmd === "read_file")).toBe(false);
  });

  test("opening it again activates the same tab", async () => {
    await viewerSetup({ "/p/a.png": "", "/p/t.txt": "x" });
    await st.openFile("/p/a.png");
    await open("/p/t.txt");
    await st.openFile("/p/a.png");
    expect(st.app.tabs).toHaveLength(2);
    expect(st.app.activeId).toBe(viewer("/p/a.png").id);
  });

  test("a missing file opens no tab and says so", async () => {
    await viewerSetup({});
    await st.openFile("/p/nope.png");
    expect(st.app.tabs).toHaveLength(0);
    expect(ui.toast).toHaveBeenCalled();
  });

  test("can't be saved, and stays clean", async () => {
    await viewerSetup({ "/p/a.png": "bytes" });
    await st.openFile("/p/a.png");
    expect(await st.save(viewer("/p/a.png").id)).toBe(false);
    expect(await st.save(viewer("/p/a.png").id, true)).toBe(false);
    expect(writes()).toHaveLength(0);
    expect(viewer("/p/a.png").dirty).toBe(false);
    expect(fs.files.get("/p/a.png")).toBe("bytes");
  });

  test("the editor behind it has no path, spell check or write access", async () => {
    await viewerSetup({ "/p/a.pdf": "" });
    await st.openFile("/p/a.pdf");
    const cfg = ed.activate.mock.calls.at(-1)![1] as { path: string | null; spell: unknown; headNote?: string };
    expect(cfg.path).toBeNull();
    expect(cfg.spell).toBeNull();
    expect(cfg.headNote).toBeTruthy();
  });

  test("a PDF tab in LaTeX mode starts no compile", async () => {
    await viewerSetup({ "/p/a.pdf": "" });
    const latex = await import("./latex/controller.svelte");
    st.setMode("latex");
    vi.mocked(latex.schedule).mockClear();
    await st.openFile("/p/a.pdf");
    expect(latex.schedule).not.toHaveBeenCalled();
    st.setMode("text");
  });

  test("an external change reloads the view, an unchanged file doesn't", async () => {
    await viewerSetup({ "/p/a.png": "" });
    await st.openFile("/p/a.png");
    await st.syncFromDisk(["/p/a.png"]);
    expect(viewer("/p/a.png").viewRev).toBe(0);
    modified = 2;
    await st.syncFromDisk(["/p/a.png"]);
    await vi.advanceTimersByTimeAsync(320); // a single quick write reloads promptly
    expect(viewer("/p/a.png").viewRev).toBe(1);
  });

  test("a deleted file marks the tab, closing asks nothing, and its return reloads", async () => {
    await viewerSetup({ "/p/a.png": "" });
    await st.openFile("/p/a.png");
    const tab = viewer("/p/a.png");
    fs.files.delete("/p/a.png");
    await st.syncFromDisk();
    expect(tab.deleted).toBe(true);
    expect(tab.dirty).toBe(false);
    expect(st.unsavedTabs()).toHaveLength(0);
    // The text tabs' message promises that Ctrl+S writes the file again; a viewer can't.
    expect(ui.toasts.at(-1)!.text).toContain("app.viewer.deleted");
    fs.files.set("/p/a.png", "");
    await st.syncFromDisk();
    await vi.advanceTimersByTimeAsync(320);
    expect(tab.deleted).toBe(false);
    expect(tab.viewRev).toBe(1);
    fs.files.delete("/p/a.png");
    await st.syncFromDisk();
    await st.closeTab(tab.id);
    expect(ui.choose).not.toHaveBeenCalled();
    expect(st.app.tabs).toHaveLength(0);
  });

  test("closing a viewer tab forgets its place", async () => {
    await viewerSetup({ "/p/a.pdf": "" });
    await st.openFile("/p/a.pdf");
    const tab = viewer("/p/a.pdf");
    const memory = await import("./viewerMemory");
    memory.rememberViewer(tab.id, { zoom: 2, anchor: { page: 5, fraction: 0 } });
    await st.closeTab(tab.id);
    expect(memory.viewerPlace(tab.id)).toBeUndefined();
  });

  test("a changed file reloads the view even when the stamp already looks known", async () => {
    await viewerSetup({ "/p/a.pdf": "" });
    await st.openFile("/p/a.pdf");
    const tab = viewer("/p/a.pdf");
    st.reloadViewerTab(tab.id);
    await vi.advanceTimersByTimeAsync(320);
    expect(tab.viewRev).toBe(1);
    await st.syncFromDisk(["/p/a.pdf"]);
    await vi.advanceTimersByTimeAsync(1000);
    expect(tab.viewRev).toBe(1); // the reload took the stamp, so no second one follows
  });

  describe("a file that is still being written", () => {
    const infoCalls = () => fs.calls.filter((c) => c.cmd === "file_info").length;

    test("reloads only when it has settled, and exactly once", async () => {
      await viewerSetup({ "/p/a.pdf": "" });
      await st.openFile("/p/a.pdf");
      const tab = viewer("/p/a.pdf");
      for (let i = 0; i < 40; i++) {
        modified = 100 + i;
        st.reloadViewerTab(tab.id); // every read of the open document fails meanwhile
        await st.syncFromDisk(["/p/a.pdf"]);
        await vi.advanceTimersByTimeAsync(100);
      }
      expect(tab.viewRev).toBe(0);
      await vi.advanceTimersByTimeAsync(3000);
      expect(tab.viewRev).toBe(1);
      await vi.advanceTimersByTimeAsync(5000);
      expect(tab.viewRev).toBe(1);
    });

    test("polls gently, with one wait per tab", async () => {
      await viewerSetup({ "/p/a.pdf": "" });
      await st.openFile("/p/a.pdf");
      const tab = viewer("/p/a.pdf");
      const before = infoCalls();
      for (let i = 0; i < 50; i++) st.reloadViewerTab(tab.id);
      for (let i = 0; i < 40; i++) {
        modified = 200 + i;
        await vi.advanceTimersByTimeAsync(100);
      }
      expect(infoCalls() - before).toBeLessThan(10);
    });

    test("never settling keeps the view without spinning, and the next event tries again", async () => {
      await viewerSetup({ "/p/a.pdf": "" });
      await st.openFile("/p/a.pdf");
      const tab = viewer("/p/a.pdf");
      st.reloadViewerTab(tab.id);
      for (let i = 0; i < 200; i++) {
        modified = 1000 + i;
        await vi.advanceTimersByTimeAsync(100);
      }
      expect(tab.viewRev).toBe(0);
      const idle = infoCalls();
      await vi.advanceTimersByTimeAsync(60_000);
      expect(infoCalls()).toBe(idle); // given up: no polling
      expect(tab.viewRev).toBe(0);
      await st.syncFromDisk(["/p/a.pdf"]);
      await vi.advanceTimersByTimeAsync(320);
      expect(tab.viewRev).toBe(1);
    });

    test("closing the tab or moving its file cancels the wait", async () => {
      await viewerSetup({ "/p/a.pdf": "", "/p/b.pdf": "" });
      await st.openFile("/p/a.pdf");
      await st.openFile("/p/b.pdf");
      const a = viewer("/p/a.pdf");
      const b = viewer("/p/b.pdf");
      st.reloadViewerTab(a.id);
      st.reloadViewerTab(b.id);
      await st.closeTab(a.id);
      st.pathMoved("/p/b.pdf", "/p/c.pdf");
      const rev = b.viewRev;
      await vi.advanceTimersByTimeAsync(2000);
      expect(b.viewRev).toBe(rev);
    });
  });

  test("a rename moves the tab", async () => {
    await viewerSetup({ "/p/d/a.png": "" });
    await st.openFile("/p/d/a.png");
    const tab = viewer("/p/d/a.png");
    st.pathMoved("/p/d", "/p/e");
    expect(tab.viewOf).toBe("/p/e/a.png");
    expect(tab.name).toBe("a.png");
  });

  test("an SVG opens as text on request, and as an image again after that tab closes", async () => {
    await viewerSetup({ "/p/a.svg": "<svg/>" });
    await st.openFile("/p/a.svg");
    await st.openViewerAsText(viewer("/p/a.svg").id);
    const text = st.app.tabs.find((t) => t.path === "/p/a.svg")!;
    expect(ed.getText(text.id)).toBe("<svg/>");
    expect(viewer("/p/a.svg")).toBeUndefined();
    await st.closeTab(text.id);
    await st.openFile("/p/a.svg");
    expect(viewer("/p/a.svg")).toBeDefined();
  });

  test("an SVG that isn't text falls back to the image", async () => {
    await viewerSetup({ "/p/a.svg": "x" });
    fs.beforeRead = async () => {
      throw "fs:not_utf8";
    };
    await st.openFile("/p/a.svg");
    await st.openViewerAsText(viewer("/p/a.svg").id);
    expect(viewer("/p/a.svg")).toBeDefined();
  });

  test("a line-targeted open shows an SVG as text, also over its viewer tab", async () => {
    await viewerSetup({ "/p/a.svg": "<svg/>", "/p/b.svg": "<svg/>" });
    await st.openFile("/p/a.svg", false, true);
    expect(st.app.tabs.find((t) => t.path === "/p/a.svg")).toBeDefined();
    await st.openFile("/p/b.svg");
    expect(viewer("/p/b.svg")).toBeDefined();
    await st.openFile("/p/b.svg", false, true);
    expect(viewer("/p/b.svg")).toBeUndefined();
    expect(st.activeTab()?.path).toBe("/p/b.svg");
  });

  test("a line-targeted open leaves binary kinds in their viewer", async () => {
    await viewerSetup({ "/p/a.png": "x", "/p/a.pdf": "x" });
    await st.openFile("/p/a.png", false, true);
    await st.openFile("/p/a.pdf", false, true);
    expect(viewer("/p/a.png")).toBeDefined();
    expect(viewer("/p/a.pdf")).toBeDefined();
    expect(fs.calls.some((c) => c.cmd === "read_file")).toBe(false);
  });

  test("closing the read-only head of an SVG clears its text choice", async () => {
    await viewerSetup({ "/p/a.svg": "<svg/>" });
    await st.openFile("/p/a.svg");
    const other = fs.other;
    fs.other = (cmd: string, args: any) => {
      if (cmd === "file_info") return { size: 1e9, too_large: true, preview: true, modified: 1 };
      if (cmd === "read_file_head") return { text: "<svg", size: 1e9 };
      return other(cmd, args);
    };
    fs.beforeRead = async () => {
      throw "fs:too_large";
    };
    ui.nextChoice = "head";
    await st.openViewerAsText(viewer("/p/a.svg").id);
    const head = st.app.tabs.find((t) => t.headOf === "/p/a.svg")!;
    expect(head).toBeDefined();
    await st.closeTab(head.id);
    await st.openFile("/p/a.svg");
    expect(viewer("/p/a.svg")).toBeDefined();
  });

  test("a language override keeps an SVG as text", async () => {
    await viewerSetup({ "/p/a.svg": "<svg/>" });
    const { setLanguageOverride } = await import("./code/langOverride.svelte");
    setLanguageOverride("/p/a.svg", "xml");
    await st.openFile("/p/a.svg");
    expect(st.app.tabs[0].path).toBe("/p/a.svg");
    expect(st.app.tabs[0].viewOf).toBeUndefined();
    setLanguageOverride("/p/a.svg", null);
  });

  test("a language override on a binary image still shows the image", async () => {
    await viewerSetup({ "/p/a.png": "x" });
    fs.beforeRead = async () => {
      throw "fs:not_utf8";
    };
    const { setLanguageOverride } = await import("./code/langOverride.svelte");
    setLanguageOverride("/p/a.png", "xml");
    await st.openFile("/p/a.png");
    expect(viewer("/p/a.png")).toBeDefined();
    setLanguageOverride("/p/a.png", null);
  });
});

describe("every tab keeps its mode (#302)", () => {
  beforeEach(async () => {
    modeMap.on = true;
    onTestFinished(() => void (modeMap.on = false));
    await setup({ "/p/a.ts": "x", "/p/b.md": "y", "/p/c.txt": "z", "/p/d.log": "w" });
  });

  test("switching tabs brings back the mode of each file", async () => {
    const ts = await open("/p/a.ts");
    const md = await open("/p/b.md");
    expect(st.app.mode).toBe("markdown");
    st.activate(ts.id);
    expect(st.app.mode).toBe("code");
    st.activate(md.id);
    expect(st.app.mode).toBe("markdown");
  });

  test("a mode picked for a tab stays with it", async () => {
    const md = await open("/p/b.md");
    st.setMode("text");
    const ts = await open("/p/a.ts");
    expect(st.app.mode).toBe("code");
    st.activate(md.id);
    expect(st.app.mode).toBe("text");
    st.activate(ts.id);
    expect(st.app.mode).toBe("code");
  });

  test("a file without a clear mode keeps the one it was opened in", async () => {
    await open("/p/b.md");
    const log = await open("/p/d.log");
    expect(st.app.mode).toBe("markdown");
    const txt = await open("/p/c.txt");
    expect(st.app.mode).toBe("text");
    st.activate(log.id);
    expect(st.app.mode).toBe("markdown");
    st.activate(txt.id);
    expect(st.app.mode).toBe("text");
  });
});

describe("editor groups (#219)", () => {
  const groupIds = () => Object.keys(st.app.groups.groups);
  const tabsOf = (gid: string) => st.app.groups.groups[gid].tabs;

  test("split shows the active file in a new focused group; closing it there keeps the file open", async () => {
    await setup({ "/p/a.py": "x = 1\n", "/p/n.md": "# n\n" });
    const a = await open("/p/a.py");
    const gid = st.splitGroup("right")!;
    expect(groupIds()).toHaveLength(2);
    expect(st.app.groups.focused).toBe(gid);
    expect(tabsOf(gid)).toEqual([a.id]);
    expect(st.app.activeId).toBe(a.id);
    await st.closeInGroup(gid, a.id);
    expect(groupIds()).toEqual(["main"]);
    expect(st.app.tabs.map((t) => t.id)).toEqual([a.id]);
    expect(st.app.activeId).toBe(a.id);
  });

  test("opening a file goes to the focused group; one shown elsewhere gets that group focused", async () => {
    await setup({ "/p/a.py": "x = 1\n", "/p/n.md": "# n\n" });
    const a = await open("/p/a.py");
    const gid = st.splitGroup("right", "main", null)!;
    const n = await open("/p/n.md");
    expect(tabsOf(gid)).toEqual([n.id]);
    expect(tabsOf("main")).toEqual([a.id]);
    await st.openFile("/p/a.py");
    expect(st.app.groups.focused).toBe("main");
    expect(st.app.activeId).toBe(a.id);
  });

  test("each group keeps its own mode for the same file; the window mode follows the focus", async () => {
    modeMap.on = true;
    await setup({ "/p/n.md": "# n\n" });
    const n = await open("/p/n.md");
    modeMap.on = false;
    expect(st.app.mode).toBe("markdown");
    const gid = st.splitGroup("right")!;
    st.setMode("code");
    expect(st.app.groups.groups[gid].modes[n.id]).toBe("code");
    expect(st.app.groups.groups.main.modes[n.id]).toBe("markdown");
    st.focusGroup("main");
    expect(st.app.mode).toBe("markdown");
    expect(st.shownModes().sort()).toEqual(["code", "markdown"]);
    expect(st.groupMode(gid)).toBe("code");
  });

  test("closing a file closes it in every group; an emptied group goes", async () => {
    await setup({ "/p/a.py": "x = 1\n", "/p/b.py": "y = 2\n" });
    const a = await open("/p/a.py");
    const b = await open("/p/b.py");
    const gid = st.splitGroup("right", "main", a.id)!;
    await st.closeTab(a.id);
    expect(groupIds()).toEqual(["main"]);
    expect(tabsOf("main")).toEqual([b.id]);
    expect(st.app.groups.focused).toBe("main");
    expect(st.app.activeId).toBe(b.id);
    expect(ed.destroyPane).toHaveBeenCalledWith(gid);
  });

  test("dragging a tab: into another group, to a group's edge, and joining all back", async () => {
    await setup({ "/p/a.py": "", "/p/b.py": "", "/p/c.py": "" });
    const a = await open("/p/a.py");
    const b = await open("/p/b.py");
    const c = await open("/p/c.py");
    st.moveTab(c.id, "main", "main", { side: "down" });
    const down = st.app.groups.focused;
    expect(tabsOf("main")).toEqual([a.id, b.id]);
    expect(tabsOf(down)).toEqual([c.id]);
    st.moveTab(a.id, "main", down, { index: 0 });
    expect(tabsOf(down)).toEqual([a.id, c.id]);
    expect(tabsOf("main")).toEqual([b.id]);
    // Moving the last tab out removes its group.
    st.moveTab(b.id, "main", down, {});
    expect(groupIds()).toEqual([down]);
    st.splitGroup("right");
    st.joinGroups();
    expect(groupIds()).toHaveLength(1);
    expect(new Set(tabsOf(st.app.groups.focused))).toEqual(new Set([a.id, b.id, c.id]));
  });

  test("Ctrl+Tab cycles within the focused group", async () => {
    await setup({ "/p/a.py": "", "/p/b.py": "", "/p/c.py": "" });
    const a = await open("/p/a.py");
    await open("/p/b.py");
    const gid = st.splitGroup("right", "main", null)!;
    const c = await open("/p/c.py");
    st.activateIn(gid, a.id);
    st.cycleTab(1);
    expect(st.app.activeId).toBe(c.id);
    st.cycleTab(1);
    expect(st.app.activeId).toBe(a.id);
  });
});
