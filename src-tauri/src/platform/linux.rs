//! Linux backend. The clipboard goes through the Wayland data-control
//! protocol ([`wayland`]); X11 sessions are not supported yet.
//!
//! The history key is protected by the desktop keyring ([`keyring`]).
//! Still to come: pasting into the previous window; until then selecting an
//! item only copies it.

mod keyring;
mod wayland;

pub use wayland::{set_clipboard_text, set_read_private, start_watcher};

use super::WindowHandle;
use crate::{
    crypto::SecretProtector,
    error::{Error, Result},
};

/// Wayland does not tell clients which window is active.
pub fn foreground_window() -> Option<WindowHandle> {
    None
}

pub fn is_own_window(_window: WindowHandle) -> bool {
    false
}

pub fn paste_into(_target: WindowHandle) -> Result<()> {
    Err(Error::Clipboard(
        "pasting is not supported on Linux yet; the item was copied".into(),
    ))
}

pub fn protector() -> Box<dyn SecretProtector> {
    Box::new(keyring::SecretService::new())
}
