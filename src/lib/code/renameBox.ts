/**
 * Rename Symbol (#186): the inline box at the symbol. Enter renames, Shift+Enter shows the preview
 * first, Escape (or leaving the box, or an edit of the text) cancels.
 */
import { StateEffect, StateField, type Extension } from "@codemirror/state";
import { Decoration, EditorView, showTooltip, type DecorationSet } from "@codemirror/view";

export interface RenameBox {
  from: number;
  to: number;
  value: string;
  /** Called once with the new name; `preview`: Shift+Enter. */
  submit: (name: string, preview: boolean) => void;
  /** Label of the box (screen readers) and the hint under the field. */
  label: string;
  hint: string;
}

const setBox = StateEffect.define<RenameBox | null>();

const mark = Decoration.mark({ class: "cm-renaming" });

const field = StateField.define<RenameBox | null>({
  create: () => null,
  update(box, tr) {
    for (const e of tr.effects) if (e.is(setBox)) return e.value;
    // Any edit of the text: the positions the server gave no longer hold.
    return box && tr.docChanged ? null : box;
  },
  provide: (f) => [
    showTooltip.from(f, (box) => (box ? { pos: box.from, above: false, strictSide: false, arrow: false, create: (view) => createBox(view, box) } : null)),
    EditorView.decorations.from(f, (box): DecorationSet => (box && box.to > box.from ? Decoration.set([mark.range(box.from, box.to)]) : Decoration.none)),
  ],
});

function createBox(view: EditorView, box: RenameBox) {
  const dom = document.createElement("div");
  dom.className = "cm-rename-box";
  const input = document.createElement("input");
  input.className = "cm-rename-input";
  input.value = box.value;
  input.spellcheck = false;
  input.setAttribute("aria-label", box.label);
  input.size = Math.max(12, Math.min(48, box.value.length + 4));
  const hint = document.createElement("div");
  hint.className = "cm-rename-hint";
  hint.textContent = box.hint;
  dom.append(input, hint);
  let done = false;
  const close = (refocus: boolean) => {
    if (done) return;
    done = true;
    if (view.state.field(field, false) === box) view.dispatch({ effects: setBox.of(null) });
    if (refocus) view.focus();
  };
  input.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      e.stopPropagation();
      const name = input.value;
      close(true);
      box.submit(name, e.shiftKey);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close(true);
    }
  });
  // Clicking elsewhere cancels; the editor keeps what the user clicked into.
  input.addEventListener("blur", () => setTimeout(() => close(false), 0));
  return {
    dom,
    mount() {
      input.focus();
      input.select();
    },
  };
}

export const renameBox: Extension = [
  field,
  EditorView.baseTheme({
    ".cm-tooltip.cm-tooltip:has(.cm-rename-box)": { border: "none", background: "transparent" },
    // Opaque (like the floating docks, #57): code under the box must not show through.
    ".cm-rename-box": { padding: "4px", borderRadius: "10px", background: "linear-gradient(var(--glass-strong, #222), var(--glass-strong, #222)), var(--bg, #111)", boxShadow: "0 8px 24px rgba(0,0,0,0.45)" },
    ".cm-rename-input": {
      font: "inherit",
      fontFamily: "var(--mono)",
      fontSize: "13px",
      padding: "3px 8px",
      borderRadius: "6px",
      border: "1px solid rgba(var(--fg-rgb, 255,255,255), 0.25)",
      background: "var(--bg, #111)",
      color: "var(--label, #eee)",
      outline: "none",
    },
    ".cm-rename-hint": { padding: "3px 4px 0", fontSize: "11px", color: "var(--label-3, #999)", fontFamily: "var(--font)" },
    ".cm-renaming": { outline: "1px solid rgba(216, 194, 122, 0.6)", borderRadius: "2px" },
  }),
];

/** Opens the rename box; another one open in this editor is replaced. */
export function openRenameBox(view: EditorView, box: RenameBox) {
  view.dispatch({ effects: setBox.of(box) });
}

export const renameBoxOpen = (view: EditorView) => view.state.field(field, false) ?? null;
