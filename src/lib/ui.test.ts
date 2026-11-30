import { describe, expect, it, vi } from "vitest";
import { ui } from "./ui.svelte";

describe("dialog queue", () => {
  it("a question arriving while a prompt is open waits instead of cancelling the prompt", async () => {
    const name = ui.prompt("New File");
    const conflict = ui.choose("a.txt changed on disk", "", [
      { label: "Keep mine", value: "keep" },
      { label: "Reload", value: "reload", primary: true },
    ]);
    expect(ui.dialog?.title).toBe("New File");
    ui.closeDialog("ok", "half-typed-name.txt");
    expect(await name).toBe("half-typed-name.txt");
    expect(ui.dialog?.title).toBe("a.txt changed on disk");
    ui.closeDialog("reload");
    expect(await conflict).toBe("reload");
    expect(ui.dialog).toBeNull();
  });
});

describe("toast with an action (#186)", () => {
  it("the button runs once and takes the toast away; such a toast stays longer", () => {
    vi.useFakeTimers();
    try {
      const run = vi.fn();
      ui.toast("Renamed", "info", { label: "Undo", run });
      const t = ui.toasts.at(-1)!;
      expect(t.action?.label).toBe("Undo");
      vi.advanceTimersByTime(5000);
      expect(ui.toasts).toContain(t);
      ui.toastAction(t.id);
      ui.toastAction(t.id);
      expect(run).toHaveBeenCalledOnce();
      expect(ui.toasts).not.toContain(t);
      ui.toast("plain");
      vi.advanceTimersByTime(4001);
      expect(ui.toasts.some((x) => x.text === "plain")).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });
});
