/** Shared event bus for JSON-RPC child processes/connections (LSP + DAP) managed by proc.rs. */
import { listen } from "./windowEvents";

type Fn<T> = (v: T) => void;
const messages = new Map<string, Fn<any>>();
const exits = new Map<string, Fn<void>>();
const stderrs = new Map<string, Fn<string>>();
/** Rewrites a message's text before it's parsed (a server on SSH speaks of its own paths, #315). */
const inbound = new Map<string, (text: string) => string>();

listen<{ id: string; msg: string }>("proc-msg", (e) => {
  const h = messages.get(e.payload.id);
  if (!h) return;
  try {
    const map = inbound.get(e.payload.id);
    h(JSON.parse(map ? map(e.payload.msg) : e.payload.msg));
  } catch (err) {
    console.error("rpc parse", err);
  }
});
listen<string>("proc-exit", (e) => exits.get(e.payload)?.());
listen<{ id: string; msg: string }>("proc-stderr", (e) => stderrs.get(e.payload.id)?.(e.payload.msg));

export function onRpc(id: string, h: { message?: Fn<any>; exit?: Fn<void>; stderr?: Fn<string>; inbound?: (text: string) => string }) {
  if (h.inbound) inbound.set(id, h.inbound);
  if (h.message) messages.set(id, h.message);
  if (h.exit) exits.set(id, h.exit);
  if (h.stderr) stderrs.set(id, h.stderr);
  return () => {
    messages.delete(id);
    inbound.delete(id);
    exits.delete(id);
    stderrs.delete(id);
  };
}
