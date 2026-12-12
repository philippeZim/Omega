//! macOS menu bar: Tauri's default menu plus "Settings…" (⌘,) in the app menu, where Mac users look
//! for it (#330). The click is sent to the focused window, which opens its settings.
use tauri::menu::{Menu, MenuItem, MenuItemKind, PredefinedMenuItem};
use tauri::{App, Emitter, Manager};

pub fn install(app: &App) -> tauri::Result<()> {
    let menu = Menu::default(app.handle())?;
    if let Some(MenuItemKind::Submenu(app_menu)) = menu.items()?.into_iter().next() {
        // After "About Omega".
        app_menu.insert(&PredefinedMenuItem::separator(app)?, 1)?;
        app_menu.insert(&MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?, 2)?;
    }
    app.set_menu(menu)?;
    app.on_menu_event(|app, event| {
        if event.id() != "settings" {
            return;
        }
        let focused = app.webview_windows().into_values().find(|w| w.is_focused().unwrap_or(false));
        if let Some(w) = focused {
            let _ = app.emit_to(w.label(), "open-settings", ());
        }
    });
    Ok(())
}
