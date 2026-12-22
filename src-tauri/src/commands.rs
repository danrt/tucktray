//! Commands invoked by the web UI.

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_global_shortcut::GlobalShortcutExt;

use crate::{
    AppState, EV_HISTORY_CHANGED, POPUP, apply_autostart, apply_popup_size, apply_shortcut,
    error::{Error, Result},
    history::ItemView,
    logging, now_ms, open_settings_window, platform,
    settings::{CaptureFilter, Settings},
    wake_private_expiry,
};

/// The popup never needs more rows than this; pinned rows are always included.
const LIST_LIMIT: usize = 300;

fn changed(app: &AppHandle) {
    let _ = app.emit(EV_HISTORY_CHANGED, ());
}

#[tauri::command]
pub fn list_items(state: State<AppState>, query: String) -> Vec<ItemView> {
    state.history.lock().unwrap().search(&query, LIST_LIMIT)
}

#[tauri::command]
pub fn item_text(state: State<AppState>, id: i64) -> Result<String> {
    Ok(state.history.lock().unwrap().get(id)?.text.clone())
}

/// Makes an item the current clipboard content and, when `paste` is set and
/// enabled in settings, closes the popup and pastes into the previous window.
/// Returns whether it pastes. When it doesn't, the popup stays open so the UI
/// can confirm the copy, then closes itself.
#[tauri::command]
pub fn activate_item(app: AppHandle, state: State<AppState>, id: i64, paste: bool) -> Result<bool> {
    let text = state.history.lock().unwrap().get(id)?.text.clone();
    platform::set_clipboard_text(&text)?;
    state.history.lock().unwrap().use_item(id, now_ms())?;

    let target = state.prev_window.lock().unwrap().take();
    let paste = paste && state.settings.lock().unwrap().paste_on_select;
    let target = target.filter(|_| paste);
    if target.is_some()
        && let Some(w) = app.get_webview_window(POPUP)
    {
        let _ = w.hide();
    }
    changed(&app);
    let pastes = target.is_some();
    log::debug!("item {id} copied{}", if pastes { ", pasting" } else { "" });
    if let Some(target) = target {
        std::thread::spawn(move || {
            let started = std::time::Instant::now();
            match platform::paste_into(target) {
                Ok(()) => log::debug!("pasted in {} ms", started.elapsed().as_millis()),
                Err(e) => {
                    log::warn!("paste failed: {e}");
                    platform::notify_error("Tucktray could not paste", &paste_failure(&e));
                }
            }
        });
    }
    Ok(pastes)
}

/// The message shown when a paste fails: the reason, and that the text is
/// still on the clipboard to paste by hand.
fn paste_failure(e: &Error) -> String {
    let reason = match e {
        Error::Clipboard(m) => m.clone(),
        other => other.to_string(),
    };
    let mut chars = reason.chars();
    let reason = chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default();
    format!("{reason}. The text is on the clipboard: paste it with Ctrl+V.")
}

#[tauri::command]
pub fn set_pinned(app: AppHandle, state: State<AppState>, id: i64, pinned: bool) -> Result<()> {
    state.history.lock().unwrap().set_pinned(id, pinned)?;
    // An unpinned private item starts counting down.
    wake_private_expiry(&app);
    changed(&app);
    Ok(())
}

#[tauri::command]
pub fn delete_item(app: AppHandle, state: State<AppState>, id: i64) -> Result<()> {
    state.history.lock().unwrap().delete(id)?;
    changed(&app);
    Ok(())
}

#[tauri::command]
pub fn update_item(app: AppHandle, state: State<AppState>, id: i64, text: String) -> Result<()> {
    state.history.lock().unwrap().update_text(id, &text)?;
    changed(&app);
    Ok(())
}

#[tauri::command]
pub fn clear_history(app: AppHandle, state: State<AppState>, keep_pinned: bool) -> Result<()> {
    state.history.lock().unwrap().clear(keep_pinned)?;
    changed(&app);
    Ok(())
}

#[tauri::command]
pub fn get_settings(state: State<AppState>) -> Settings {
    state.settings.lock().unwrap().clone()
}

