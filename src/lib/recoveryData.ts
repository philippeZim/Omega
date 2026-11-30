// What a crash recovery entry holds (#170). No app imports, so it stays testable on its own.
import type { Eol } from "./eol";
import type { Mode } from "./modes";

/** Largest text kept (the backend checks the entry too). Bigger tabs aren't recoverable. */
export const RECOVERY_LIMIT = 16 << 20;

export interface RecoveryEntry {
  v: 1;
  id: string;
  path: string | null;
  name: string;
  text: string;
  eol?: Eol;
  mode?: Mode;
}

/** Tabs whose unsaved content is worth keeping: text the user can edit and Omega itself would write. */
export const keepsRecovery = (t: { dirty: boolean; path: string | null; viewOf?: string; headOf?: string }) =>
  t.dirty && !t.viewOf && !t.headOf && !(t.path ?? "").startsWith("collab:");

const EOLS: unknown[] = ["\n", "\r\n", "\uFEFF\n", "\uFEFF\r\n"] satisfies Eol[];

export function parseEntry(text: string): RecoveryEntry | null {
  try {
    const v = JSON.parse(text);
    if (!v || v.v !== 1 || typeof v.id !== "string" || typeof v.text !== "string" || typeof v.name !== "string") return null;
    if (v.path !== null && typeof v.path !== "string") return null;
    const eol = EOLS.includes(v.eol) ? (v.eol as Eol) : undefined;
    return { v: 1, id: v.id, path: v.path, name: v.name, text: v.text, ...(eol ? { eol } : {}), ...(typeof v.mode === "string" ? { mode: v.mode as Mode } : {}) };
  } catch {
    return null;
  }
}
