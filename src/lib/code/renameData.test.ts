// Rename Symbol (#186): reading the server's answers and applying text edits strictly.
import { describe, expect, test } from "vitest";
import { applyEdits, editOffsets, editsByFile, parsePrepare, previewLines, validName, type TextEdit } from "./renameData";

const r = (l1: number, c1: number, l2: number, c2: number) => ({ start: { line: l1, character: c1 }, end: { line: l2, character: c2 } });
const e = (l1: number, c1: number, l2: number, c2: number, newText: string): TextEdit => ({ range: r(l1, c1, l2, c2), newText });
const path = (u: string) => {
  if (!u.startsWith("file://")) throw new Error("not a file");
  return u.slice(7);
};

describe("parsePrepare", () => {
  test("a range, a range with a placeholder, default behaviour, nothing", () => {
    expect(parsePrepare(r(1, 2, 1, 5))).toEqual({ range: r(1, 2, 1, 5) });
    expect(parsePrepare({ range: r(0, 0, 0, 3), placeholder: "foo" })).toEqual({ range: r(0, 0, 0, 3), placeholder: "foo" });
    expect(parsePrepare({ defaultBehavior: true })).toBe("default");
    for (const none of [null, undefined, {}, { range: r(1, 5, 1, 2) }, { range: { start: { line: -1, character: 0 }, end: { line: 0, character: 0 } } }, { defaultBehavior: false }])
      expect(parsePrepare(none)).toBeNull();
  });
  test("validName: something new on one line", () => {
    expect(validName("bar", "foo")).toBe(true);
    for (const bad of ["foo", "", "   ", "a\nb", "a\rb"]) expect(validName(bad, "foo")).toBe(false);
  });
});

describe("editsByFile", () => {
  test("changes and documentChanges, merged by file", () => {
    expect(editsByFile({ changes: { "file:///a.ts": [e(0, 0, 0, 3, "x")], "file:///b.ts": [] } }, path)).toEqual(new Map([["/a.ts", [e(0, 0, 0, 3, "x")]]]));
    const dc = { documentChanges: [{ textDocument: { uri: "file:///a.ts", version: 3 }, edits: [e(0, 0, 0, 1, "x")] }, { textDocument: { uri: "file:///a.ts", version: 3 }, edits: [{ ...e(1, 0, 1, 1, "y"), annotationId: "n" }] }] };
    expect(editsByFile(dc, path)).toEqual(new Map([["/a.ts", [e(0, 0, 0, 1, "x"), e(1, 0, 1, 1, "y")]]]));
    expect(editsByFile({}, path)).toEqual(new Map());
  });
  test("creating, renaming or deleting files is refused, and so is anything malformed or not a file", () => {
    expect(editsByFile({ documentChanges: [{ kind: "rename", oldUri: "file:///a", newUri: "file:///b" }] }, path)).toBe("resource_ops");
    expect(editsByFile({ changes: { "jdt://x": [e(0, 0, 0, 1, "x")] } }, path)).toBe("not_file");
    expect(editsByFile({ changes: { "file:///a": [{ range: r(0, 3, 0, 1), newText: "x" }] } }, path)).toBe("bad_edit");
    expect(editsByFile({ changes: { "file:///a": [{ range: r(0, 0, 0, 1) }] } }, path)).toBe("bad_edit");
    expect(editsByFile({ changes: { "file:///a": "x" } }, path)).toBe("bad_edit");
    expect(editsByFile({ documentChanges: [{ edits: [] }] }, path)).toBe("bad_edit");
    expect(editsByFile({ changes: 5 }, path)).toBe("bad_edit");
    expect(editsByFile(null, path)).toBe("bad_edit");
  });
});

describe("applying edits", () => {
  const text = "let foo = 1;\nfoo += foo;\nlast";
  test("several edits on the original positions, in any order", () => {
    expect(applyEdits(text, [e(1, 7, 1, 10, "bar"), e(0, 4, 0, 7, "bar"), e(1, 0, 1, 3, "bar")])).toBe("let bar = 1;\nbar += bar;\nlast");
  });
  test("inserts at one place keep the server's order; a column past the line end is its end", () => {
    expect(applyEdits("ab", [e(0, 1, 0, 1, "X"), e(0, 1, 0, 1, "Y")])).toBe("aXYb");
    expect(applyEdits("ab\ncd", [e(0, 99, 0, 99, "!")])).toBe("ab!\ncd");
    // The position right after the last line (an edit appending at the end).
    expect(applyEdits("ab\n", [e(1, 0, 1, 0, "c")])).toBe("ab\nc");
    expect(applyEdits("ab", [e(1, 0, 1, 0, "c")])).toBe("abc");
  });
  test("edits past the text or overlapping each other don't fit", () => {
    expect(applyEdits(text, [e(5, 0, 5, 1, "x")])).toBeNull();
    expect(applyEdits(text, [e(3, 1, 3, 1, "x")])).toBeNull();
    expect(applyEdits(text, [e(0, 0, 0, 5, "x"), e(0, 3, 0, 7, "y")])).toBeNull();
    expect(editOffsets(text, [e(0, 0, 0, 3, "a"), e(0, 3, 0, 5, "b")])).toEqual([{ from: 0, to: 3, insert: "a" }, { from: 3, to: 5, insert: "b" }]);
  });
  test("UTF-16 columns, as LSP's default encoding", () => {
    expect(applyEdits("😀foo", [e(0, 2, 0, 5, "bar")])).toBe("😀bar");
  });
  test("a big file with many edits is quick", () => {
    const big = "let foo = foo + 1;\n".repeat(50_000);
    const edits: TextEdit[] = [];
    for (let l = 0; l < 50_000; l++) edits.push(e(l, 4, l, 7, "barbaz"), e(l, 10, l, 13, "barbaz"));
    const t0 = performance.now();
    const out = applyEdits(big, edits)!;
    expect(performance.now() - t0).toBeLessThan(1000);
    expect(out.startsWith("let barbaz = barbaz + 1;\n")).toBe(true);
    expect(out.length).toBe(big.length + 50_000 * 6);
  });
});

describe("previewLines", () => {
  test("each changed line once, before and after", () => {
    const text = "let foo = 1;\n  foo += foo;\nlast";
    expect(previewLines(text, [e(0, 4, 0, 7, "bar"), e(1, 2, 1, 5, "bar"), e(1, 9, 1, 12, "bar")])).toEqual([
      { line: 1, before: "let foo = 1;", after: "let bar = 1;" },
      { line: 2, before: "  foo += foo;", after: "  bar += bar;" },
    ]);
  });
  test("caps the lines and a long line", () => {
    const text = "x\n".repeat(10);
    expect(previewLines(text, Array.from({ length: 10 }, (_, l) => e(l, 0, l, 1, "y")), 3)).toHaveLength(3);
    const long = "a".repeat(1000);
    expect(previewLines(long, [e(0, 0, 0, 1, "b")])[0].after.length).toBeLessThanOrEqual(240);
  });
});
