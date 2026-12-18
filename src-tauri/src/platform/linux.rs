//! Linux backend. The clipboard goes through the Wayland data-control
//! protocol ([`wayland`]); X11 sessions are not supported yet.
//!
//! The history key is protected by the desktop keyring ([`keyring`]), and
//! pasting goes through the RemoteDesktop portal ([`paste`]).

mod dialogs;
mod keyring;
mod paste;
mod wayland;

pub use dialogs::{notify_error, show_fatal_error};
pub use wayland::{set_clipboard_text, set_read_private, start_watcher};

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

/// Wayland has no API for an app to grab a key combination (the
/// GlobalShortcuts portal is missing on COSMIC and older desktops), and the
/// X11 shortcut library only sees keys typed into XWayland windows.
pub fn app_shortcuts_work() -> bool {
    false
}

pub fn init(data_dir: &std::path::Path) {
    paste::set_data_dir(data_dir);
}

/// Wayland does not tell clients which window is active, and the compositor
/// refocuses it on its own when the popup hides. The handle is a placeholder
/// meaning "the window that had focus".
pub fn foreground_window() -> Option<WindowHandle> {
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
