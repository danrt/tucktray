//! Signed auto-updates from the GitHub releases of danrt/tucktray.
//!
//! The app checks shortly after start and then every few hours (if enabled),
//! and on demand from the tray or Settings. A found update is only installed
//! when the user asks: the tray item and Settings offer it. Every package is
//! verified against the public key in `tauri.conf.json` before it runs.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, menu::MenuItem};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::{
    AppState,
    error::{Error, Result},
    now_ms,
};

pub const EV_UPDATE_STATUS: &str = "update-status";
/// Opens Settings at startup; the new version gets it after an update
/// installed from there.
pub const SETTINGS_ARG: &str = "--settings";
const FIRST_CHECK: Duration = Duration::from_secs(20);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Default)]
pub struct UpdateState {
    pending: Mutex<Option<Update>>,
    checking: AtomicBool,
    installing: AtomicBool,
    error: Mutex<Option<String>>,
    /// Arguments for the new version, once an update is installed: the exit
    /// handler starts it with these (see `relaunch_if_updated`).
    relaunch_args: Mutex<Option<Vec<&'static str>>>,
    last_checked: Mutex<Option<i64>>,
    /// The tray's update item; its text says whether an update is waiting.
    pub tray_item: Mutex<Option<MenuItem<tauri::Wry>>>,
}

/// What the Settings page shows.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    current: String,
    available: Option<String>,
    notes: Option<String>,
    checking: bool,
    installing: bool,
    error: Option<String>,
    last_checked: Option<i64>,
}

pub fn info(app: &AppHandle) -> UpdateInfo {
    let s = app.state::<UpdateState>();
    let pending = s.pending.lock().unwrap();
    UpdateInfo {
        current: app.package_info().version.to_string(),
        available: pending.as_ref().map(|u| u.version.clone()),
        notes: pending.as_ref().and_then(|u| u.body.clone()),
        checking: s.checking.load(Ordering::Relaxed),
        installing: s.installing.load(Ordering::Relaxed),
        error: s.error.lock().unwrap().clone(),
        last_checked: *s.last_checked.lock().unwrap(),
    }
}

fn publish(app: &AppHandle) {
    let info = info(app);
    if let Some(item) = app
        .state::<UpdateState>()
        .tray_item
        .lock()
        .unwrap()
        .as_ref()
    {
        let text = match &info.available {
            Some(v) => format!("Install update {v}"),
            None => "Check for updates…".to_string(),
        };
        let _ = item.set_text(text);
    }
    let _ = app.emit(EV_UPDATE_STATUS, info);
}

/// Asks GitHub whether a newer version has been released.
pub async fn check(app: &AppHandle) -> Result<UpdateInfo> {
    let s = app.state::<UpdateState>();
    if s.checking.swap(true, Ordering::Relaxed) {
        return Ok(info(app)); // a check is already running
    }
    publish(app);
    let result = async { app.updater()?.check().await }.await;
    *s.last_checked.lock().unwrap() = Some(now_ms());
    match result {
        Ok(update) => {
            *s.pending.lock().unwrap() = update;
            *s.error.lock().unwrap() = None;
        }
        Err(e) => *s.error.lock().unwrap() = Some(format!("Could not check for updates: {e}")),
    }
    s.checking.store(false, Ordering::Relaxed);
    publish(app);
    Ok(info(app))
}

/// Downloads, verifies and starts the installer of the waiting update. On
/// Windows the installer closes Tucktray and starts the new version. On Linux
/// the package is installed while Tucktray runs, so it then quits and starts
/// the new version itself.
pub async fn install(app: &AppHandle) -> Result<()> {
    let s = app.state::<UpdateState>();
    let Some(update) = s.pending.lock().unwrap().take() else {
        return Err(Error::Invalid(
            "no update is waiting; check for updates first".into(),
        ));
    };
    if s.installing.swap(true, Ordering::Relaxed) {
        *s.pending.lock().unwrap() = Some(update);
        return Ok(());
    }
    publish(app);
    let result = update.download_and_install(|_, _| {}, || {}).await;
    if result.is_ok() {
        // Reopen Settings if the update was installed from there.
        let args = if app.get_webview_window(crate::SETTINGS).is_some() {
            vec!["--background", SETTINGS_ARG]
        } else {
            vec!["--background"]
        };
        *s.relaunch_args.lock().unwrap() = Some(args);
        app.exit(0);
        return Ok(());
    }
    s.installing.store(false, Ordering::Relaxed);
    if let Err(e) = result {
        let msg = format!("Could not install the update: {e}");
        *s.error.lock().unwrap() = Some(msg.clone());
        *s.pending.lock().unwrap() = Some(update);
        publish(app);
        return Err(Error::Update(msg));
    }
    Ok(())
}

/// Called on `RunEvent::Exit`: after an installed update, starts the new
/// version. The single-instance lock is released first, or the new process
/// would find this one still running and quit.
pub fn relaunch_if_updated(app: &AppHandle) {
    let Some(args) = app
        .state::<UpdateState>()
        .relaunch_args
        .lock()
        .unwrap()
        .take()
    else {
        return;
    };
    tauri_plugin_single_instance::destroy(app);
    let started = tauri::process::current_binary(&app.env())
        .and_then(|exe| std::process::Command::new(exe).args(args).spawn());
    if let Err(e) = started {
        eprintln!("tucktray: could not start the updated version: {e}");
    }
}

/// The tray item: install a waiting update, or check for one and show the
/// result in Settings.
pub fn on_tray_click(app: &AppHandle) {
    let app = app.clone();
    let waiting = app.state::<UpdateState>().pending.lock().unwrap().is_some();
    if !waiting {
        crate::open_settings_window(&app);
    }
    tauri::async_runtime::spawn(async move {
        let _ = if waiting {
            install(&app).await
        } else {
            check(&app).await.map(|_| ())
        };
    });
}

/// Checks in the background while "Check for updates automatically" is on.
pub fn start_background_checks(app: &AppHandle) {
    let app = app.clone();
    let _ = thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            thread::sleep(FIRST_CHECK);
            loop {
                let auto = app.state::<AppState>().settings.lock().unwrap().auto_update;
                let waiting = app.state::<UpdateState>().pending.lock().unwrap().is_some();
                if auto && !waiting {
                    let _ = tauri::async_runtime::block_on(check(&app));
                }
                thread::sleep(CHECK_EVERY);
            }
        });
}
