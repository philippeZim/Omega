/**
 * The warning before a Code Together guest gets a shell: on this computer, or on the SSH server
 * of the shared project, where the shell then runs (#316).
 */
import { t } from "../i18n/index.svelte";
import { runIsRemote, runTarget } from "../platform";

export function shellConfirm(name: string): [string, string] {
  if (runIsRemote()) return [t("remote.shell.confirmTitle", { name, server: runTarget.name }), t("remote.shell.confirmBody", { name, server: runTarget.name })];
  return [t("ai.collab.shell.confirmTitle", { name }), t("ai.collab.shell.confirmBody", { name })];
}

export function shellStartConfirm(): [string, string] {
  if (runIsRemote()) return [t("remote.shell.startTitle", { server: runTarget.name }), t("remote.shell.startBody", { server: runTarget.name })];
  return [t("ai.collab.shell.startTitle"), t("ai.collab.shell.startBody")];
}
