// #185: the References view's state – lookups racing, reading files for previews, F4 through results.
import { beforeEach, expect, test, vi } from "vitest";
import { beginLookup, buildResults, clearReferences, finishLookup, isLatest, refs, stepReference } from "./references.svelte";

const parts = () => ({ symbol: "x", hidden: 0, open: vi.fn(async () => {}), label: (p: string) => p });
const ref = (path: string, line: number) => ({ path, line, character: 0, endLine: line, endCharacter: 1 });

beforeEach(() => clearReferences());

test("only the newest lookup can finish; an older answer is dropped", async () => {
  const a = beginLookup("a");
  const b = beginLookup("b");
  expect(isLatest(a)).toBe(false);
  expect(finishLookup(a, await buildResults([ref("/a", 0)], null, async () => "x", { ...parts(), symbol: "a" }))).toBe(false);
  expect(refs.results).toBeNull();
  expect(refs.loading?.symbol).toBe("b");
  const reveal = refs.reveal;
  expect(finishLookup(b, await buildResults([ref("/b", 0)], null, async () => "x", { ...parts(), symbol: "b" }))).toBe(true);
  expect(refs.results?.symbol).toBe("b");
  expect(refs.loading).toBeNull();
  expect(refs.reveal).toBe(reveal + 1);
});

test("nothing found keeps the last results on screen", async () => {
  finishLookup(beginLookup("a"), await buildResults([ref("/a", 0)], null, async () => "x", parts()));
  const before = refs.results;
  finishLookup(beginLookup("b"), null);
  expect(refs.results).toBe(before);
  expect(refs.loading).toBeNull();
});

test("a slow lookup shows its progress after a moment", async () => {
  vi.useFakeTimers();
  try {
    const slow = refs.slow;
    const id = beginLookup("a");
    await vi.advanceTimersByTimeAsync(399);
    expect(refs.slow).toBe(slow);
    await vi.advanceTimersByTimeAsync(1);
    expect(refs.slow).toBe(slow + 1);
    finishLookup(id, null);
    beginLookup("fast");
    finishLookup(refs.loading!.id, null);
    await vi.advanceTimersByTimeAsync(1000);
    expect(refs.slow).toBe(slow + 1);
  } finally {
    vi.useRealTimers();
  }
});

test("files are read once each, a few at a time; a failing read only loses its preview", async () => {
  let running = 0, peak = 0;
  const read = vi.fn(async (p: string) => {
    running++;
    peak = Math.max(peak, running);
    await new Promise((r) => setTimeout(r, 1));
    running--;
    if (p === "/f3") throw new Error("gone");
    return "a\nb\n";
  });
  const locs = Array.from({ length: 40 }, (_, i) => ref(`/f${i % 20}`, i % 2));
  const r = await buildResults(locs, null, read, parts(), 4);
  expect(read).toHaveBeenCalledTimes(20);
  expect(peak).toBeLessThanOrEqual(4);
  expect(r.total).toBe(40);
  const f3 = r.groups.find((g) => g.path === "/f3")!;
  expect(f3.items.every((i) => i.preview === null)).toBe(true);
  expect(r.groups.find((g) => g.path === "/f1")!.items[1].preview?.text).toBe("b");
});

test("F4 walks through all references, opening a folded file on the way", async () => {
  const p = parts();
  finishLookup(beginLookup("x"), await buildResults([ref("/a", 0), ref("/a", 1), ref("/b", 0)], null, async () => "x\ny", p));
  refs.collapsed["/b"] = true;
  expect(stepReference(1)).toBe(true);
  expect(stepReference(1)).toBe(true);
  expect(stepReference(1)).toBe(true);
  expect(refs.current).toEqual({ group: 1, item: 0 });
  expect(refs.collapsed["/b"]).toBeUndefined();
  stepReference(1);
  expect(refs.current).toEqual({ group: 0, item: 0 });
  stepReference(-1);
  expect(refs.current).toEqual({ group: 1, item: 0 });
  expect(p.open).toHaveBeenCalledTimes(5);
  clearReferences();
  expect(stepReference(1)).toBe(false);
});
