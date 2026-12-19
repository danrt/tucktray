//! Sends the paste keys through the virtual-keyboard Wayland protocol.
//!
//! Only for desktops without a RemoteDesktop portal (Sway, Hyprland), whose
//! compositors let any app use this protocol; there is no permission dialog.
//! `paste.rs` decides when it is used.

use std::{
    fs::File,
    io::Write,
    os::fd::AsFd,
    thread,
    time::{Duration, Instant},
};

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_keyboard::{KeyState, KeymapFormat},
        wl_registry::{self, WlRegistry},
        wl_seat::{self, WlSeat},
    },
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

use crate::error::{Error, Result};

/// Pause between steps, so apps take in the keymap before the keys and the
/// keys before the keyboard goes away.
const STEP: Duration = Duration::from_millis(10);

// evdev keycodes, the same as on a real keyboard.
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_V: u32 = 47;

// Real-modifier bits in an XKB modifier mask.
const MOD_SHIFT: u32 = 1 << 0;
const MOD_CONTROL: u32 = 1 << 2;

/// Just the keys used, so V is V whatever the user's layout is. Alt, Super
/// and Num Lock are never pressed, but GTK apps ignore shortcuts typed with a
/// layout that doesn't define them. XKB keycodes are evdev keycodes + 8.
const KEYMAP: &str = r#"xkb_keymap {
  xkb_keycodes "tucktray" {
    minimum = 8;
    maximum = 255;
    <LCTL> = 37;
    <LFSH> = 50;
    <AB04> = 55;
    <LALT> = 64;
    <NMLK> = 77;
    <LWIN> = 133;
  };
  xkb_types "tucktray" { include "complete" };
  xkb_compatibility "tucktray" { include "complete" };
  xkb_symbols "tucktray" {
    key <LCTL> { [ Control_L ] };
    key <LFSH> { [ Shift_L ] };
    key <AB04> { [ v, V ] };
    key <LALT> { [ Alt_L, Meta_L ] };
    key <NMLK> { [ Num_Lock ] };
    key <LWIN> { [ Super_L ] };
    modifier_map Control { <LCTL> };
    modifier_map Shift { <LFSH> };
    modifier_map Mod1 { <LALT> };
    modifier_map Mod2 { <NMLK> };
    modifier_map Mod4 { <LWIN> };
  };
};
"#;

struct State;

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Clipboard(format!("the virtual keyboard failed: {e}"))
}

/// Types Ctrl+V, or Ctrl+Shift+V with `shift`, into the focused window.
pub fn paste(shift: bool) -> Result<()> {
    let conn = Connection::connect_to_env().map_err(failed)?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(failed)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).map_err(failed)?;
    let manager: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|_| {
        Error::Clipboard(
            "this desktop has neither a remote-desktop portal nor a virtual keyboard, \
             so Tucktray cannot paste"
                .into(),
        )
    })?;
    let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());

    let mut keymap =
        File::from(memfd_create("tucktray-keymap", MemfdFlags::CLOEXEC).map_err(failed)?);
    keymap.write_all(KEYMAP.as_bytes()).map_err(failed)?;
    keymap.write_all(&[0]).map_err(failed)?;
    keyboard.keymap(
        KeymapFormat::XkbV1.into(),
        keymap.as_fd(),
        KEYMAP.len() as u32 + 1,
    );

    let began = Instant::now();
    // The compositor doesn't work out the modifier state from the keys, so
    // each modifier key comes with the mask that says it is held.
    let mut sync = |mods: Option<u32>, key: Option<(u32, KeyState)>| -> Result<()> {
        if let Some((code, state)) = key {
            keyboard.key(began.elapsed().as_millis() as u32, code, state.into());
        }
        if let Some(mods) = mods {
            keyboard.modifiers(mods, 0, 0, 0);
        }
        queue.roundtrip(&mut State).map_err(failed)?;
        thread::sleep(STEP);
        Ok(())
    };
    use KeyState::{Pressed, Released};
    sync(None, None)?; // the keymap
    sync(Some(MOD_CONTROL), Some((KEY_LEFTCTRL, Pressed)))?;
    if shift {
        sync(
            Some(MOD_CONTROL | MOD_SHIFT),
            Some((KEY_LEFTSHIFT, Pressed)),
        )?;
    }
    sync(None, Some((KEY_V, Pressed)))?;
    sync(None, Some((KEY_V, Released)))?;
    if shift {
        sync(Some(MOD_CONTROL), Some((KEY_LEFTSHIFT, Released)))?;
    }
    sync(Some(0), Some((KEY_LEFTCTRL, Released)))?;
    // Should any step fail, the connection closes and the compositor removes
    // the keyboard along with whatever it held.
    keyboard.destroy();
    queue.roundtrip(&mut State).map_err(failed)?;
    Ok(())
}
