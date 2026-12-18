//! Pasting on Wayland. An app can neither focus another app's window nor
//! type into it, so Tucktray relies on two things:
//!
//! - when the popup hides, the compositor gives focus back to the window
//!   that had it before;
//! - the RemoteDesktop portal then sends Ctrl+V as if typed, or
//!   Ctrl+Shift+V when that window is a terminal (where Ctrl+V is a
//!   terminal control key, not paste; see `terminal.rs`). The app is known
//!   where the compositor reports the active window (COSMIC); elsewhere it
//!   is always Ctrl+V.
//!
//! The portal asks the user once. The permission is kept with a restore
//! token in the data folder, so later sessions start without a dialog. One
//! session stays open while Tucktray runs. If the user declines, Tucktray
//! does not ask again until it restarts; items are still copied.

use std::{
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use ashpd::desktop::{
    PersistMode, ResponseError, Session,
    remote_desktop::{DeviceType, KeyState, RemoteDesktop},
};

use crate::error::{Error, Result};

const TOKEN_FILE: &str = "paste-permission.token";
/// Time for the popup to hide and the compositor to refocus the previous window.
const SETTLE: Duration = Duration::from_millis(150);
/// A portal start that took this long almost certainly showed the dialog...
const DIALOG_SHOWN_AFTER: Duration = Duration::from_millis(500);
/// ...and focus then needs a moment to return from it.
const AFTER_DIALOG: Duration = Duration::from_millis(400);

/// A key as an X keysym (layout-independent) and an evdev keycode (the
/// fallback for portals that only take keycodes).
#[derive(Clone, Copy)]
struct Key {
    keysym: i32,
    keycode: i32,
}

const CTRL: Key = Key {
    keysym: 0xffe3, // Control_L
    keycode: 29,    // KEY_LEFTCTRL
};
const SHIFT: Key = Key {
    keysym: 0xffe1, // Shift_L
    keycode: 42,    // KEY_LEFTSHIFT
};
const V: Key = Key {
    keysym: 0x76, // v
    keycode: 47,  // KEY_V
};

/// Modifiers held around the V key.
const CTRL_V: &[Key] = &[CTRL];
const CTRL_SHIFT_V: &[Key] = &[CTRL, SHIFT];

/// The app that was active when the popup opened; it gets the paste.
static TARGET_APP: Mutex<Option<String>> = Mutex::new(None);

pub fn set_target_app(app_id: Option<String>) {
    *TARGET_APP.lock().unwrap() = app_id;
}

static TOKEN_PATH: OnceLock<PathBuf> = OnceLock::new();
/// The user declined the portal dialog during this run.
static DECLINED: AtomicBool = AtomicBool::new(false);
static LIVE: Mutex<Option<Live>> = Mutex::new(None);

struct Live {
    proxy: RemoteDesktop<'static>,
    session: Session<'static, RemoteDesktop<'static>>,
}

pub fn set_data_dir(dir: &Path) {
    let _ = TOKEN_PATH.set(dir.join(TOKEN_FILE));
}

/// Sends the paste keys to whatever window gets focus once the popup hides.
pub fn paste() -> Result<()> {
    if DECLINED.load(Ordering::Relaxed) {
        return Err(Error::Clipboard(
            "pasting was not allowed; restart Tucktray to be asked again".into(),
        ));
    }
    let modifiers = match TARGET_APP.lock().unwrap().as_deref() {
        Some(app) if super::terminal::is_terminal(app) => CTRL_SHIFT_V,
        _ => CTRL_V,
    };
    thread::sleep(SETTLE);
    // The lock is held across awaits on purpose: pastes run one at a time
    // (two first pastes must not open two dialogs). It is only taken here,
    // inside `block_on` on the paste thread, so no async task can stall on it.
    #[allow(clippy::await_holding_lock)]
    tauri::async_runtime::block_on(async {
        let mut live = LIVE.lock().unwrap();
        if let Some(l) = live.as_ref()
            && send_paste(l, modifiers).await.is_ok()
        {
            return Ok(());
        }
        // No session yet, or it ended (revoked, portal restarted): start one.
        *live = None;
        let l = start().await?;
        send_paste(&l, modifiers)
            .await
            .map_err(|e| Error::Clipboard(format!("the paste keystroke failed: {e}")))?;
        *live = Some(l);
        Ok(())
    })
}

fn portal_error(e: ashpd::Error) -> Error {
    match e {
        ashpd::Error::Response(ResponseError::Cancelled) => {
            DECLINED.store(true, Ordering::Relaxed);
            Error::Clipboard("pasting was not allowed; the item is copied".into())
        }
        ashpd::Error::PortalNotFound(_) => Error::Clipboard(
            "this desktop has no remote-desktop portal, so Tucktray cannot paste".into(),
        ),
        e => Error::Clipboard(format!("the remote-desktop portal failed: {e}")),
    }
}

async fn start() -> Result<Live> {
    let began = Instant::now();
    let proxy = RemoteDesktop::new().await.map_err(portal_error)?;
    let session = proxy.create_session().await.map_err(portal_error)?;
    let token = TOKEN_PATH
        .get()
        .and_then(|p| std::fs::read_to_string(p).ok());
    proxy
        .select_devices(
            &session,
            DeviceType::Keyboard.into(),
            token.as_deref().map(str::trim),
            PersistMode::ExplicitlyRevoked,
        )
        .await
        .and_then(|r| r.response())
        .map_err(portal_error)?;
    let selected = proxy
        .start(&session, None)
        .await
        .and_then(|r| r.response())
        .map_err(portal_error)?;
    if !selected.devices().contains(DeviceType::Keyboard) {
        let _ = session.close().await;
        return Err(Error::Clipboard("keyboard access was not granted".into()));
    }
    // Tokens are single-use: keep the new one for the next start.
    if let (Some(path), Some(new)) = (TOKEN_PATH.get(), selected.restore_token())
        && let Err(e) = crate::write_atomic(path, new.as_bytes())
    {
        eprintln!("tucktray: cannot save the paste permission: {e}");
    }
    if began.elapsed() > DIALOG_SHOWN_AFTER {
        thread::sleep(AFTER_DIALOG);
    }
    Ok(Live { proxy, session })
}

async fn send_paste(l: &Live, modifiers: &[Key]) -> ashpd::Result<()> {
    if press(l, modifiers, true).await.is_ok() {
        return Ok(());
    }
    // Some portals only take keycodes. Make sure no modifier is left held.
    for m in modifiers {
        let _ = l
            .proxy
            .notify_keyboard_keysym(&l.session, m.keysym, KeyState::Released)
            .await;
    }
    press(l, modifiers, false).await
}

/// Holds `modifiers` (in order), taps V, then releases them (in reverse).
async fn press(l: &Live, modifiers: &[Key], by_keysym: bool) -> ashpd::Result<()> {
    let steps = modifiers
        .iter()
        .map(|&k| (k, KeyState::Pressed))
        .chain([(V, KeyState::Pressed), (V, KeyState::Released)])
        .chain(modifiers.iter().rev().map(|&k| (k, KeyState::Released)));
    for (key, state) in steps {
        if by_keysym {
            l.proxy
                .notify_keyboard_keysym(&l.session, key.keysym, state)
                .await?;
        } else {
            l.proxy
                .notify_keyboard_keycode(&l.session, key.keycode, state)
                .await?;
        }
    }
    Ok(())
}