/// Validates and applies new settings; returns them as stored.
#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<AppState>,
    settings: Settings,
) -> Result<Settings> {
    let new = settings.validated()?;
    let old = state.settings.lock().unwrap().clone();

    if platform::app_shortcuts_work() {
        let registered = app.global_shortcut().is_registered(new.shortcut.as_str());
        if new.shortcut != old.shortcut || !registered {
            apply_shortcut(&app, &new.shortcut, Some(&old.shortcut))?;
        }
    }
    if new.start_at_login != old.start_at_login {
        apply_autostart(&app, new.start_at_login)?;
    }
    let filter = CaptureFilter::new(&new)?;
    new.save(&state.settings_path)?;
    *state.filter.lock().unwrap() = filter;
    platform::set_read_private(new.record_private);
    platform::set_terminal_apps(&new.terminal_apps);
    log::info!("saved {}", new.summary(false));
    *state.settings.lock().unwrap() = new.clone();
    if new.show_preview != old.show_preview {
        apply_popup_size(&app, new.show_preview);
    }

    state
        .history
        .lock()
        .unwrap()
        .enforce_retention(new.max_items, new.max_age_days, now_ms())?;
    wake_private_expiry(&app);
    changed(&app);
    Ok(new)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    paused: bool,
    count: usize,
    shortcut: String,
    paste_on_select: bool,
    show_preview: bool,
    /// False where apps cannot register a shortcut; the user then binds
    /// `toggle_command` in the desktop's keyboard settings.
    app_shortcuts: bool,
    toggle_command: String,
    /// False where the compositor places windows: the popup-position
    /// setting has no effect there.
    can_place_windows: bool,
    /// False where the app behind a copy is unknown: ignoring apps by name
    /// has no effect there.
    knows_copy_source: bool,
    /// True where terminals get Ctrl+Shift+V because the target app is
    /// known; the terminal-apps setting only matters then.
    paste_keys_per_app: bool,
    /// `windows` or `linux`, for wording that depends on the OS.
    platform: &'static str,
    /// True while the first session runs: Settings then greets the user.
    first_run: bool,
    /// Debug lines are being logged (until Tucktray restarts).
    detailed_logging: bool,
    /// Minutes an unpinned private item is kept after its last use; 0 keeps
    /// it like any other item.
    private_keep_minutes: u32,
}

#[tauri::command]
pub fn get_status(state: State<AppState>) -> Status {
    let s = state.settings.lock().unwrap();
    Status {
        paused: state.paused.load(std::sync::atomic::Ordering::Relaxed),
        count: state.history.lock().unwrap().len(),
        shortcut: s.shortcut.clone(),
        paste_on_select: s.paste_on_select,
        show_preview: s.show_preview,
        app_shortcuts: platform::app_shortcuts_work(),
        toggle_command: crate::toggle_command(),
        can_place_windows: platform::can_place_windows(),
        knows_copy_source: platform::knows_copy_source(),
        paste_keys_per_app: platform::paste_keys_per_app(),
        platform: std::env::consts::OS,
        first_run: state.first_run,
        detailed_logging: logging::detailed(),
        private_keep_minutes: s.private_keep_minutes,
    }
}

/// Puts text on the clipboard without recording it (e.g. the toggle command).
#[tauri::command]
pub fn copy_text(text: String) -> Result<()> {
    platform::set_clipboard_text(&text)
}

/// Shows or hides the full-text pane (the popup's toggle), and remembers it.
#[tauri::command]
pub fn set_show_preview(app: AppHandle, state: State<AppState>, show: bool) -> Result<()> {
    let mut settings = state.settings.lock().unwrap();
    if settings.show_preview != show {
        let mut next = settings.clone();
        next.show_preview = show;
        next.save(&state.settings_path)?;
        *settings = next;
    }
    drop(settings);
    apply_popup_size(&app, show);
    Ok(())
}

#[tauri::command]
pub fn set_paused(app: AppHandle, paused: bool) {
    crate::set_paused(&app, paused);
}

#[tauri::command]
pub fn hide_popup(app: AppHandle) {
    if let Some(w) = app.get_webview_window(POPUP) {
        let _ = w.hide();
    }
}

/// Must stay `async`: building a window inside a synchronous command
/// deadlocks the main thread on Windows (see wry#583).
#[tauri::command]
pub async fn open_settings(app: AppHandle) {
    if let Some(w) = app.get_webview_window(POPUP) {
        let _ = w.hide();
    }
    open_settings_window(&app);
}

#[tauri::command]
pub fn update_status(app: AppHandle) -> crate::updates::UpdateInfo {
    crate::updates::info(&app)
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Result<crate::updates::UpdateInfo> {
    crate::updates::check(&app).await
}

/// Starts the installer of the waiting update; Tucktray then closes.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<()> {
    crate::updates::install(&app).await
}

/// Logs debug lines too, until Tucktray restarts.
#[tauri::command]
pub fn set_detailed_logging(on: bool) {
    logging::set_detailed(on);
}

/// Opens the folder with the log files in the file manager.
#[tauri::command]
pub fn open_log_folder() -> Result<()> {
    let dir = logging::dir()
        .ok_or_else(|| Error::Invalid("Tucktray could not create its log file".into()))?;
    platform::open_folder(dir)
}
