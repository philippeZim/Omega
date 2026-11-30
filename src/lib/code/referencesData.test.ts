// Find All References (#185): parsing answers, previews, grouping and moving through results.
import { describe, expect, test } from "vitest";
import { groupRefs, linesOf, parsePreview, previewOf, previewsFrom, PREVIEW_MAX, refLocations, refRows, sortRefs, stepRef, type RefLoc } from "./referencesData";

const loc = (uri: string, l1: number, c1: number, l2 = l1, c2 = c1 + 1) => ({ uri, range: { start: { line: l1, character: c1 }, end: { line: l2, character: c2 } } });
const id = (u: string) => u;
const ref = (path: string, line: number, character = 0, endCharacter = character + 1): RefLoc => ({ path, line, character, endLine: line, endCharacter });

describe("refLocations", () => {
  test("reads Locations and LocationLinks, once each", () => {
    const res = [
      loc("a", 1, 2, 1, 5),
      loc("a", 1, 2, 1, 5), // twice from the server
      { targetUri: "b", targetRange: { start: { line: 0, character: 0 }, end: { line: 9, character: 0 } }, targetSelectionRange: { start: { line: 3, character: 4 }, end: { line: 3, character: 7 } } },
    ];
    expect(refLocations(res, id)).toEqual([
      { path: "a", line: 1, character: 2, endLine: 1, endCharacter: 5 },
      { path: "b", line: 3, character: 4, endLine: 3, endCharacter: 7 },
    ]);
  });

  test("skips malformed entries and URIs the caller can't read; null and a single Location work", () => {
    const res = [null, 3, { uri: 5 }, { uri: "x", range: { start: { line: -1, character: 0 } } }, { uri: "x", range: { start: { line: 1.5, character: 0 } } }, loc("bad", 0, 0), loc("ok", 2, 0)];
    expect(refLocations(res, (u) => (u === "bad" ? (() => { throw new URIError(); })() : u)).map((l) => l.path)).toEqual(["ok"]);
    expect(refLocations(null, id)).toEqual([]);
    expect(refLocations({ error: "x" }, id)).toEqual([]);
    expect(refLocations(loc("one", 0, 1), id)).toHaveLength(1);
  });

  test("an end before the start, or none, marks just the start", () => {
    expect(refLocations([loc("a", 4, 6, 4, 2)], id)[0]).toMatchObject({ endLine: 4, endCharacter: 6 });
    expect(refLocations([{ uri: "a", range: { start: { line: 1, character: 2 } } }], id)[0]).toMatchObject({ endLine: 1, endCharacter: 2 });
  });
});

describe("linesOf", () => {
  test("returns the wanted lines without their endings", () => {
    const text = "zero\r\none\n\nthree";
    expect(Object.fromEntries(linesOf(text, [3, 0, 1, 2, 1]))).toEqual({ 0: "zero", 1: "one", 2: "", 3: "three" });
  });
  test("lines past the end and nonsense numbers are missing", () => {
    expect([...linesOf("a\nb\n", [1, 2, 5, -1, 1.5]).entries()]).toEqual([[1, "b"], [2, ""]]);
    expect([...linesOf("", [0]).entries()]).toEqual([[0, ""]]);
  });
  test("a large file is scanned only to the last wanted line", () => {
    const big = "x\n".repeat(200_000);
    const t0 = performance.now();
    expect(linesOf(big, [10]).get(10)).toBe("x");
    expect(performance.now() - t0).toBeLessThan(50);
  });
});

