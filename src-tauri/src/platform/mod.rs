//! OS integration. Each platform provides the same free functions:
//!
//! - `start_watcher(on_copy)`: calls `on_copy` for every new text copy not
//!   made by Tucktray itself, saying whether the copying app marked it private
//! - `set_read_private(on)`: whether copies marked private are read at all
//! - `set_clipboard_text(text)`: puts text on the clipboard (tagged as ours)
//! - `init(data_dir)`: called once at startup with the data folder
//! - `foreground_window()` / `paste_into(window)`: remember which window was
//!   active, then later focus it again and send the paste keystroke (on
//!   Wayland the handle is a placeholder: the compositor refocuses it)
//! - `is_own_window(window)`: whether a window belongs to this process
//! - `protector()`: the OS secret store used to wrap the encryption keys
//! - `can_place_windows()`: whether the app may read the pointer position
//!   and move its own windows (not on Wayland, where the compositor does)
//! - `knows_copy_source()`: whether `Captured::source` can be filled in
//! - `prepare_webview(builder)`: applied to every window before it is built,
//!   on the main thread (Windows gives it a WebView2 environment that keeps
//!   crash dumps local)
//! - `prepare_popup(window)`: called once at startup, before the popup is
//!   first shown (Linux makes it a layer-shell surface when it can)
//! - `set_popup_size(window, size)`: resizes the popup
//! - `paste_keys_per_app()` / `set_terminal_apps(apps)`: whether the paste
//!   keys depend on the target app (Ctrl+Shift+V for terminals, on Linux),
//!   and the apps the user added to the built-in terminal detection
//! - `show_fatal_error(msg)` / `notify_error(summary, body)`: messages for
//!   when no Tucktray window is open (startup failure, failed paste)
//! - `os_version()` / `open_folder(dir)`: the OS and desktop for the log,
//!   and showing the log folder in the file manager
//! - `app_shortcuts_work()`: whether an app can register a global shortcut;
//!   if not, the user binds `tucktray --toggle` in the desktop's settings
//!
//! Backends: `windows.rs` and `linux.rs` (Wayland; X11 is not supported yet).

/// One copy event seen on the clipboard.
#[derive(Debug, Clone)]
pub struct Captured {
    pub text: String,
    /// Executable name of the copying app, when it can be determined.
    pub source: Option<String>,
    /// The copying app asked clipboard tools not to keep this copy
    /// (password managers do). Recorded only if the user opted in.
    pub marked_private: bool,
}

/// Opaque handle to a top-level window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowHandle(pub isize);

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use self::linux::*;

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("Tucktray supports Windows and Linux only");
