/**
 * Key bindings use CodeMirror-style strings: "Mod-Shift-l", "Alt-ArrowUp", "F9", "Mod-Backquote".
 * Matching is layout-aware: a binding matches via the produced character (e.key) or the physical
 * key (e.code), so e.g. "Mod-/" works on a German keyboard (Ctrl+Shift+7) and "Mod-Backquote"
 * is the key left of 1 (^ on German layouts).
 *
 * macOS (#329, #334): "Mod" is Command only, "Ctrl" is the Control key. Option types characters
 * there ([ is Option+5 on a German Mac), so Option with a character key is never a shortcut, and
 * `macDefaults` moves such default bindings to Control.
 */

import { IS_MAC } from "./platform";
import { pick, type Locale } from "./i18n/index.svelte";

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "AltGraph", "CapsLock", "OS"]);

function mods(e: KeyboardEvent, withShift = true, mac = IS_MAC) {
  const mod = mac ? e.metaKey : e.ctrlKey || e.metaKey;
  return [mod ? "Mod" : "", mac && e.ctrlKey ? "Ctrl" : "", e.altKey ? "Alt" : "", withShift && e.shiftKey ? "Shift" : ""].filter(Boolean);
}

/** macOS: Option (without Command/Control) on a key that types something, e.g. Option+5 = "[". */
function macTyping(e: KeyboardEvent) {
  return e.altKey && !e.metaKey && !e.ctrlKey && (e.key.length === 1 || e.key === "Dead");
}

function keyName(e: KeyboardEvent): string {
  const k = e.key;
  if (k === "Dead" || k === "Unidentified" || k === "Process") return e.code;
  if (k === " ") return "Space";
  if (k === "-") return "Hyphen"; // "-" is the separator in binding strings
  if (k === "+") return "Plus";
  if (k.length === 1) return k.toLowerCase();
  return k;
}

/**
 * Binding strings this event could satisfy, in two tiers: by the produced character first, then by
 * the physical key. A character match wins, so Ctrl and the "+" key on a German keyboard is zoom
 * (Mod-Plus), not the US key at that position (Mod-BracketRight, #336).
 */
export function candidateTiers(e: KeyboardEvent, mac = IS_MAC): [string[], string[]] {
  if (MODIFIER_KEYS.has(e.key) || (mac && macTyping(e))) return [[], []];
  const chars = new Set<string>();
  const name = keyName(e);
  chars.add([...mods(e, true, mac), name].join("-"));
  // Shifted symbols ("/" = Shift+7 on German keyboards) match bindings written without Shift.
  if (e.shiftKey && e.key.length === 1 && !/[a-z0-9]/i.test(e.key)) chars.add([...mods(e, false, mac), name].join("-"));
  // Physical key (layout independent): Backquote, BracketLeft, Digit1, KeyD …
  const codes = new Set<string>();
  if (e.code) {
    codes.add([...mods(e, true, mac), e.code].join("-"));
    const m = /^(Key|Digit)(.)$/.exec(e.code);
    if (m) codes.add([...mods(e, true, mac), m[2].toLowerCase()].join("-"));
  }
  return [[...chars], [...codes].filter((c) => !chars.has(c))];
}

/** All binding strings this event could satisfy. */
export function candidates(e: KeyboardEvent, mac = IS_MAC): string[] {
  return candidateTiers(e, mac).flat();
}

/** The canonical binding string recorded for an event (used by the shortcut editor). */
export function bindingFromEvent(e: KeyboardEvent, mac = IS_MAC): string | null {
  if (MODIFIER_KEYS.has(e.key) || (mac && macTyping(e))) return null;
  const m = /^(Key|Digit)(.)$/.exec(e.code);
  const name = m ? m[2].toLowerCase() : keyName(e);
  return [...mods(e, true, mac), name].join("-");
}

export function normalize(binding: string, mac = IS_MAC): string {
  const parts = binding.split("-");
  const key = parts.pop()!;
  const has = (m: string) =>
    parts.includes(m) || (m === "Mod" && (parts.includes("Meta") || parts.includes("Cmd") || (!mac && parts.includes("Ctrl"))));
  const ms = ["Mod", ...(mac ? ["Ctrl"] : []), "Alt", "Shift"].filter(has);
  return [...ms, key.length === 1 ? key.toLowerCase() : key].join("-");
}

