// Crash recovery (#170): unsaved content is kept while a tab is unsaved and comes back after the
// app was killed. The editor, dialogs and the backend are faked; the recovery folder is a map.
import { afterEach, beforeAll, beforeEach, describe, expect, test, vi } from "vitest";
import { fakeFs, flush, type FakeEditor, type FakeFs, type FakeUi } from "../test/fakes";
import { parseEntry } from "./recoveryData";

vi.mock("./editor", async () => (await import("../test/fakes")).fakeEditor());
vi.mock("./ui.svelte", async () => ({ ui: (await import("../test/fakes")).fakeUi() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(async () => null), save: vi.fn(async () => null) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
const win = vi.hoisted(() => ({ onClose: null as null | ((e: { preventDefault(): void }) => Promise<void>), destroyed: 0 }));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: async (fn: typeof win.onClose) => ((win.onClose = fn), () => {}),
    destroy: async () => void win.destroyed++,
  }),
}));
vi.mock("./latex/controller.svelte", () => ({ schedule: vi.fn() }));
vi.mock("./code/lspExtension", () => ({ setLspHooks: vi.fn() }));
vi.mock("./code/lsp.svelte", () => ({ allClients: () => [], fileUri: (p: string) => "file://" + p, closeLspDoc: vi.fn(), saveLspDoc: vi.fn(async () => {}), notifyFilesChanged: vi.fn() }));
vi.mock("./markdown/livePreview", () => ({ setLinkHandler: vi.fn(), resolvePath: vi.fn() }));
vi.mock("./modes", () => ({ modeForPath: () => null }));
vi.mock("./fsWatch.svelte", () => ({ onFilesChanged: vi.fn(), watchRoot: vi.fn() }));
vi.mock("./i18n/index.svelte", () => ({ t: (k: string, p?: object) => (p ? `${k} ${JSON.stringify(p)}` : k) }));

let fs: FakeFs;
let ed: FakeEditor;
let ui: FakeUi;
let st: typeof import("./state.svelte");
let rec: typeof import("./recovery.svelte");
/** The recovery folder of this window: tab id → entry. Survives a "restart". */
let folder: Map<string, string>;

/** A fresh app (as after a restart) on the given files; the recovery folder stays as it is. */
async function start(files: Record<string, string>, session: string[] = []) {
  vi.resetModules();
  fs = fakeFs(files);
  fs.other = (cmd, args) => {
    if (cmd === "recovery_write") return void folder.set(args.id, args.data);
    if (cmd === "recovery_remove") return void folder.delete(args.id);
    if (cmd === "recovery_clear") return void folder.clear();
    if (cmd === "recovery_list") return [...folder.values()];
    return null;
  };
  ed = (await import("./editor")) as unknown as FakeEditor;
  ui = ((await import("./ui.svelte")) as unknown as { ui: FakeUi }).ui;
  ed.reset();
  ui.reset();
  st = await import("./state.svelte");
  rec = await import("./recovery.svelte");
  for (const f of session) await st.openFile(f, true); // what restoreTabs brings back first
  return rec.restoreRecovery();
}

const texts = () => [...folder.values()].map((d) => parseEntry(d)!.text).sort();
const writes = () => fs.calls.filter((c) => c.cmd === "write_file").map((c) => c.args);
const settle = async () => {
  await vi.advanceTimersByTimeAsync(2000);
  await rec.flushRecovery();
  await flush();
};

beforeAll(async () => {
  await import("./state.svelte");
}, 60_000);
beforeEach(() => {
  vi.useFakeTimers();
  folder = new Map();
  win.destroyed = 0;
});
afterEach(() => {
  vi.useRealTimers();
});

describe("keeping unsaved content", () => {
  test("an untitled tab is written once typing pauses and goes when it is discarded", async () => {
    await start({});
    st.newFile();
    const id = st.app.activeId!;
    ed.type(id, "draft");
    await vi.advanceTimersByTimeAsync(500);
    expect(folder.size).toBe(0); // still typing
    await settle();
    expect(texts()).toEqual(["draft"]);
    const e = parseEntry(folder.get(id)!)!;
    expect(e).toMatchObject({ id, path: null, name: st.app.tabs[0].name });
    ed.type(id, "draft 2");
    await settle();
    expect(texts()).toEqual(["draft 2"]);
    await st.closeTab(id, true);
    await settle();
    expect(folder.size).toBe(0);
  });

  test("goes on writing during long typing", async () => {
    await start({});
    st.newFile();
    const id = st.app.activeId!;
    for (let i = 0; i < 25; i++) {
      ed.type(id, `x${i}`);
      await vi.advanceTimersByTimeAsync(500);
    }
    await flush();
    expect(folder.size).toBe(1);
  });

  test("an edit whose autosave failed is kept until a save works", async () => {
    await start({ "/p/a.txt": "disk\n" });
    await st.openFile("/p/a.txt");
    const id = st.app.activeId!;
    fs.failWrite = "Permission denied";
    ed.type(id, "edited\n");
    await settle();
    expect(st.app.tabs[0].dirty).toBe(true);
    expect(texts()).toEqual(["edited\n"]);
    expect(parseEntry(folder.get(id)!)!.path).toBe("/p/a.txt");
    fs.failWrite = null;
    expect(await st.save(id)).toBe(true);
    await settle();
    expect(folder.size).toBe(0);
  });

  test("closing a window with nothing unsaved empties the folder", async () => {
    await start({ "/p/a.txt": "disk\n" });
    await st.openFile("/p/a.txt");
    ed.type(st.app.activeId!, "saved soon\n");
    await settle();
    folder.set("stale", "{}");
    await win.onClose!({ preventDefault() {} });
    expect(folder.size).toBe(0);
  });

  test("closing the window and letting unsaved work go empties the folder", async () => {
    await start({});
    st.newFile();
    ed.type(st.app.activeId!, "lost on purpose");
    await settle();
    expect(folder.size).toBe(1);
    ui.confirm.mockResolvedValueOnce(false);
    await win.onClose!({ preventDefault() {} });
    expect(folder.size).toBe(1); // cancelled: still there
    await win.onClose!({ preventDefault() {} });
    expect(win.destroyed).toBe(1);
    expect(folder.size).toBe(0);
  });
});

