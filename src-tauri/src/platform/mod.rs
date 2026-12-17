//! OS integration. Each platform provides the same free functions:
//!
//! - `start_watcher(on_copy)`: calls `on_copy` for every new text copy that
//!   is not marked sensitive and was not made by Tucktray itself
//! - `set_clipboard_text(text)`: puts text on the clipboard (tagged as ours)
//! - `foreground_window()` / `paste_into(window)`: remember which window was
//!   active, then later focus it again and send the paste keystroke
//! - `is_own_window(window)`: whether a window belongs to this process
//! - `protector()`: the OS secret store used to wrap the encryption keys
//!
//! v1 ships the Windows backend only; Linux will add `linux.rs` beside it.

/// One copy event seen on the clipboard.
#[derive(Debug, Clone)]
pub struct Captured {
    pub text: String,
    /// Executable name of the copying app, when it can be determined.
    pub source: Option<String>,
}

/// Opaque handle to a top-level window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowHandle(pub isize);

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
compile_error!("Tucktray v1 supports Windows only; the Linux backend is planned");
