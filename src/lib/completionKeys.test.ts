// Tab accepts a suggestion like in other IDEs, Enter always breaks the line; with no list open,
// Tab moves to the next snippet field or indents.
import { afterEach, expect, test, vi } from "vitest";
import { EditorState } from "@codemirror/state";
import { EditorView, keymap, runScopeHandlers } from "@codemirror/view";
import { defaultKeymap, indentWithTab } from "@codemirror/commands";
import { autocompletion, completionStatus, snippet, startCompletion, type CompletionContext } from "@codemirror/autocomplete";
import { completionKeymap } from "./completionKeys";

let view: EditorView | null = null;
afterEach(() => {
  view?.destroy();
  view = null;
});

const source = (ctx: CompletionContext) => {
  const w = ctx.matchBefore(/\w*/)!;
  return { from: w.from, options: [{ label: "printLine" }, { label: "println" }] };
};

/** An editor set up like a code file: completion keys, a plain `autocompletion()` that would bring Enter, Tab indents. */
function make(doc: string) {
  view = new EditorView({
    parent: document.createElement("div"),
    state: EditorState.create({
      doc,
      selection: { anchor: doc.length },
      extensions: [
        completionKeymap,
        autocompletion({ override: [source], interactionDelay: 0 }),
        keymap.of([...defaultKeymap, indentWithTab]),
      ],
    }),
  });
  return view;
}

const press = (v: EditorView, key: string, shiftKey = false) =>
  runScopeHandlers(v, new KeyboardEvent("keydown", { key, shiftKey }), "editor");

async function openList(v: EditorView) {
  startCompletion(v);
  await vi.waitFor(() => expect(completionStatus(v.state)).toBe("active"));
}

test("Tab accepts the selected suggestion", async () => {
  const v = make("pri");
  await openList(v);
  expect(press(v, "Tab")).toBe(true);
  expect(v.state.doc.toString()).toBe("printLine");
  expect(completionStatus(v.state)).toBe(null);
});

test("Enter breaks the line even with the list open", async () => {
  const v = make("pri");
  await openList(v);
  press(v, "Enter");
  expect(v.state.doc.toString()).toBe("pri\n");
});

test("Tab without a list indents, Shift-Tab dedents", () => {
  const v = make("x");
  expect(press(v, "Tab")).toBe(true);
  expect(v.state.doc.toString()).toMatch(/^\s+x$/);
  press(v, "Tab", true);
  expect(v.state.doc.toString()).toBe("x");
});

test("in a snippet, an open list takes Tab first, then Tab moves to the next field", async () => {
  const v = make("");
  snippet("f(${1:a}, ${2:b})")(v, { label: "f" }, 0, 0);
  expect(v.state.sliceDoc(v.state.selection.main.from, v.state.selection.main.to)).toBe("a");
  // Replace the first field with a word and complete it.
  v.dispatch(v.state.replaceSelection("pri"));
  await openList(v);
  press(v, "Tab");
  expect(v.state.doc.toString()).toBe("f(printLine, b)");
  press(v, "Tab");
  expect(v.state.sliceDoc(v.state.selection.main.from, v.state.selection.main.to)).toBe("b");
});
