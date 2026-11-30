// #185: the References view – grouped results, keyboard navigation, and only the visible rows rendered.
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { flushSync, mount, unmount } from "svelte";

vi.mock("../lib/editor", () => ({ focus: vi.fn() }));

const ed = await import("../lib/editor");
const { refs, clearReferences } = await import("../lib/code/references.svelte");
const { groupRefs } = await import("../lib/code/referencesData");
const { default: ReferencesDock } = await import("./ReferencesDock.svelte");

let cmp: ReturnType<typeof mount> | null = null;
let open: ReturnType<typeof vi.fn<(item: unknown, focus: boolean) => Promise<void>>>;

function show(files: number, perFile: number, symbol = "abc") {
  const locs = [];
  for (let f = 0; f < files; f++) for (let l = 0; l < perFile; l++) locs.push({ path: `/p/src/f${f}.ts`, line: l, character: 4, endLine: l, endCharacter: 7 });
  const { groups, total } = groupRefs(locs, null, (l) => ({ text: `let abc${l.line}`, from: 4, to: 7 }));
  open = vi.fn(async (_item: unknown, _focus: boolean) => {});
  refs.results = { symbol, groups, total, hidden: 0, open, label: (p) => p.slice(3) };
  cmp = mount(ReferencesDock, { target: document.body });
  flushSync();
  return document.querySelector<HTMLElement>(".list")!;
}
const press = (el: HTMLElement, key: string) => {
  el.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
  flushSync();
};
const selected = () => document.querySelector(".row.sel");
const rows = () => [...document.querySelectorAll(".row")];

beforeEach(() => {
  clearReferences();
  Object.defineProperty(HTMLElement.prototype, "clientHeight", { configurable: true, get: () => 240 });
});
afterEach(() => {
  if (cmp) unmount(cmp);
  cmp = null;
  document.body.innerHTML = "";
});

test("files with their references and the match marked", () => {
  show(2, 2);
  expect(document.querySelector(".head")!.textContent).toContain("4");
  expect(rows().map((r) => r.classList.contains("file") ? "F" : "R").join("")).toBe("FRRFRR");
  expect(document.querySelector(".fname")!.textContent).toBe("f0.ts");
  expect(document.querySelector(".fpath")!.textContent).toBe("src");
  expect(document.querySelector(".ref .m")!.textContent).toBe("abc");
  expect(document.querySelector(".ref .ln")!.textContent).toBe("1");
});

test("arrow keys move, Enter opens with focus, Space previews, Left/Right fold, Escape goes back", () => {
  const list = show(2, 2);
  expect(selected()!.classList.contains("file")).toBe(true);
  press(list, "ArrowDown");
  expect(list.getAttribute("aria-activedescendant")).toBe("ref-row-1");
  press(list, "Enter");
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "/p/src/f0.ts", line: 0 }), true);
  press(list, "ArrowDown");
  press(list, " ");
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ line: 1 }), false);
  // Left on a reference goes to its file, Left again folds it.
  press(list, "ArrowLeft");
  expect(selected()!.classList.contains("file")).toBe(true);
  press(list, "ArrowLeft");
  expect(rows()).toHaveLength(4);
  press(list, "ArrowRight");
  expect(rows()).toHaveLength(6);
  press(list, "End");
  expect(list.getAttribute("aria-activedescendant")).toBe("ref-row-5");
  press(list, "Home");
  expect(list.getAttribute("aria-activedescendant")).toBe("ref-row-0");
  press(list, "Escape");
  expect(ed.focus).toHaveBeenCalled();
});

test("a click opens without taking the keyboard; a click on a file folds it", () => {
  show(1, 3);
  (rows()[2] as HTMLElement).click();
  flushSync();
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ line: 1 }), false);
  (rows()[0] as HTMLElement).click();
  flushSync();
  expect(rows()).toHaveLength(1);
});

test("thousands of references render only the rows in view", () => {
  const list = show(50, 100);
  expect(refs.results!.groups.reduce((n, g) => n + g.items.length, 0)).toBe(5000);
  expect(rows().length).toBeLessThan(40);
  expect(document.querySelector<HTMLElement>(".pad")!.style.height).toBe(`${(50 + 5000) * 24}px`);
  // Far down the list the rows there are rendered.
  list.scrollTop = 24 * 3000;
  list.dispatchEvent(new Event("scroll"));
  flushSync();
  const tops = rows().map((r) => parseInt((r as HTMLElement).style.top));
  expect(Math.min(...tops)).toBeGreaterThan(24 * 2900);
});

test("while looking up, the view says so", () => {
  refs.loading = { id: 1, symbol: "foo" };
  cmp = mount(ReferencesDock, { target: document.body });
  flushSync();
  expect(document.querySelector(".head")!.textContent).toContain("foo");
  expect(document.querySelector(".list")).toBeNull();
});
