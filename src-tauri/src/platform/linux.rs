//! Linux backend. The clipboard goes through the Wayland data-control
//! protocol ([`wayland`]); X11 sessions are not supported yet.
//!
//! The history key is protected by the desktop keyring ([`keyring`]), and
//! pasting goes through the RemoteDesktop portal ([`paste`]).

mod cosmic_toplevel;
mod dialogs;
mod keyring;
mod layer_shell;
mod paste;
mod terminal;
mod virtual_keyboard;
mod wayland;

pub use dialogs::{notify_error, show_fatal_error};
pub use wayland::{set_clipboard_text, set_read_private, start_watcher};

use gtk::prelude::WidgetExt;

use super::WindowHandle;
use crate::{crypto::SecretProtector, error::Result};

/// Wayland clients cannot see the pointer outside their windows or position
/// their own windows; the compositor places the popup.
pub fn can_place_windows() -> bool {
    false
}

/// Wayland does not say which app made a copy, so copies can't be excluded
/// by app name.
pub fn knows_copy_source() -> bool {
    false
}

/// True once the compositor has offered the active-window protocol.
pub fn paste_keys_per_app() -> bool {
    wayland::tracks_active_app()
}

pub use terminal::set_user_list as set_terminal_apps;

/// Wayland has no API for an app to grab a key combination (the
/// GlobalShortcuts portal is missing on COSMIC and older desktops), and the
/// X11 shortcut library only sees keys typed into XWayland windows.
pub fn app_shortcuts_work() -> bool {
    false
}

/// WebKitGTK needs nothing extra: Tauri's defaults are kept.
pub fn prepare_webview<'a>(
    builder: tauri::WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle>,
) -> tauri::WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle> {
    builder
}

pub fn init(data_dir: &std::path::Path) {
    paste::set_data_dir(data_dir);
}

/// Wayland does not give clients a handle to the active window, and the
/// compositor refocuses it on its own when the popup hides. The handle is a
/// placeholder meaning "the window that had focus".
///
/// Called as the popup opens, so this is also where the active app (when the
/// compositor reports it) is noted for the paste to pick its keys.
pub fn foreground_window() -> Option<WindowHandle> {
    let app = wayland::active_app();
    log::debug!("active app: {}", app.as_deref().unwrap_or("unknown"));
    paste::set_target_app(app);
    Some(WindowHandle(0))
}

pub fn is_own_window(_window: WindowHandle) -> bool {
    false
}

pub fn paste_into(_target: WindowHandle) -> Result<()> {
    paste::paste()
}

pub fn protector() -> Box<dyn SecretProtector> {
    Box::new(keyring::SecretService::new())
}

/// Makes the popup a layer surface where possible (see `layer_shell.rs`);
/// otherwise it stays a normal window.
pub fn prepare_popup(popup: &tauri::WebviewWindow) {
    if let Ok(window) = popup.gtk_window() {
        layer_shell::make_layer(&window);
    }
}

/// Also makes the size the window's minimum request. A layer surface takes
/// its size from what its content asks for, and a web view asks for nothing:
/// Sway then never shows the popup at all.
pub fn set_popup_size(popup: &tauri::WebviewWindow, size: tauri::LogicalSize<f64>) {
    let _ = popup.set_size(size);
    let window = popup.clone();
    let _ = popup.run_on_main_thread(move || {
        if let Ok(window) = window.gtk_window() {
            window.set_size_request(size.width as i32, size.height as i32);
        }
    });
}

/// For the log, e.g. `Fedora Linux 43, COSMIC, wayland`.
pub fn os_version() -> String {
    let os = std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|release| {
            release.lines().find_map(|l| {
                l.strip_prefix("PRETTY_NAME=")
                    .map(|v| v.trim_matches('"').to_string())
            })
        })
        .unwrap_or_else(|| "Linux".into());
    let var = |name| std::env::var(name).unwrap_or_else(|_| "unknown".into());
    format!(
        "{os}, {}, {}",
        var("XDG_CURRENT_DESKTOP"),
        var("XDG_SESSION_TYPE")
    )
}

/// Shows a folder in the file manager.
pub fn open_folder(dir: &std::path::Path) -> Result<()> {
    let mut child = std::process::Command::new("xdg-open").arg(dir).spawn()?;
    // Reap it, so it doesn't linger as a zombie.
    std::thread::spawn(move || child.wait());
    Ok(())
}
