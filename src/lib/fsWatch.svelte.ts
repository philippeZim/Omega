/** Live explorer: the Rust side watches the open folder and reports which directories changed. */
import { invoke } from "@tauri-apps/api/core";
import { listen } from "./windowEvents";

/**
 * Bumped per batch. `dirs`: directories whose listing changed; `files`: files created, removed,
 * renamed or modified (normalized paths).
 */
export const fsChanges = $state({ seq: 0, dirs: [] as string[], files: [] as string[] });

const fileListeners = new Set<(files: string[], dirs: string[]) => void>();
/** For non-component consumers (e.g. the LaTeX controller). `dirs`: folders whose listing changed. */
export function onFilesChanged(fn: (files: string[], dirs: string[]) => void) {
  fileListeners.add(fn);
  return () => fileListeners.delete(fn);
}

listen<{ dirs: string[]; files: string[] }>("fs-changed", ({ payload }) => {
  fsChanges.dirs = payload.dirs;
  fsChanges.files = payload.files;
  fsChanges.seq++;
  for (const fn of fileListeners) fn(payload.files, payload.dirs);
});

/** Watches the open folder. A folder on an SSH server is watched once its connection is up
 *  (`watch_dir` still records it as the window's project right away). */
export function watchRoot(dir: string | null) {
  invoke("watch_dir", { path: dir }).catch((e) => {
    if (String(e) !== "ssh:disconnected") console.warn("watch_dir:", e);
  });
}
