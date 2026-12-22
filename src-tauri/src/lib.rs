mod commands;
mod crypto;
mod error;
mod history;
mod logging;
mod platform;
mod settings;
mod store;
mod updates;

/// The history internals, exposed only to the benchmarks in `benches/`.
#[cfg(feature = "bench")]
#[doc(hidden)]
pub mod bench_api {
    pub use crate::{crypto::Vault, history::History, store::Store};
}

use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, RunEvent, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

use crate::{
    crypto::Vault,
    error::{Error, Result},
    history::History,
    platform::WindowHandle,
    settings::{CaptureFilter, PopupPosition, Settings},
    store::Store,
};

pub const POPUP: &str = "popup";
pub const SETTINGS: &str = "settings";
/// Emitted to all windows whenever the history changes.
pub const EV_HISTORY_CHANGED: &str = "history-changed";
/// Command-line flag: show or hide the popup. A second launch passes it to
/// the running instance, so desktops where apps cannot register a shortcut
/// bind `tucktray --toggle` instead.
pub const TOGGLE_ARG: &str = "--toggle";

/// The command that toggles the popup, for the user to bind to a key.
pub fn toggle_command() -> String {
    // Inside an AppImage the binary path is a temporary mount; the image is
    // what must be run.
    let exe = std::env::var_os("APPIMAGE")
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "tucktray".into());
    if exe.contains(char::is_whitespace) {
        format!("\"{exe}\" {TOGGLE_ARG}")
    } else {
        format!("{exe} {TOGGLE_ARG}")
    }
}

/// Emitted to the popup each time it is shown, so it can reset its state.
pub const EV_POPUP_SHOWN: &str = "popup-shown";

pub struct AppState {
    pub history: Mutex<History>,
    pub settings: Mutex<Settings>,
    pub filter: Mutex<CaptureFilter>,
    pub paused: AtomicBool,
    /// The window that was active when the popup opened; paste goes there.
    pub prev_window: Mutex<Option<WindowHandle>>,
    pub settings_path: PathBuf,
    /// The tray's "Pause recording" item, kept in step with `paused`.
    pub pause_item: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
    /// Last on-screen position of the popup (physical pixels).
    pub last_popup_pos: Mutex<Option<(i32, i32)>>,
    pub popup_pos_path: PathBuf,
    /// No settings file existed when this session started.
    pub first_run: bool,
    /// The thread that deletes private items when their time is up.
    pub expiry_thread: Mutex<Option<std::thread::Thread>>,
}

/// Deletes private items whose time is up. Returns when the next one is due
/// (Unix ms), if any.
pub fn expire_private(app: &AppHandle) -> Option<i64> {
    let state = app.state::<AppState>();
    let minutes = state.settings.lock().unwrap().private_keep_minutes;
    if minutes == 0 {
        return None;
    }
    let keep = i64::from(minutes) * 60_000;
    let mut history = state.history.lock().unwrap();
    let removed = history.expire_private(keep, now_ms());
    let next = history.next_private_expiry(keep);
    drop(history);
    match removed {
        Ok(0) => {}
        Ok(n) => {
            log::debug!("deleted {n} expired private items");
            let _ = app.emit(EV_HISTORY_CHANGED, ());
        }
        Err(e) => log::warn!("could not delete expired private items: {e}"),
    }
    next
}

/// Longest wait between checks, so a missed wake-up (sleep, a clock change)
/// costs at most this long.
const EXPIRY_MAX_WAIT_MS: i64 = 60_000;

fn start_private_expiry(app: &AppHandle) -> std::io::Result<()> {
    let worker = app.clone();
    let handle = std::thread::Builder::new()
        .name("private-expiry".into())
        .spawn(move || {
            loop {
                match expire_private(&worker) {
                    Some(due) => {
                        let wait = (due - now_ms()).clamp(200, EXPIRY_MAX_WAIT_MS);
                        std::thread::park_timeout(std::time::Duration::from_millis(wait as u64));
                    }
                    // Nothing to expire: sleep until a private copy or a
                    // settings change wakes it.
                    None => std::thread::park(),
                }
            }
        })?;
    *app.state::<AppState>().expiry_thread.lock().unwrap() = Some(handle.thread().clone());
    Ok(())
}

