// Local file history (#171): which files have one, how versions are grouped, and what keepVersion
// asks the backend for. The backend is faked.
import { beforeEach, describe, expect, test, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn(async (_cmd: string, _args?: Record<string, unknown>): Promise<unknown> => true));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

let h: typeof import("./history.svelte");

beforeEach(async () => {
  localStorage.clear();
  invoke.mockClear();
  vi.resetModules();
  h = await import("./history.svelte");
});

describe("hasHistory", () => {
  test("only local files", () => {
    expect(h.hasHistory("/home/u/notes.md")).toBe(true);
    expect(h.hasHistory("C:/Users/u/a.tex")).toBe(true);
    expect(h.hasHistory("collab:notes.md")).toBe(false);
    expect(h.hasHistory("ssh://abc/home/u/a.py")).toBe(false);
    expect(h.hasHistory(null)).toBe(false);
    expect(h.hasHistory("")).toBe(false);
  });

  test("openHistory ignores files without one", () => {
    h.openHistory("collab:x.md");
    expect(h.historyView.file).toBe(null);
    h.openHistory("/p/x.md");
    expect(h.historyView.file).toBe("/p/x.md");
  });
});

describe("keepVersion", () => {
  test("passes the reason and an open tab's text", async () => {
    await h.keepVersion("/p/a.md", "replace", "typed");
    await h.keepVersion("/p/b.md", "rename");
    expect(invoke.mock.calls).toEqual([
      ["history_keep", { path: "/p/a.md", reason: "replace", content: "typed" }],
      ["history_keep", { path: "/p/b.md", reason: "rename", content: null }],
    ]);
  });

  test("does nothing for remote files or when turned off", async () => {
    await h.keepVersion("collab:a.md", "replace");
    h.setLocalHistory(false);
    expect(invoke).toHaveBeenLastCalledWith("history_set_enabled", { on: false });
    invoke.mockClear();
    await h.keepVersion("/p/a.md", "replace");
    expect(invoke).not.toHaveBeenCalled();
    expect(localStorage.getItem("localHistory")).toBe("false");
  });

  test("a backend error doesn't stop the change", async () => {
    invoke.mockRejectedValueOnce(new Error("boom"));
    await expect(h.keepVersion("/p/a.md", "replace")).resolves.toBeUndefined();
  });

  test("the stored choice survives a restart", async () => {
    localStorage.setItem("localHistory", "false");
    vi.resetModules();
    h = await import("./history.svelte");
    expect(h.historySettings.enabled).toBe(false);
    h.initLocalHistory();
    expect(invoke).toHaveBeenCalledWith("history_set_enabled", { on: false });
  });
});

describe("groupByDay", () => {
  const now = new Date(2026, 11, 3, 15, 0).getTime();
  const at = (d: number, hh: number) => ({ id: `${d}${hh}-save`, time: new Date(2026, 11, d, hh).getTime(), reason: "save", size: 1 });

  test("today, yesterday, then dates, newest first", () => {
    const g = h.groupByDay([at(3, 14), at(3, 9), at(2, 23), at(2, 1), at(1, 12)], now);
    expect(g.map((x) => x.day).slice(0, 2)).toEqual(["today", "yesterday"]);
    expect(g.map((x) => x.versions.length)).toEqual([2, 2, 1]);
    expect(g[2].day).not.toMatch(/today|yesterday/);
  });

  test("yesterday across a month boundary", () => {
    const first = new Date(2026, 11, 1, 8).getTime();
    expect(h.dayOf(new Date(2026, 10, 30, 22).getTime(), first)).toBe("yesterday");
  });
});
