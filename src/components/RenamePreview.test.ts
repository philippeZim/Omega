// #186: the rename preview lists every file and line, and only Rename applies.
import { afterEach, expect, test, vi } from "vitest";
import { flushSync, mount, unmount } from "svelte";

// The preview only shows a plan; nothing is read or written here.
vi.mock("../lib/editor", () => ({}));
vi.mock("../lib/api", async (orig) => ({ ...(await orig<typeof import("../lib/api")>()), fsApi: {} }));

const { rename, askPreview } = await import("../lib/code/rename.svelte");
const { default: RenamePreview } = await import("./RenamePreview.svelte");

let cmp: ReturnType<typeof mount> | null = null;
afterEach(() => {
  if (cmp) unmount(cmp);
  cmp = null;
  rename.preview?.resolve(false);
});

const plan = {
  oldName: "foo",
  newName: "bar",
  changes: 3,
  files: [
    { path: "/p/a.ts", kind: "open" as const, pre: "foo();\n  foo();\n", post: "bar();\n  bar();\n", edits: [{ range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } }, newText: "bar" }, { range: { start: { line: 1, character: 2 }, end: { line: 1, character: 5 } }, newText: "bar" }] },
    { path: "/p/lib/b.ts", kind: "disk" as const, pre: "x = foo\n", post: "x = bar\n", edits: [{ range: { start: { line: 0, character: 4 }, end: { line: 0, character: 7 } }, newText: "bar" }] },
  ],
};

function show() {
  const choice = askPreview(plan, (p) => p.slice(3));
  cmp = mount(RenamePreview, { target: document.body });
  flushSync();
  return choice;
}
const key = (k: string) => {
  window.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true }));
  flushSync();
};

test("lists files with their changed lines, before and after", () => {
  void show();
  expect(document.querySelector("h2")!.textContent).toContain("foo");
  expect([...document.querySelectorAll(".fname")].map((e) => e.textContent)).toEqual(["a.ts", "b.ts"]);
  expect([...document.querySelectorAll(".kind")].map((e) => e.textContent)).toEqual(["open", "not open"]);
  expect([...document.querySelectorAll(".line.old .txt")].map((e) => e.textContent)).toEqual(["foo();", "  foo();", "x = foo"]);
  expect([...document.querySelectorAll(".line.new .txt")].map((e) => e.textContent)).toEqual(["bar();", "  bar();", "x = bar"]);
});

test("Rename applies, Escape and Cancel don't", async () => {
  let choice = show();
  (document.querySelector("button.primary") as HTMLButtonElement).click();
  expect(await choice).toBe(true);
  flushSync();
  expect(document.querySelector(".sheet")).toBeNull();
  choice = show();
  key("Escape");
  expect(await choice).toBe(false);
  // Enter: on the focused Rename button (where the preview starts) it renames, on Cancel it cancels.
  choice = show();
  await new Promise((r) => setTimeout(r, 0));
  expect(document.activeElement?.classList.contains("primary")).toBe(true);
  document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  expect(await choice).toBe(true);
  choice = show();
  const cancelBtn = document.querySelector<HTMLButtonElement>(".buttons button:not(.primary)")!;
  cancelBtn.focus();
  cancelBtn.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
  expect(await choice).toBe(false);
  choice = show();
  (document.querySelector(".buttons button:not(.primary)") as HTMLButtonElement).click();
  expect(await choice).toBe(false);
  choice = show();
  (document.querySelector(".backdrop") as HTMLElement).click();
  expect(await choice).toBe(false);
});