/// Makes the expiry thread look again (new private item, changed settings).
pub fn wake_private_expiry(app: &AppHandle) {
    if let Some(t) = app
        .state::<AppState>()
        .expiry_thread
        .lock()
        .unwrap()
        .as_ref()
    {
        t.unpark();
    }
}

pub fn set_paused(app: &AppHandle, paused: bool) {
    let state = app.state::<AppState>();
    state.paused.store(paused, Ordering::Relaxed);
    if let Some(item) = state.pause_item.lock().unwrap().as_ref() {
        let _ = item.set_checked(paused);
    }
    let _ = app.emit(EV_HISTORY_CHANGED, ());
}

/// Writes a file so that a crash or power cut leaves either the old or the
/// new content, never a partial or empty file: temp file, flush to disk,
/// then rename over the target.
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> crate::error::Result<()> {
    use std::io::Write as _;
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn on_copy(app: &AppHandle, c: platform::Captured) {
    let state = app.state::<AppState>();
    // Debug lines name the source app but never quote the text.
    let source = c.source.as_deref().unwrap_or("unknown app");
    if state.paused.load(Ordering::Relaxed) {
        log::debug!("copy from {source} skipped: recording is paused");
        return;
    }
    let rejected =
        state
            .filter
            .lock()
            .unwrap()
            .rejects(&c.text, c.source.as_deref(), c.marked_private);
    if let Some(reason) = rejected {
        log::debug!(
            "copy of {} bytes from {source} skipped: {reason}",
            c.text.len()
        );
        return;
    }
    let (max_items, max_age) = {
        let s = state.settings.lock().unwrap();
        (s.max_items, s.max_age_days)
    };
    let now = now_ms();
    let mut history = state.history.lock().unwrap();
    match history.capture(&c.text, c.source.as_deref(), c.marked_private, now) {
        Ok(id) => log::debug!(
            "copy of {} bytes from {source} recorded as item {id}{}",
            c.text.len(),
            if c.marked_private { " (private)" } else { "" }
        ),
        Err(e) => {
            log::error!("could not save copy: {e}");
            return;
        }
    }
    if let Err(e) = history.enforce_retention(max_items, max_age, now) {
        log::warn!("retention failed: {e}");
    }
    drop(history);
    if c.marked_private {
        wake_private_expiry(app);
    }
    let _ = app.emit(EV_HISTORY_CHANGED, ());
}

/// Shows the popup next to the mouse cursor, or hides it if already visible.
pub fn toggle_popup(app: &AppHandle, remember_foreground: bool) {
    let Some(win) = app.get_webview_window(POPUP) else {
        return;
    };
    if win.is_visible().unwrap_or(false) {
        let _ = win.hide();
        return;
    }
    let target = if remember_foreground {
        platform::foreground_window().filter(|w| !platform::is_own_window(*w))
    } else {
        None
    };
    *app.state::<AppState>().prev_window.lock().unwrap() = target;
    // The thread may wake up to a minute late; never show an expired item.
    expire_private(app);

    log::debug!(
        "opening the popup ({})",
        if target.is_some() {
            "paste target found"
        } else {
            "no paste target"
        }
    );
    place_popup(app, &win);
    let _ = win.show();
    let _ = win.set_focus();
    let _ = win.emit(EV_POPUP_SHOWN, ());
}

/// Popup size in logical pixels; the narrow width drops the full-text pane
/// and keeps the list as wide as in the wide layout.
const POPUP_WIDE: f64 = 760.0;
const POPUP_NARROW: f64 = 420.0;
const POPUP_HEIGHT: f64 = 460.0;

/// Sizes the popup for the chosen layout, keeping it on screen if it is open.
pub fn apply_popup_size(app: &AppHandle, show_preview: bool) {
    let Some(win) = app.get_webview_window(POPUP) else {
        return;
    };
    let width = if show_preview {
        POPUP_WIDE
    } else {
        POPUP_NARROW
    };
    platform::set_popup_size(&win, LogicalSize::new(width, POPUP_HEIGHT));
    if win.is_visible().unwrap_or(false) {
        keep_on_screen(app, &win);
    }
}

/// Moves the window back inside the work area of the monitor it is on.
fn keep_on_screen(app: &AppHandle, win: &tauri::WebviewWindow) {
    if !platform::can_place_windows() {
        return;
    }
    let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) else {
        return;
    };
    let Ok(Some(monitor)) = app.monitor_from_point(pos.x as f64 + 8.0, pos.y as f64 + 8.0) else {
        return;
    };
    let area = monitor.work_area();
    let (ax, ay) = (area.position.x, area.position.y);
    let (aw, ah) = (area.size.width as i32, area.size.height as i32);
    let x = pos.x.min(ax + aw - size.width as i32).max(ax);
    let y = pos.y.min(ay + ah - size.height as i32).max(ay);
    if (x, y) != (pos.x, pos.y) {
        let _ = win.set_position(PhysicalPosition::new(x, y));
    }
}

