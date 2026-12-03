/**
 * Keys of the completion list: Tab accepts the selected suggestion, like in other IDEs; Enter always
 * breaks the line. With no list open, Tab falls through to the next snippet field, then to indenting.
 */
import { Prec } from "@codemirror/state";
import { keymap } from "@codemirror/view";
import {
  acceptCompletion, autocompletion, closeCompletion, moveCompletionSelection, startCompletion,
} from "@codemirror/autocomplete";

/** CodeMirror's completion keymap with Tab instead of Enter as the accept key. */
export const completionKeys = [
  { key: "Ctrl-Space", run: startCompletion },
  { mac: "Alt-`", run: startCompletion },
  { mac: "Alt-i", run: startCompletion },
  { key: "Escape", run: closeCompletion },
  { key: "ArrowDown", run: moveCompletionSelection(true) },
  { key: "ArrowUp", run: moveCompletionSelection(false) },
  { key: "PageDown", run: moveCompletionSelection(true, "page") },
  { key: "PageUp", run: moveCompletionSelection(false, "page") },
  { key: "Tab", run: acceptCompletion },
];

/**
 * For every mode with suggestions. `defaultKeymap: false` is combined with AND across all
 * `autocompletion()` configs, so this one turns CodeMirror's Enter-accepting keymap off everywhere.
 * Highest precedence, and registered before the snippet keymap CodeMirror appends on the first
 * snippet: an open list takes Tab before the snippet's next field does.
 */
export const completionKeymap = [autocompletion({ defaultKeymap: false }), Prec.highest(keymap.of(completionKeys))];