/** Keys that type a character with Option on macOS. */
const TYPING_KEY = /^(.|Digit\d|Key[A-Z]|Space|Backquote|Bracket(Left|Right)|Backslash|Minus|Equal|Semicolon|Quote|Slash|Comma|Period|Hyphen|Plus)$/;
/** macOS takes these itself: Cmd+Tab/` switch apps/windows, Cmd+Space is Spotlight, Cmd+H hides, Cmd+M minimizes. */
const MAC_TO_CTRL = new Set(["Mod-Backquote", "Mod-Space", "Mod-Tab", "Mod-Shift-Tab"]);
const MAC_SYSTEM = new Set(["Mod-h", "Mod-m"]);

/**
 * Default keys adapted to macOS: Option+character becomes Control+character (Alt-1 → Ctrl-1,
 * Shift-Alt-f → Ctrl-Shift-f), keys macOS keeps for itself move to Control or are dropped.
 */
export function macDefaults(keys: string[], mac = IS_MAC): string[] {
  if (!mac) return keys;
  const out = keys.flatMap((k) => {
    const parts = k.split("-");
    const key = parts[parts.length - 1];
    if (MAC_SYSTEM.has(k)) return [];
    if (MAC_TO_CTRL.has(k)) return [k.replace(/^Mod/, "Ctrl")];
    if (parts.includes("Alt") && !parts.includes("Mod") && !parts.includes("Ctrl") && TYPING_KEY.test(key))
      return [normalize(parts.map((p) => (p === "Alt" ? "Ctrl" : p)).join("-"), true)];
    return [k];
  });
  return [...new Set(out)];
}

const COMMON: Record<string, string> = {
  Shift: "⇧", Alt: "Alt", ArrowUp: "↑", ArrowDown: "↓", ArrowLeft: "←", ArrowRight: "→",
  Backspace: "⌫", Tab: "Tab", Comma: ",", Period: ".", Hyphen: "-", Plus: "+",
};

/** macOS: Mod is the Command key, Ctrl the Control key. */
const MAC: Record<string, string> = { Mod: "⌘", Ctrl: "⌃", Alt: "⌥" };

// Key names per UI language; physical keys are labelled as on that language's usual layout (US / QWERTZ / AZERTY).
const LABELS: Record<Locale, Record<string, string>> = {
  en: {
    ...COMMON, Mod: "Ctrl", Enter: "Enter", Escape: "Esc", Delete: "Del", Space: "Space",
    Home: "Home", End: "End", PageUp: "PgUp", PageDown: "PgDn",
    Backquote: "`", BracketLeft: "[", BracketRight: "]", Backslash: "\\", Minus: "-", Equal: "=",
    Semicolon: ";", Quote: "'", Slash: "/",
  },
  de: {
    ...COMMON, Mod: "Strg", Enter: "Enter", Escape: "Esc", Delete: "Entf", Space: "Leertaste",
    Home: "Pos1", End: "Ende", PageUp: "Bild↑", PageDown: "Bild↓",
    Backquote: "^", BracketLeft: "Ü", BracketRight: "+", Backslash: "#", Minus: "ß", Equal: "´",
    Semicolon: "Ö", Quote: "Ä", Slash: "-",
  },
  fr: {
    ...COMMON, Mod: "Ctrl", Enter: "Entrée", Escape: "Échap", Delete: "Suppr", Space: "Espace",
    Home: "Début", End: "Fin", PageUp: "PgPréc", PageDown: "PgSuiv",
    Backquote: "²", BracketLeft: "^", BracketRight: "$", Backslash: "*", Minus: ")", Equal: "=",
    Semicolon: "M", Quote: "ù", Slash: "!",
  },
};

const PHYSICAL = new Set(["Backquote", "BracketLeft", "BracketRight", "Backslash", "Minus", "Equal", "Semicolon", "Quote", "Slash"]);
/** The keyboard's likely layout, from the system language: the UI language can differ (#334). */
const sysLang = (typeof navigator !== "undefined" ? navigator.language : "").slice(0, 2);
const KEYBOARD: Locale | null = sysLang in LABELS ? (sysLang as Locale) : null;

/** Human readable label in the UI language, e.g. "Ctrl ⇧ L". Physical keys follow the keyboard. */
export function formatKey(binding: string): string {
  return binding
    .split("-")
    .map((p, i, arr) => (p === "" && arr[i + 1] === "" ? "-" : p))
    .filter((p) => p !== "")
    .map((p) => (IS_MAC && MAC[p]) || (KEYBOARD && PHYSICAL.has(p) && LABELS[KEYBOARD][p]) || pick(LABELS)[p] || (p.length === 1 ? p.toUpperCase() : p))
    .join(" ");
}