/// Moves the (hidden) popup to where it should open, per the settings.
fn place_popup(app: &AppHandle, win: &tauri::WebviewWindow) {
    if !platform::can_place_windows() {
        return; // the compositor decides
    }
    let state = app.state::<AppState>();
    let mode = state.settings.lock().unwrap().popup_position;
    if mode == PopupPosition::Last {
        let last = *state.last_popup_pos.lock().unwrap();
        // Only reuse it if that spot is still on a connected screen.
        if let Some((x, y)) = last.filter(|&(x, y)| on_some_monitor(app, x + 40, y + 20)) {
            let _ = win.set_position(PhysicalPosition::new(x, y));
            return;
        }
    }
    let Ok(cursor) = app.cursor_position() else {
        return;
    };
    let Ok(Some(monitor)) = app.monitor_from_point(cursor.x, cursor.y) else {
        return;
    };
    let area = monitor.work_area();
    let (ax, ay) = (area.position.x, area.position.y);
    let (aw, ah) = (area.size.width as i32, area.size.height as i32);
    // Moving onto a monitor with a different scale makes Windows resize the
    // window mid-move, which spoils the position. Hop to the target monitor's
    // corner first so it rescales, then place it using its real new size.
    if win
        .scale_factor()
        .is_ok_and(|s| (s - monitor.scale_factor()).abs() > f64::EPSILON)
    {
        let _ = win.set_position(PhysicalPosition::new(ax, ay));
    }
    let Ok(size) = win.outer_size() else { return };
    let ratio = monitor.scale_factor() / win.scale_factor().unwrap_or(1.0);
    let (w, h) = (
        (size.width as f64 * ratio) as i32,
        (size.height as f64 * ratio) as i32,
    );
    let x = (cursor.x as i32 + 12).min(ax + aw - w).max(ax);
    // Open above the cursor if there is no room below it.
    let mut y = cursor.y as i32 + 12;
    if y + h > ay + ah {
        y = cursor.y as i32 - h - 12;
    }
    let y = y.min(ay + ah - h).max(ay);
    let _ = win.set_position(PhysicalPosition::new(x, y));
}

fn on_some_monitor(app: &AppHandle, x: i32, y: i32) -> bool {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .any(|m| {
            let a = m.work_area();
            x >= a.position.x
                && y >= a.position.y
                && x < a.position.x + a.size.width as i32
                && y < a.position.y + a.size.height as i32
        })
}

