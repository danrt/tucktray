//! Shows the popup as a layer-shell surface (wlr-layer-shell) instead of a
//! normal window. It then gets no dock or Alt+Tab entry, is never tiled, and
//! always appears on top, centered on the active output.
//!
//! libgtk-layer-shell is loaded at runtime, so it is an optional dependency:
//! without it, or on a compositor without layer-shell, the popup stays a
//! normal window.

use std::{ffi::c_int, sync::OnceLock};

use gtk::{glib::translate::ToGlibPtr, prelude::*};
use libloading::Library;

type GtkWindowPtr = *mut gtk::ffi::GtkWindow;

/// `GtkLayerShellLayer::GTK_LAYER_SHELL_LAYER_OVERLAY`
const LAYER_OVERLAY: c_int = 3;
/// `GtkLayerShellKeyboardMode::GTK_LAYER_SHELL_KEYBOARD_MODE_EXCLUSIVE`.
/// With "on demand", COSMIC didn't give the popup the keyboard when it was
/// opened from a desktop shortcut. Exclusive still lets a click on another
/// window take focus there, so the popup hides on blur as before.
const KEYBOARD_EXCLUSIVE: c_int = 1;

struct Lib {
    is_supported: unsafe extern "C" fn() -> c_int,
    init_for_window: unsafe extern "C" fn(GtkWindowPtr),
    set_layer: unsafe extern "C" fn(GtkWindowPtr, c_int),
    set_keyboard_mode: unsafe extern "C" fn(GtkWindowPtr, c_int),
    set_namespace: unsafe extern "C" fn(GtkWindowPtr, *const std::ffi::c_char),
    /// Kept loaded for the life of the process.
    _lib: Library,
}

fn lib() -> Option<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(|| unsafe { load().ok() }).as_ref()
}

/// # Safety
/// The symbols are declared with the signatures of gtk-layer-shell 0.6+.
unsafe fn load() -> Result<Lib, libloading::Error> {
    unsafe {
        let lib = Library::new("libgtk-layer-shell.so.0")?;
        Ok(Lib {
            is_supported: *lib.get(b"gtk_layer_is_supported\0")?,
            init_for_window: *lib.get(b"gtk_layer_init_for_window\0")?,
            set_layer: *lib.get(b"gtk_layer_set_layer\0")?,
            set_keyboard_mode: *lib.get(b"gtk_layer_set_keyboard_mode\0")?,
            set_namespace: *lib.get(b"gtk_layer_set_namespace\0")?,
            _lib: lib,
        })
    }
}

/// Turns `window` into a layer surface. Must run on the GTK thread, before
/// the window is first shown. Returns false (and leaves the window alone)
/// when the library or the protocol is missing.
pub fn make_layer(window: &gtk::ApplicationWindow) -> bool {
    let Some(l) = lib() else {
        return false;
    };
    let w: GtkWindowPtr = window.upcast_ref::<gtk::Window>().to_glib_none().0;
    unsafe {
        if (l.is_supported)() == 0 {
            return false;
        }
        if window.is_realized() {
            // gtk-layer-shell must set up the surface itself.
            window.unrealize();
        }
        (l.init_for_window)(w);
        (l.set_namespace)(w, c"tucktray".as_ptr());
        (l.set_layer)(w, LAYER_OVERLAY);
        (l.set_keyboard_mode)(w, KEYBOARD_EXCLUSIVE);
    }
    true
}
