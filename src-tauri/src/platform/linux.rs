//! Linux backend. The clipboard goes through the Wayland data-control
//! protocol ([`wayland`]); X11 sessions are not supported yet.
//!
//! Still to come: the keyring-backed key protector and pasting into the
//! previous window. Until then `protector()` refuses (so no key is ever
//! written unprotected) and selecting an item only copies it.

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
    Box::new(NoKeyring)
}

/// Placeholder until the Secret Service protector lands: refuses rather than
/// writing the history key to disk unprotected.
struct NoKeyring;

impl SecretProtector for NoKeyring {
    fn protect(&self, _plain: &[u8]) -> Result<Vec<u8>> {
        Err(Self::error())
    }
    fn unprotect(&self, _sealed: &[u8]) -> Result<Vec<u8>> {
        Err(Self::error())
    }
}

impl NoKeyring {
    fn error() -> Error {
        Error::Crypto(
            "protecting the history key with the Linux keyring is not implemented yet".into(),
        )
    }
}