/// Records where the popup is, so "open where I last left it" can reuse it.
fn remember_popup_position(app: &AppHandle, win: &tauri::WebviewWindow) {
    if !platform::can_place_windows() {
        return;
    }
    let Ok(pos) = win.outer_position() else {
        return;
    };
    let state = app.state::<AppState>();
    let mut last = state.last_popup_pos.lock().unwrap();
    if *last == Some((pos.x, pos.y)) {
        return;
    }
    *last = Some((pos.x, pos.y));
    if let Ok(json) = serde_json::to_vec(&[pos.x, pos.y]) {
        let _ = std::fs::write(&state.popup_pos_path, json);
    }
}

fn load_popup_position(path: &std::path::Path) -> Option<(i32, i32)> {
    let bytes = std::fs::read(path).ok()?;
    let [x, y]: [i32; 2] = serde_json::from_slice(&bytes).ok()?;
    Some((x, y))
}

pub fn open_settings_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(SETTINGS) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }
    // Windows are built on the main thread, where the WebView2 environment
    // lives; commands and update checks call this from other threads.
    let app = app.clone();
    let _ = app.clone().run_on_main_thread(move || {
        if app.get_webview_window(SETTINGS).is_some() {
            return; // opened twice in a row
        }
        let builder =
            WebviewWindowBuilder::new(&app, SETTINGS, WebviewUrl::App("index.html".into()))
                .title("Tucktray settings")
                .inner_size(620.0, 720.0)
                .min_inner_size(480.0, 480.0)
                .center();
        if let Err(e) = platform::prepare_webview(builder).build() {
            log::warn!("cannot open settings: {e}");
        }
    });
}

/// Replaces the registered global shortcut. On failure the old one is restored.
pub fn apply_shortcut(app: &AppHandle, new: &str, old: Option<&str>) -> Result<()> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    if let Err(e) = gs.register(new) {
        if let Some(old) = old {
            let _ = gs.register(old);
        }
        return Err(Error::Invalid(format!(
            "cannot use shortcut `{new}`: {e}. It may be taken by another app."
        )));
    }
    Ok(())
}

pub fn apply_autostart(app: &AppHandle, enabled: bool) -> Result<()> {
    let al = app.autolaunch();
    let current = al.is_enabled().unwrap_or(false);
    let r = match (enabled, current) {
        (true, false) => al.enable(),
        (false, true) => al.disable(),
        _ => Ok(()),
    };
    r.map_err(|e| Error::Invalid(format!("cannot change start at login: {e}")))
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open history", true, None::<&str>)?;
    let pause = CheckMenuItem::with_id(app, "pause", "Pause recording", true, false, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    let update = MenuItem::with_id(app, "update", "Check for updates…", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Tucktray", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &pause, &settings, &update, &sep, &quit])?;
    *app.state::<updates::UpdateState>()
        .tray_item
        .lock()
        .unwrap() = Some(update);

    let pause_item = pause.clone();
    *app.state::<AppState>().pause_item.lock().unwrap() = Some(pause.clone());
    TrayIconBuilder::with_id("main")
        .icon(app.default_window_icon().cloned().expect("bundle icon"))
        .tooltip("Tucktray: clipboard history")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "open" => toggle_popup(app, false),
            // The menu has already flipped the check mark.
            "pause" => set_paused(app, pause_item.is_checked().unwrap_or(false)),
            "settings" => open_settings_window(app),
            "update" => updates::on_tray_click(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_popup(tray.app_handle(), false);
            }
        })
        .build(app)?;
    Ok(())
}

/// Files that make up a Tucktray data folder. `key.bin` goes last: the move is
/// retried on the next start until the key is in place.
const DATA_FILES: [&str; 6] = [
    "history.db",
    "history.db-wal",
    "history.db-shm",
    "settings.json",
    "popup-position.json",
    "key.bin",
];

