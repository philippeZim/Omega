import { describe, it, expect, vi, beforeEach } from "vitest";

const h = vi.hoisted(() => ({
  version: "0.2.1",
  stages: [] as string[],
  invoke: vi.fn(),
  toast: vi.fn(),
  update: null as unknown,
}));

vi.mock("@tauri-apps/plugin-updater", () => ({ check: vi.fn(async () => h.update) }));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: vi.fn(async () => h.version) }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string) => h.invoke(cmd) }));
vi.mock("./ui.svelte", () => ({
  ui: { toast: h.toast, choose: vi.fn(async () => "install"), confirm: vi.fn(async () => true) },
}));
vi.mock("./state.svelte", () => ({ flushAutosave: vi.fn(async () => {}), unsavedTabs: () => [] }));

async function load() {
  vi.resetModules();
  const mod = await import("./updater.svelte");
  await Promise.resolve();
  await Promise.resolve();
  return mod;
}

beforeEach(() => {
  localStorage.clear();
  h.version = "0.2.1";
  h.stages = [];
  h.toast.mockReset();
  h.invoke.mockReset();
});

describe("updater progress (#310)", () => {
  it("goes through download, install and restart, then relaunches", async () => {
    vi.useFakeTimers({ toFake: ["setTimeout"] });
    const { updater, checkForUpdates } = await load();
    h.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "windows_unsaved") return 0;
      if (cmd === "window_relaunch") h.stages.push(`relaunch:${updater.stage}`);
    });
    h.update = {
      version: "0.2.2",
      currentVersion: "0.2.1",
      body: "",
      downloadAndInstall: async (cb: (ev: unknown) => void) => {
        cb({ event: "Started", data: { contentLength: 1000 } });
        cb({ event: "Progress", data: { chunkLength: 400 } });
        h.stages.push(`${updater.stage}:${updater.done}/${updater.total}`);
        cb({ event: "Finished" });
        h.stages.push(updater.stage);
      },
    };
    const run = checkForUpdates(true);
    await vi.waitFor(() => expect(updater.stage).toBe("restart"));
    expect(updater.target).toBe("0.2.2");
    expect(localStorage.getItem("update.installed")).toBe("0.2.2");
    expect(h.stages).toEqual(["download:400/1000", "install"]);
    await vi.runAllTimersAsync();
    await run;
    expect(h.stages).toEqual(["download:400/1000", "install", "relaunch:restart"]);
    expect(updater.stage).toBe("");
    vi.useRealTimers();
  });

  it("hides the card and reports the error when the download fails", async () => {
    const { updater, checkForUpdates } = await load();
    h.invoke.mockResolvedValue(0);
    h.update = { version: "0.2.2", currentVersion: "0.2.1", downloadAndInstall: async () => { throw new Error("offline"); } };
    await checkForUpdates(true);
    expect(updater.stage).toBe("");
    expect(h.toast).toHaveBeenLastCalledWith(expect.stringContaining("offline"), "error");
    expect(localStorage.getItem("update.installed")).toBeNull();
  });

  it("confirms the update once after the restart into the new version", async () => {
    localStorage.setItem("update.installed", "0.2.1");
    await load();
    await vi.waitFor(() => expect(h.toast).toHaveBeenCalledWith(expect.stringContaining("0.2.1")));
    expect(localStorage.getItem("update.installed")).toBeNull();
  });

  it("stays quiet when the new version did not start", async () => {
    localStorage.setItem("update.installed", "0.2.2");
    await load();
    await Promise.resolve();
    expect(h.toast).not.toHaveBeenCalled();
    expect(localStorage.getItem("update.installed")).toBeNull();
  });
});
