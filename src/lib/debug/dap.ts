/** Debug Adapter Protocol session over a proc.rs connection (stdio or TCP). */
import { invoke } from "@tauri-apps/api/core";
import { onRpc } from "../rpc";
import { t } from "../i18n/index.svelte";
import { serverPaths, sshParts } from "../remote/ssh.svelte";

/** Keys of DAP fields that hold a path of the adapter's machine (Source.path, runInTerminal's cwd). */
const PATH_KEYS = new Set(["path", "cwd"]);

/** An adapter's absolute path (POSIX or Windows) as a remote path of connection `conn`. */
export function fromServer(conn: string, p: string): string {
  if (/^[A-Za-z]:[\\/]/.test(p)) return `ssh://${conn}/${p.replace(/\\/g, "/")}`;
  return p.startsWith("/") ? `ssh://${conn}${p}` : p;
}

/** Turns the adapter's paths in a message into remote paths, in place. */
export function mapIncoming(conn: string, v: Json): Json {
  if (Array.isArray(v)) v.forEach((x, i) => (v[i] = mapIncoming(conn, x)));
  else if (v && typeof v === "object") for (const k of Object.keys(v)) v[k] = PATH_KEYS.has(k) && typeof v[k] === "string" ? fromServer(conn, v[k]) : mapIncoming(conn, v[k]);
  return v;
}

type Json = any;

export class DapSession {
  readonly id: string;
  private seq = 1;
  private pending = new Map<number, { resolve: (v: Json) => void; reject: (e: Error) => void; command: string }>();
  capabilities: Json = {};
  alive = true;
  /** Set when this session was created by a `startDebugging` request of another session. */
  parent: DapSession | null = null;
  /** The SSH connection when the adapter runs on a server: paths are translated both ways (#315). */
  conn: string | null = null;
  private off: () => void;

  constructor(
    readonly label: string,
    private handlers: {
      event: (s: DapSession, ev: Json) => void;
      reverse: (s: DapSession, req: Json) => Promise<Json>;
      exit: (s: DapSession) => void;
      stderr?: (s: DapSession, line: string) => void;
    },
  ) {
    this.id = `dap-${Math.random().toString(36).slice(2, 9)}`;
    this.off = onRpc(this.id, {
      message: (m) => this.handle(this.conn ? mapIncoming(this.conn, m) : m),
      exit: () => {
        this.alive = false;
        for (const p of this.pending.values()) p.reject(new Error(t("code.dap.exited")));
        this.pending.clear();
        this.off();
        this.handlers.exit(this);
      },
      stderr: (l) => this.handlers.stderr?.(this, l),
    });
  }

  spawnStdio(cmd: string, args: string[], cwd: string | null, env?: Record<string, string>) {
    this.conn = sshParts(cwd)?.id ?? null;
    return invoke("proc_spawn", { id: this.id, cmd, args, cwd, env: env ?? null });
  }

  connect(port: number) {
    return invoke("proc_connect", { id: this.id, port });
  }

  private send(msg: Json) {
    const text = JSON.stringify(msg);
    return invoke("proc_send", { id: this.id, msg: this.conn ? serverPaths(text) : text });
  }

  request<T = Json>(command: string, args?: Json, timeoutMs = 30000): Promise<T> {
    const seq = this.seq++;
    return new Promise<T>((resolve, reject) => {
      if (!this.alive) return reject(new Error(t("code.dap.sessionEnded")));
      this.pending.set(seq, { resolve, reject, command });
      this.send({ seq, type: "request", command, arguments: args }).catch((e) => {
        this.pending.delete(seq);
        reject(e);
      });
      if (timeoutMs > 0)
        setTimeout(() => {
          if (this.pending.delete(seq)) reject(Object.assign(new Error(t("code.dap.noResponse", { command })), { timeout: true }));
        }, timeoutMs);
    });
  }

  private async handle(msg: Json) {
    if (msg.type === "response") {
      const p = this.pending.get(msg.request_seq);
      if (!p) return;
      this.pending.delete(msg.request_seq);
      if (msg.success) p.resolve(msg.body ?? {});
      else p.reject(new Error(msg.body?.error?.format ?? msg.message ?? t("code.dap.requestFailed", { command: p.command })));
    } else if (msg.type === "event") {
      this.handlers.event(this, msg);
    } else if (msg.type === "request") {
      let body: Json = {};
      let success = true;
      let message: string | undefined;
      try {
        body = await this.handlers.reverse(this, msg);
      } catch (e) {
        success = false;
        message = String(e);
      }
      // The adapter may be gone by now: then nobody is waiting for this answer.
      this.send({ seq: this.seq++, type: "response", request_seq: msg.seq, command: msg.command, success, message, body }).catch(() => {});
    }
  }

  kill() {
    this.alive = false;
    invoke("proc_kill", { id: this.id });
  }
}