/// One-time move of data from the roaming folder used by earlier builds.
/// Runs only while the local folder has no key yet, so it never overwrites
/// a local history.
fn move_from_roaming(roaming: &std::path::Path, local: &std::path::Path) {
    if roaming == local || local.join("key.bin").exists() || !roaming.join("key.bin").exists() {
        return;
    }
    if let Err(e) = std::fs::create_dir_all(local) {
        log::warn!("cannot create the data folder: {e}");
        return;
    }
    for name in DATA_FILES {
        let from = roaming.join(name);
        if from.exists()
            && let Err(e) = std::fs::rename(&from, local.join(name))
        {
            log::warn!("cannot move {name} out of the roaming folder: {e}");
        }
    }
    let _ = std::fs::remove_dir(roaming); // only succeeds if now empty
}

/// Runs [`try_setup`]. A failure there would otherwise be a panic, which
/// release builds turn into a silent abort: show it, then quit.
fn setup(app: &mut tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    if let Err(e) = try_setup(app) {
        log::error!("cannot start: {e}");
        platform::show_fatal_error(&e.to_string());
        std::process::exit(1);
    }
    Ok(())
}

fn try_setup(app: &mut tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    // TUCKTRAY_DATA_DIR points the app at another history (tests, benchmarks).
    let dir = match std::env::var_os("TUCKTRAY_DATA_DIR") {
        Some(d) => PathBuf::from(d),
        // Local, not roaming: history and key must not be copied to a server
        // with roaming profiles or redirected AppData.
        None => {
            let local = app.path().app_local_data_dir()?;
            if let Ok(roaming) = app.path().app_data_dir() {
                move_from_roaming(&roaming, &local);
            }
            local
        }
    };
    std::fs::create_dir_all(&dir)?;
    logging::open(&dir);
    log::info!(
        "Tucktray {} starting on {} ({}), web view {}{}",
        app.package_info().version,
        platform::os_version(),
        std::env::consts::ARCH,
        tauri::webview_version().unwrap_or_else(|_| "unknown".into()),
        if std::env::var_os("TUCKTRAY_DATA_DIR").is_some() {
            ", custom data folder"
        } else {
            ""
        }
    );
    // Owner-only, whatever the umask: the files are encrypted, but nobody
    // else should be able to read, swap or delete them.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    platform::init(&dir);
    let settings_path = dir.join("settings.json");
    let first_run = !settings_path.exists();

    let settings = Settings::load(&settings_path);
    let filter =
        CaptureFilter::new(&settings).or_else(|_| CaptureFilter::new(&Settings::default()))?;
    platform::set_read_private(settings.record_private);
    platform::set_terminal_apps(&settings.terminal_apps);
    let vault = Vault::load_or_create(&dir.join("key.bin"), platform::protector().as_ref())?;
    let store = Store::open(&dir.join("history.db"), vault)?;
    let mut history = History::new(store)?;
    history.enforce_retention(settings.max_items, settings.max_age_days, now_ms())?;

    if first_run {
        settings.save(&settings_path)?;
    }
    log::info!("{} items; {}", history.len(), settings.summary(first_run));
    let shortcut = settings.shortcut.clone();
    let start_at_login = settings.start_at_login;
    let show_preview = settings.show_preview;
    app.manage(AppState {
        history: Mutex::new(history),
        settings: Mutex::new(settings),
        filter: Mutex::new(filter),
        paused: AtomicBool::new(false),
        prev_window: Mutex::new(None),
        settings_path,
        pause_item: Mutex::new(None),
        last_popup_pos: Mutex::new(load_popup_position(&dir.join("popup-position.json"))),
        popup_pos_path: dir.join("popup-position.json"),
        first_run,
        expiry_thread: Mutex::new(None),
    });
    start_private_expiry(&handle)?;

    // The popup is declared in tauri.conf.json with `create: false` so that
    // it can get the platform's webview setup first.
    let popup_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == POPUP)
        .cloned()
        .ok_or_else(|| Error::Invalid("the popup window is not configured".into()))?;
    platform::prepare_webview(WebviewWindowBuilder::from_config(&handle, &popup_config)?)
        .build()?;

    app.manage(updates::UpdateState::default());
    build_tray(&handle)?;
    updates::start_background_checks(&handle);
    apply_popup_size(&handle, show_preview);

    let shortcut_ok = if platform::app_shortcuts_work() {
        apply_shortcut(&handle, &shortcut, None)
    } else {
        Ok(())
    };
    if let Err(e) = &shortcut_ok {
        log::warn!("{e}");
    }
    let _ = apply_autostart(&handle, start_at_login);

    let watcher_app = handle.clone();
    platform::start_watcher(move |c| on_copy(&watcher_app, c))?;
    log::info!("watching the clipboard");

    if let Some(popup) = app.get_webview_window(POPUP) {
        platform::prepare_popup(&popup);
        let p = popup.clone();
        let app_for_popup = handle.clone();
        popup.on_window_event(move |e| match e {
            WindowEvent::Focused(false) => {
                remember_popup_position(&app_for_popup, &p);
                let _ = p.hide();
            }
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = p.hide();
            }
            _ => {}
        });
    }

    // Show settings on first run (so the shortcut is discoverable), when the
    // shortcut could not be registered, or when asked to (after an update
    // installed from Settings); stay in the tray otherwise.
    let background = std::env::args().any(|a| a == "--background");
    let asked = std::env::args().any(|a| a == updates::SETTINGS_ARG);
    if asked || ((first_run || shortcut_ok.is_err()) && !background) {
        open_settings_window(&handle);
    } else if std::env::args().any(|a| a == TOGGLE_ARG) {
        // `tucktray --toggle` bound to a key while Tucktray wasn't running.
        toggle_popup(&handle, true);
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::init();
    // Must be first: a second launch just opens the existing instance.
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if args.iter().any(|a| a == TOGGLE_ARG) {
                toggle_popup(app, true);
            } else {
                open_settings_window(app);
            }
        }));
    // Only where it works: on Linux it would start an X11 thread that wakes
    // 20 times a second for nothing.
    let builder = if platform::app_shortcuts_work() {
        builder.plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == ShortcutState::Pressed {
                        toggle_popup(app, true);
                    }
                })
                .build(),
        )
    } else {
        builder
    };
    builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            commands::list_items,
            commands::item_text,
            commands::activate_item,
            commands::set_pinned,
            commands::delete_item,
            commands::update_item,
            commands::clear_history,
            commands::get_settings,
            commands::save_settings,
            commands::get_status,
            commands::set_paused,
            commands::hide_popup,
            commands::set_show_preview,
            commands::update_status,
            commands::check_for_update,
            commands::install_update,
            commands::open_settings,
            commands::copy_text,
            commands::set_detailed_logging,
            commands::open_log_folder,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tucktray")
        .run(|app, event| match event {
            // Closing the settings window must not quit the tray app.
            RunEvent::ExitRequested {
                api, code: None, ..
            } => api.prevent_exit(),
            RunEvent::Exit => {
                log::info!("quitting");
                updates::relaunch_if_updated(app);
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roaming_data_moves_once_and_never_overwrites() {
        let base = tempfile::tempdir().unwrap();
        let (roaming, local) = (base.path().join("roaming"), base.path().join("local"));
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::write(roaming.join("key.bin"), b"k").unwrap();
        std::fs::write(roaming.join("history.db"), b"h").unwrap();
        move_from_roaming(&roaming, &local);
        assert_eq!(std::fs::read(local.join("key.bin")).unwrap(), b"k");
        assert_eq!(std::fs::read(local.join("history.db")).unwrap(), b"h");
        assert!(!roaming.exists());

        // A local key already exists: a roaming folder is left alone.
        std::fs::create_dir_all(&roaming).unwrap();
        std::fs::write(roaming.join("key.bin"), b"other").unwrap();
        move_from_roaming(&roaming, &local);
        assert_eq!(std::fs::read(local.join("key.bin")).unwrap(), b"k");
        assert!(roaming.join("key.bin").exists());
    }
}