describe("previewOf", () => {
  test("drops indentation and marks the reference", () => {
    const p = previewOf("    foo(bar);", 8, 11);
    expect(p).toEqual({ text: "foo(bar);", from: 4, to: 7 });
    expect(p.text.slice(p.from, p.to)).toBe("bar");
  });
  test("a range over several lines ends with the line; one past the end is clamped", () => {
    const p = previewOf("\tlet x = {", 5, 999);
    expect(p.text.slice(p.from, p.to)).toBe("x = {");
    expect(previewOf("ab", 7, 9)).toEqual({ text: "ab", from: 2, to: 2 });
  });
  test("a long line is cut around the reference, with ellipses", () => {
    const line = "a".repeat(500) + "TARGET" + "b".repeat(500);
    const p = previewOf(line, 500, 506);
    expect(p.text.startsWith("…") && p.text.endsWith("…")).toBe(true);
    expect(p.text.length).toBeLessThanOrEqual(PREVIEW_MAX + 2);
    expect(p.text.slice(p.from, p.to)).toBe("TARGET");
  });
  test("never splits a surrogate pair and drops a carriage return", () => {
    const line = "😀".repeat(300);
    const p = previewOf(line, 300, 302);
    expect(p.text.replace(/…/g, "")).toMatch(/^(?:😀)+$/u);
    expect(previewOf("x\r", 0, 1)).toEqual({ text: "x", from: 0, to: 1 });
  });
  test("parsePreview accepts only consistent previews", () => {
    expect(parsePreview({ text: "abc", from: 1, to: 2 })).toEqual({ text: "abc", from: 1, to: 2 });
    for (const bad of [null, { text: 1, from: 0, to: 0 }, { text: "abc", from: 2, to: 1 }, { text: "abc", from: 0, to: 4 }, { text: "x".repeat(PREVIEW_MAX + 3), from: 0, to: 0 }, { text: "a", from: -1, to: 0 }])
      expect(parsePreview(bad)).toBeNull();
  });
});

describe("grouping", () => {
  const locs = [ref("/p/z.ts", 3), ref("/p/a.ts", 9), ref("/p/cur.ts", 5), ref("/p/a.ts", 2, 7), ref("/p/a.ts", 2, 2), ref("/p/cur.ts", 1)];

  test("the file asked from comes first, then by path, line and column", () => {
    expect(sortRefs(locs, "/p/cur.ts").map((l) => `${l.path}:${l.line}:${l.character}`)).toEqual([
      "/p/cur.ts:1:0", "/p/cur.ts:5:0", "/p/a.ts:2:2", "/p/a.ts:2:7", "/p/a.ts:9:0", "/p/z.ts:3:0",
    ]);
  });

  test("groups by file with previews, and caps the number shown", () => {
    const texts: Record<string, string> = { "/p/a.ts": "l0\nl1\n  call(x, y)\n", "/p/cur.ts": "x\ny\n" };
    const previews = previewsFrom(locs, (p) => texts[p]);
    const { groups, total } = groupRefs(locs, "/p/cur.ts", (l) => previews.get(l) ?? null, 4);
    expect(total).toBe(6);
    expect(groups.map((g) => [g.path, g.items.length])).toEqual([["/p/cur.ts", 2], ["/p/a.ts", 2]]);
    expect(groups[1].items[0].preview).toEqual({ text: "call(x, y)", from: 0, to: 1 });
    expect(groups[1].items[1].preview?.text.slice(groups[1].items[1].preview!.from, groups[1].items[1].preview!.to)).toBe("x");
    // Line 5 of cur.ts isn't there: no preview, but still listed.
    expect(groups[0].items[1].preview).toBeNull();
  });

  test("rows, collapsing and stepping through references", () => {
    const { groups } = groupRefs(locs, "/p/cur.ts", () => null);
    expect(refRows(groups, () => false)).toHaveLength(3 + 6);
    expect(refRows(groups, (p) => p === "/p/a.ts").map((r) => r.kind).join(",")).toBe("file,ref,ref,file,file,ref");
    expect(stepRef(groups, null, 1)).toEqual({ group: 0, item: 0 });
    expect(stepRef(groups, null, -1)).toEqual({ group: 2, item: 0 });
    expect(stepRef(groups, { group: 0, item: 1 }, 1)).toEqual({ group: 1, item: 0 });
    expect(stepRef(groups, { group: 2, item: 0 }, 1)).toEqual({ group: 0, item: 0 });
    expect(stepRef(groups, { group: 0, item: 0 }, -1)).toEqual({ group: 2, item: 0 });
    expect(stepRef([], null, 1)).toBeNull();
  });

  test("ten thousand references group quickly", () => {
    const many: RefLoc[] = [];
    for (let i = 0; i < 10_000; i++) many.push(ref(`/p/f${i % 500}.ts`, i, 4, 8));
    const text = "    abcdefgh\n".repeat(10_000);
    const t0 = performance.now();
    const previews = previewsFrom(many, () => text);
    const { groups } = groupRefs(many, null, (l) => previews.get(l) ?? null);
    expect(performance.now() - t0).toBeLessThan(500);
    expect(groups.reduce((n, g) => n + g.items.length, 0)).toBe(5000);
  });
});
