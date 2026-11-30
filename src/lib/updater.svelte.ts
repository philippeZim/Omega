/**
 * In-app updates via tauri-plugin-updater. The release workflow publishes signed update bundles plus
 * `latest.json` to GitHub Releases; on startup (release builds only) we ask once whether a newer
 * version exists and offer to install it. "Check for Updates" in the palette runs the same check
 * manually and also reports "up to date".
 */
import { check, type Update } from "@tauri-apps/plugin-updater";
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { t } from "./i18n/index.svelte";
import { ui } from "./ui.svelte";
import { flushAutosave, unsavedTabs } from "./state.svelte";

export type UpdateStage = "" | "download" | "install" | "restart";

/** `stage`, `done`/`total` (bytes) and `target` drive the progress card in ToolProgress.svelte (#310). */
export const updater = $state({ busy: false, version: "", stage: "" as UpdateStage, done: 0, total: 0, target: "" });

/** Set right before the relaunch, so the new version can confirm the update once it is up. */
const UPDATED_KEY = "update.installed";
/** How long "Restarting …" stays on screen before the window goes away. */
const RESTART_DELAY = 1200;

getVersion()
  .then((v) => {
    updater.version = v;
    let installed: string | null = null;
    try {
      installed = localStorage.getItem(UPDATED_KEY);
      localStorage.removeItem(UPDATED_KEY);
    } catch {}
    if (installed && installed === v) ui.toast(t("app.update.installed", { version: v }));
  })
  .catch(() => {});

export async function checkForUpdates(manual = false) {
  if (updater.busy) return;
  updater.busy = true;
  let update: Update | null = null;
  try {
    update = await check();
  } catch (e) {
    if (manual) ui.toast(t("app.update.failed", { error: String(e) }), "error");
    updater.busy = false;
    return;
  }
  if (!update) {
    if (manual) ui.toast(t("app.update.upToDate", { version: updater.version }));
    updater.busy = false;
    return;
  }
  const notes = update.body?.trim();
  const choice = await ui.choose(
    t("app.update.available", { version: update.version }),
    (notes ? notes + "\n\n" : "") + t("app.update.message", { current: update.currentVersion }),
    [
      { label: t("app.update.later"), value: "later" },
      { label: t("app.update.install"), value: "install", primary: true },
    ],
  );
  if (choice !== "install") {
    updater.busy = false;
    return;
  }
  await flushAutosave();
  // Relaunching drops unsaved tabs (new files, files deleted on disk) in every window: ask like on quit (#32).
  const lost = await invoke<number>("windows_unsaved").catch(() => unsavedTabs().length);
  if (lost && !(await ui.confirm(t("app.quitUnsavedTitle", { n: lost }), t("app.quitUnsavedMessage"), t("app.quitAnyway"), true))) {
    updater.busy = false;
    return;
  }
  updater.target = update.version;
  updater.done = updater.total = 0;
  updater.stage = "download";
  try {
    await update.downloadAndInstall((ev) => {
      if (ev.event === "Started") updater.total = ev.data.contentLength ?? 0;
      else if (ev.event === "Progress") updater.done += ev.data.chunkLength;
      else if (ev.event === "Finished") updater.stage = "install";
    });
    updater.stage = "restart";
    try {
      localStorage.setItem(UPDATED_KEY, update.version);
    } catch {}
    await new Promise((r) => setTimeout(r, RESTART_DELAY));
    await invoke("window_relaunch");
  } catch (e) {
    ui.toast(t("app.update.failed", { error: String(e) }), "error");
  } finally {
    updater.busy = false;
    updater.stage = "";
  }
}

// Release builds look for an update shortly after startup; dev builds never do.
if (import.meta.env.PROD) setTimeout(() => checkForUpdates(false), 4000);
