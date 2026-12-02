// SSH remote projects (#312): remote paths, error texts, and connecting only once.
import { beforeEach, expect, test, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...a: unknown[]) => invoke(...a) }));
vi.mock("../windowEvents", () => ({ listen: async () => () => {} }));
vi.mock("../ui.svelte", () => ({ ui: { toast: vi.fn() } }));

const { ssh, isSshPath, sshParts, sshPath, displayPath, connect, ensureConnected, serverPaths } = await import("./ssh.svelte");
const { sshErrorText, fsErrorText } = await import("../fsError");

beforeEach(() => {
  invoke.mockReset();
  ssh.conns = [{ id: "box1", name: "Build Box", host: "build.example" }];
  ssh.state = {};
  ssh.error = {};
});

test("remote paths are recognised and taken apart", () => {
  expect(isSshPath("ssh://box1/home/me")).toBe(true);
  expect(isSshPath("ssh://box1")).toBe(true);
  expect(isSshPath("/home/me")).toBe(false);
  expect(isSshPath("collab:a.txt")).toBe(false);
  expect(isSshPath("ssh://")).toBe(false);
  expect(isSshPath(null)).toBe(false);
  expect(sshParts("ssh://box1/home/me")).toEqual({ id: "box1", path: "/home/me" });
  expect(sshParts("ssh://box1")).toEqual({ id: "box1", path: "/" });
  expect(sshParts("ssh://w/C:/Users/me")).toEqual({ id: "w", path: "C:/Users/me" });
  expect(sshParts("ssh://w/C:")).toEqual({ id: "w", path: "C:/" });
  expect(sshParts("/x")).toBeNull();
  expect(sshPath("box1", "/home/me")).toBe("ssh://box1/home/me");
  expect(sshPath("w", "C:/Users")).toBe("ssh://w/C:/Users");
});

test("remote paths show the connection's name", () => {
  expect(displayPath("ssh://box1/srv/app")).toBe("Build Box: /srv/app");
  expect(displayPath("ssh://gone/srv")).toBe("gone: /srv");
  expect(displayPath("/home/me/p")).toBe("/home/me/p");
});

test("ssh errors become readable, ssh's own messages pass through", () => {
  expect(sshErrorText("ssh:disconnected")).toBe("Not connected to the server");
  expect(sshErrorText("ssh:no_agent:aarch64-pc-windows-msvc")).toContain("aarch64-pc-windows-msvc");
  expect(sshErrorText("ssh:agent_failed:sh: not found")).toContain("sh: not found");
  expect(sshErrorText("ssh: Could not resolve hostname x")).toBe("ssh: Could not resolve hostname x");
  // File commands on a dropped connection say so instead of a raw code.
  expect(fsErrorText("ssh:timeout", "ssh://box1/a.txt")).toBe("The server didn't answer in time");
  expect(fsErrorText("fs:other_device", "/a/b.txt")).toContain("b.txt");
});

test("connecting twice at once starts one connection", async () => {
  let done!: (v: unknown) => void;
  invoke.mockImplementation((cmd: string) => (cmd === "ssh_connect" ? new Promise((r) => (done = r)) : Promise.resolve()));
  const a = connect("box1");
  const b = connect("box1");
  expect(ssh.state.box1).toBe("connecting");
  done({ id: "box1", home: "ssh://box1/home/me", os: "linux" });
  await expect(a).resolves.toEqual({ id: "box1", home: "ssh://box1/home/me", os: "linux" });
  await b;
  expect(invoke.mock.calls.filter((c) => c[0] === "ssh_connect")).toHaveLength(1);
  expect(ssh.state.box1).toBe("connected");
});

test("a failed connect keeps the reason for the UI", async () => {
  invoke.mockRejectedValue("ssh:no_client");
  await expect(connect("box1")).rejects.toBe("No ssh program found. Install OpenSSH and try again.");
  expect(ssh.state.box1).toBe("disconnected");
  expect(ssh.error.box1).toContain("OpenSSH");
  expect(await ensureConnected("ssh://box1/x")).toBe(false);
  // Local paths need no connection.
  expect(await ensureConnected("/home/me")).toBe(true);
});

test("command lines show server paths", () => {
  expect(serverPaths("python3 ssh://box1/srv/app/a.py")).toBe("python3 /srv/app/a.py");
  expect(serverPaths("'ssh://box1/a b/x' ssh://w/C:/x.py")).toBe("'/a b/x' C:/x.py");
  expect(serverPaths("echo hi")).toBe("echo hi");
});