describe("after the app was killed", () => {
  /** First run: unsaved content in an untitled tab and in a file whose autosave failed, then a kill. */
  async function crash() {
    await start({ "/p/a.txt": "disk\n" });
    st.newFile();
    ed.type(st.app.activeId!, "never saved");
    await st.openFile("/p/a.txt");
    fs.failWrite = "disk full";
    ed.type(st.app.activeId!, "unsaved edit\n");
    await settle();
    expect(texts()).toEqual(["never saved", "unsaved edit\n"]);
    // Killed: no close handler runs, the folder stays as it is.
  }

  test("unsaved content comes back, marked as recovered, and isn't written on its own", async () => {
    await crash();
    const n = await start({ "/p/a.txt": "disk\n" });
    expect(n).toBe(2);
    expect(ui.toasts.some((x) => x.text.startsWith("app.recovery.restored"))).toBe(true);
    const file = st.app.tabs.find((x) => x.path === "/p/a.txt")!;
    const untitled = st.app.tabs.find((x) => !x.path)!;
    expect(ed.getText(file.id)).toBe("unsaved edit\n");
    expect(ed.savedText(file.id)).toBe("disk\n");
    expect(file).toMatchObject({ dirty: true, recovered: true });
    expect(ed.getText(untitled.id)).toBe("never saved");
    expect(untitled).toMatchObject({ dirty: true, recovered: true });
    // Not autosaved: the user decides; quitting asks.
    await vi.advanceTimersByTimeAsync(5000);
    await st.flushAutosave();
    expect(writes()).toEqual([]);
    expect(st.unsavedTabs()).toHaveLength(2);
    // Still kept, under the tabs' current ids, in case of another crash.
    await settle();
    expect(texts()).toEqual(["never saved", "unsaved edit\n"]);
    expect([...folder.keys()].sort()).toEqual([file.id, untitled.id].sort());
    // Saving keeps the change and ends the recovery.
    expect(await st.save(file.id)).toBe(true);
    expect(fs.files.get("/p/a.txt")).toBe("unsaved edit\n");
    expect(file.recovered).toBe(false);
    await settle();
    expect(texts()).toEqual(["never saved"]);
  });

  test("a file that is open from the session gets the content", async () => {
    await crash();
    await start({ "/p/a.txt": "disk\n" }, ["/p/a.txt"]);
    const tabs = st.app.tabs.filter((x) => x.path === "/p/a.txt");
    expect(tabs).toHaveLength(1);
    expect(ed.getText(tabs[0].id)).toBe("unsaved edit\n");
    expect(tabs[0].recovered).toBe(true);
    // The old entry moved to the tab's new id.
    await settle();
    expect(texts()).toEqual(["never saved", "unsaved edit\n"]);
    expect(folder.has(tabs[0].id)).toBe(true);
  });

  test("a file that already has the content is left alone", async () => {
    await crash();
    await start({ "/p/a.txt": "unsaved edit\n" });
    expect(st.app.tabs.map((x) => x.path)).toEqual([null]);
    await settle();
    expect(texts()).toEqual(["never saved"]);
  });

  test("a file that is gone comes back unsaved under its path", async () => {
    await crash();
    await start({});
    const file = st.app.tabs.find((x) => x.path === "/p/a.txt")!;
    expect(file).toMatchObject({ dirty: true, recovered: true, deleted: true, name: "a.txt" });
    expect(ed.getText(file.id)).toBe("unsaved edit\n");
  });

  test("discarding a recovered tab removes its entry", async () => {
    await crash();
    await start({ "/p/a.txt": "disk\n" });
    for (const tab of [...st.app.tabs]) await st.closeTab(tab.id, true);
    await settle();
    expect(folder.size).toBe(0);
  });

  test("broken entries are ignored", async () => {
    folder.set("x", "{not json");
    folder.set("y", JSON.stringify({ v: 2, id: "y", text: "?" }));
    expect(await start({})).toBe(0);
    expect(st.app.tabs).toEqual([]);
  });
});
