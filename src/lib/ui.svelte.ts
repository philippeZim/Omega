import type { ServerStatus } from "./code/lsp.svelte";
import { t } from "./i18n/index.svelte";
import type { Suggest } from "./code/packages";

export interface ChoiceOption {
  label: string;
  value: string;
  primary?: boolean;
  danger?: boolean;
}

export interface MenuItem {
  label: string;
  action?: () => void;
  danger?: boolean;
  shortcut?: string;
  separator?: boolean;
  disabled?: boolean;
  /** Tooltip, e.g. why the entry is disabled. */
  title?: string;
  /** A read-only status row: the label with a language server dot and an optional message. */
  info?: { status: ServerStatus; message?: string };
}

interface DialogState {
  title: string;
  message?: string;
  options: ChoiceOption[];
  input?: { value: string; placeholder?: string; selectUntil?: number; suggest?: Suggest; multiline?: boolean };
  /** Several labelled one-line fields (see `ui.form`). */
  fields?: FormField[];
  resolve: (v: string | null, input?: string, values?: string[]) => void;
}

export interface FormField {
  label: string;
  value: string;
  placeholder?: string;
}

/** Dialogs waiting for the open one to close. */
const queue: DialogState[] = [];

/**
 * Shows a dialog. If one is already open, the new one waits in a queue and is shown once the open
 * one closes: a background question (e.g. "changed on disk") must not cancel a prompt the user is
 * typing into, and every caller still gets an answer.
 */
function openDialog(d: DialogState) {
  if (ui.dialog) queue.push(d);
  else ui.dialog = d;
}

/** A button on a toast. */
export interface ToastAction {
  label: string;
  run: () => void;
}

export const ui = $state({
  toasts: [] as { id: number; text: string; kind: "info" | "error"; action?: ToastAction }[],
  dialog: null as DialogState | null,
  menu: null as { x: number; y: number; items: MenuItem[] } | null,
  help: false,

  /** `action`: a button on the toast (Undo …); such a toast stays a little longer. */
  toast(text: string, kind: "info" | "error" = "info", action?: ToastAction) {
    const id = Date.now() + Math.random();
    ui.toasts.push({ id, text, kind, ...(action ? { action } : {}) });
    setTimeout(() => {
      ui.toasts = ui.toasts.filter((t) => t.id !== id);
    }, action ? 10_000 : 4000);
  },
  /** Runs a toast's action once and takes the toast away. */
  toastAction(id: number) {
    const toast = ui.toasts.find((t) => t.id === id);
    ui.toasts = ui.toasts.filter((t) => t.id !== id);
    toast?.action?.run();
  },

  choose(title: string, message: string, options: ChoiceOption[]): Promise<string | null> {
    return new Promise((resolve) => {
      openDialog({ title, message, options, resolve: (v) => resolve(v) });
    });
  },

  /** `multiline`: wide dialog with a wrapping field for long values (e.g. shell commands); Enter still confirms. */
  prompt(title: string, value = "", placeholder = "", selectUntil?: number, suggest?: Suggest, multiline = false): Promise<string | null> {
    return new Promise((resolve) => {
      openDialog({
        title,
        options: [
          { label: t("common.cancel"), value: "cancel" },
          { label: t("common.ok"), value: "ok", primary: true },
        ],
        input: { value, placeholder, selectUntil, suggest, multiline },
        resolve: (v, input) => resolve(v === "ok" && input?.trim() ? input.replace(/\s*\n\s*/g, " ").trim() : null),
      });
    });
  },

  /** Labelled fields, e.g. a build and a run command; the trimmed values, or null when cancelled. Empty is allowed. */
  form(title: string, message: string, fields: FormField[]): Promise<string[] | null> {
    return new Promise((resolve) => {
      openDialog({
        title,
        message,
        options: [
          { label: t("common.cancel"), value: "cancel" },
          { label: t("common.ok"), value: "ok", primary: true },
        ],
        fields,
        resolve: (v, _input, values) => resolve(v === "ok" ? fields.map((_, i) => (values?.[i] ?? "").replace(/\s*\n\s*/g, " ").trim()) : null),
      });
    });
  },

  async confirm(title: string, message: string, confirmLabel = t("common.ok"), danger = false) {
    const r = await ui.choose(title, message, [
      { label: t("common.cancel"), value: "cancel" },
      { label: confirmLabel, value: "ok", primary: !danger, danger },
    ]);
    return r === "ok";
  },

  /** Closes the open dialog with the chosen option (null: dismissed) and shows the next queued one. */
  closeDialog(value: string | null, input?: string, values?: string[]) {
    const d = ui.dialog;
    ui.dialog = queue.shift() ?? null;
    d?.resolve(value, input, values);
  },

  openMenu(e: MouseEvent, items: MenuItem[]) {
    e.preventDefault();
    e.stopPropagation();
    ui.menu = { x: e.clientX, y: e.clientY, items };
  },
});
