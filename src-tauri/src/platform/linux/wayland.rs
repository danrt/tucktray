//! Wayland clipboard through data-control: `ext-data-control-v1`, or the older
//! `zwlr-data-control-unstable-v1` that many compositors still offer. Both
//! have the same shape, so thin enums drive either one.
//!
//! One thread owns the connection. It records every new clipboard selection
//! (the middle-click primary selection is ignored) and serves the text that
//! Tucktray puts on the clipboard for as long as it stays there.
//!
//! GNOME offers neither protocol, so the watcher cannot start there.
//!
//! Where the compositor reports the active window (COSMIC's toplevel-info
//! on top of `ext-foreign-toplevel-list`, or `wlr-foreign-toplevel-management`
//! on Sway, Hyprland and other wlroots-style compositors), the same thread also tracks which
//! app is active, so a paste can use the keys that app expects.

use std::{
    collections::HashMap,
    io::{PipeReader, PipeWriter, Read, Write},
    os::fd::{AsFd, OwnedFd},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{ObjectId, WaylandError},
    event_created_child,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self as ext_device, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self as ext_offer, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self as ext_source, ExtDataControlSourceV1},
};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self as ext_handle, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self as ext_list, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self as wlr_device, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::{self as wlr_offer, ZwlrDataControlOfferV1},
    zwlr_data_control_source_v1::{self as wlr_source, ZwlrDataControlSourceV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as wlr_handle, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as wlr_list, ZwlrForeignToplevelManagerV1},
};

use super::cosmic_toplevel::{
    zcosmic_toplevel_handle_v1::{self as cosmic_handle, ZcosmicToplevelHandleV1},
    zcosmic_toplevel_info_v1::{self as cosmic_info, ZcosmicToplevelInfoV1},
};
use crate::{
    error::{Error, Result},
    platform::Captured,
};

/// Text types we read, most preferred first.
const TEXT_MIMES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
/// Set on everything Tucktray puts on the clipboard, so the watcher skips it.
const OWN_MIME: &str = "application/x-tucktray-own";
/// KDE's convention, also used by KeePassXC: "don't keep this copy".
/// Tucktray sets it too, so other clipboard managers leave its copies alone.
const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";

/// One byte more than the largest item the settings allow: anything bigger
/// would be rejected anyway, so stop reading there.
const MAX_READ: usize = 10_240 * 1024 + 1;
/// A source app that stalls must not stall the watcher.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// An offer announcing more types than this is not a normal copy.
const MAX_MIMES: usize = 64;

static READ_PRIVATE: AtomicBool = AtomicBool::new(false);

/// Whether the compositor reports the active window (see `active_app`).
static TRACKS_ACTIVE_APP: AtomicBool = AtomicBool::new(false);

pub fn tracks_active_app() -> bool {
    TRACKS_ACTIVE_APP.load(Ordering::Relaxed)
}

/// App id of the most recently activated window that isn't Tucktray's own.
static ACTIVE_APP: Mutex<Option<String>> = Mutex::new(None);

/// The app id of the active window, if the compositor reports it. While a
/// Tucktray window is active, this is the app that was active before it.
pub fn active_app() -> Option<String> {
    ACTIVE_APP.lock().unwrap().clone()
}

/// Whether an app id is Tucktray's own (GTK uses the program name).
fn is_own_app(app_id: &str) -> bool {
    let own = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
    app_id.eq_ignore_ascii_case("tucktray") || own.is_some_and(|o| app_id.eq_ignore_ascii_case(&o))
}

/// The state for the active window; the same value in
/// `zcosmic_toplevel_handle_v1` and `zwlr_foreign_toplevel_handle_v1`.
const STATE_ACTIVATED: u32 = 2;

/// Whether a window's state list (native-endian u32s) has "activated".
fn is_activated(states: &[u8]) -> bool {
    states
        .as_chunks::<4>()
        .0
        .iter()
        .any(|&c| u32::from_ne_bytes(c) == STATE_ACTIVATED)
}

/// Whether copies marked private are read at all. When off, their text is
/// never read into this process.
pub fn set_read_private(on: bool) {
    READ_PRIVATE.store(on, Ordering::Relaxed);
}

/// How other threads reach the clipboard thread.
struct Link {
    commands: mpsc::Sender<Command>,
    /// A byte written here wakes the thread from `poll`.
    wake: PipeWriter,
}

static LINK: OnceLock<Link> = OnceLock::new();

enum Command {
    SetText(Vec<u8>, mpsc::Sender<Result<()>>),
}

/// Starts the clipboard thread. Call once.
pub fn start_watcher(on_copy: impl Fn(Captured) + Send + Sync + 'static) -> Result<()> {
    let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
    thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || {
            let started = Session::connect().and_then(|session| {
                let (wake_rx, wake_tx) = std::io::pipe()?;
                let (tx, rx) = mpsc::channel();
                LINK.set(Link {
                    commands: tx,
                    wake: wake_tx,
                })
                .map_err(|_| Error::Clipboard("watcher already started".into()))?;
                Ok((session, rx, wake_rx))
            });
            let (mut session, commands, wake) = match started {
                Ok(s) => {
                    let _ = ready_tx.send(Ok(()));
                    s
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            if let Err(e) = session.run(&commands, &wake, &on_copy) {
                eprintln!("tucktray: the clipboard watcher stopped: {e}");
            }
        })?;
    ready_rx
        .recv()
        .unwrap_or_else(|_| Err(Error::Clipboard("watcher thread died".into())))
}

/// Puts `text` on the clipboard. The clipboard thread serves it to other
/// apps until something else is copied.
pub fn set_clipboard_text(text: &str) -> Result<()> {
    let link = LINK
        .get()
        .ok_or_else(|| Error::Clipboard("the clipboard is not connected".into()))?;
    let (tx, rx) = mpsc::channel();
    link.commands
        .send(Command::SetText(text.as_bytes().to_vec(), tx))
        .map_err(|_| Error::Clipboard("the clipboard thread stopped".into()))?;
    (&link.wake).write_all(&[1])?;
    rx.recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| Err(Error::Clipboard("the clipboard did not respond".into())))
}

fn wl_error(what: &str) -> impl FnOnce(&dyn std::fmt::Display) -> Error + '_ {
    move |e| Error::Clipboard(format!("{what}: {e}"))
}

// ---------------------------------------------------------------------------
// Protocol wrappers: one variant per protocol family.

enum Manager {
    Ext(ExtDataControlManagerV1),
    Wlr(ZwlrDataControlManagerV1),
}

enum Device {
    Ext(ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlDeviceV1),
}

enum Offer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl Manager {
    fn bind(globals: &GlobalList, qh: &QueueHandle<State>) -> Result<Self> {
        if let Ok(m) = globals.bind(qh, 1..=1, ()) {
            return Ok(Manager::Ext(m));
        }
        globals.bind(qh, 1..=2, ()).map(Manager::Wlr).map_err(|_| {
            Error::Clipboard(
                "this desktop does not let apps watch the clipboard (it offers neither \
                 ext-data-control nor wlr-data-control; GNOME is one such desktop)"
                    .into(),
            )
        })
    }

    fn get_device(&self, seat: &WlSeat, qh: &QueueHandle<State>) -> Device {
        match self {
            Manager::Ext(m) => Device::Ext(m.get_data_device(seat, qh, ())),
            Manager::Wlr(m) => Device::Wlr(m.get_data_device(seat, qh, ())),
        }
    }

    fn create_source(&self, qh: &QueueHandle<State>, served: Arc<Served>) -> Source {
        match self {
            Manager::Ext(m) => Source::Ext(m.create_data_source(qh, served)),
            Manager::Wlr(m) => Source::Wlr(m.create_data_source(qh, served)),
        }
    }
}

impl Device {
    fn set_selection(&self, source: &Source) {
        match (self, source) {
            (Device::Ext(d), Source::Ext(s)) => d.set_selection(Some(s)),
            (Device::Wlr(d), Source::Wlr(s)) => d.set_selection(Some(s)),
            _ => unreachable!("device and source come from the same manager"),
        }
    }

    fn destroy(&self) {
        match self {
            Device::Ext(d) => d.destroy(),
            Device::Wlr(d) => d.destroy(),
        }
    }
}

impl Offer {
    fn receive(&self, mime: &str, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Offer::Ext(o) => o.receive(mime.to_owned(), fd),
            Offer::Wlr(o) => o.receive(mime.to_owned(), fd),
        }
    }

    fn destroy(&self) {
        match self {
            Offer::Ext(o) => o.destroy(),
            Offer::Wlr(o) => o.destroy(),
        }
    }
}

impl Source {
    fn offer(&self, mime: &str) {
        match self {
            Source::Ext(s) => s.offer(mime.to_owned()),
            Source::Wlr(s) => s.offer(mime.to_owned()),
        }
    }
}

// ---------------------------------------------------------------------------
// What Tucktray puts on the clipboard.

/// The data behind one of our clipboard sources. Wiped when the source is
/// replaced and the last writer has finished.
struct Served {
    text: Vec<u8>,
}

impl Served {
    /// Types we announce, in order of preference for the receiving app.
    const MIMES: [&str; 7] = [
        "text/plain;charset=utf-8",
        "text/plain",
        "UTF8_STRING",
        "TEXT",
        "STRING",
        OWN_MIME,
        PASSWORD_HINT,
    ];

    fn bytes_for(&self, mime: &str) -> Option<&[u8]> {
        match mime {
            OWN_MIME => Some(b"1"),
            PASSWORD_HINT => Some(b"secret"),
            m if Self::MIMES.contains(&m) => Some(&self.text),
            _ => None,
        }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        // Best effort: don't leave a plaintext copy in our own heap.
        self.text.iter_mut().for_each(|b| *b = 0);
    }
}

/// Writes our data to a requesting app on its own thread, so a slow reader
/// never blocks the clipboard thread. Dropping `fd` unanswered tells the
/// reader there is nothing for that type.
fn serve(served: &Arc<Served>, mime: String, fd: OwnedFd) {
    if served.bytes_for(&mime).is_none() {
        return;
    }
    let served = Arc::clone(served);
    let _ = thread::Builder::new()
        .name("clipboard-serve".into())
        .spawn(move || {
            if let Some(bytes) = served.bytes_for(&mime) {
                // A reader that hangs up early is not our problem.
                let _ = std::fs::File::from(fd).write_all(bytes);
            }
        });
}

// ---------------------------------------------------------------------------
// Reading a copy.

/// Picks the text type to read, or `None` if the copy should be skipped:
/// it is ours, holds no text, or is marked private while private copies are
/// not read. Returns the type and whether the copy is marked private.
fn plan_read(mimes: &[String], read_private: bool) -> Option<(&str, bool)> {
    if mimes.iter().any(|m| m == OWN_MIME) {
        return None;
    }
    let mime = TEXT_MIMES
        .iter()
        .find_map(|want| mimes.iter().find(|m| m.eq_ignore_ascii_case(want)))?;
    let marked_private = mimes.iter().any(|m| m == PASSWORD_HINT);
    if marked_private && !read_private {
        return None;
    }
    Some((mime, marked_private))
}

/// Reads a pipe to the end. `None` if it is longer than `limit` or does not
/// finish within `timeout`.
fn read_all(mut reader: PipeReader, limit: usize, timeout: Duration) -> Option<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let left = Timespec::try_from(left).ok()?;
        match poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&left)) {
            Ok(0) => return None,
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(_) => return None,
        }
        // poll said readable, so this returns without blocking.
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        if n == 0 {
            buf.fill(0);
            return Some(out);
        }
        if out.len() + n > limit {
            return None;
        }
        out.extend_from_slice(&buf[..n]);
    }
}

fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

// ---------------------------------------------------------------------------
// The clipboard thread.

#[derive(Default)]
struct State {
    /// Offers announced by the compositor, with the types each one has.
    offers: HashMap<ObjectId, (Offer, Vec<String>)>,
    /// The newest clipboard selection, waiting to be read.
    pending: Option<(Offer, Vec<String>)>,
    /// False until the selection that existed at start has gone by: like on
    /// Windows, only copies made while Tucktray runs are recorded.
    ready: bool,
    device: Option<Device>,
    /// Open windows by the id of their `ext_foreign_toplevel_handle_v1` or
    /// `zwlr_foreign_toplevel_handle_v1`.
    windows: HashMap<ObjectId, Window>,
    /// Present when the compositor reports window state (COSMIC).
    cosmic_info: Option<ZcosmicToplevelInfoV1>,
}

#[derive(Default)]
struct Window {
    app_id: String,
    activated: bool,
}

impl State {
    fn on_window_changed(&mut self, id: &ObjectId) {
        if let Some(w) = self.windows.get(id)
            && w.activated
            && !w.app_id.is_empty()
            && !is_own_app(&w.app_id)
        {
            *ACTIVE_APP.lock().unwrap() = Some(w.app_id.clone());
        }
    }

    fn on_new_offer(&mut self, offer: Offer, id: ObjectId) {
        self.offers.insert(id, (offer, Vec::new()));
    }

    fn on_mime(&mut self, id: &ObjectId, mime: String) {
        if let Some((_, mimes)) = self.offers.get_mut(id)
            && mimes.len() < MAX_MIMES
        {
            mimes.push(mime);
        }
    }

    fn on_selection(&mut self, id: Option<ObjectId>) {
        let Some(entry) = id.and_then(|id| self.offers.remove(&id)) else {
            return; // the clipboard was emptied
        };
        if !self.ready {
            entry.0.destroy();
            return;
        }
        if let Some((older, _)) = self.pending.replace(entry) {
            older.destroy();
        }
    }

    fn on_primary_selection(&mut self, id: Option<ObjectId>) {
        if let Some((offer, _)) = id.and_then(|id| self.offers.remove(&id)) {
            offer.destroy();
        }
    }

    fn on_finished(&mut self) {
        if let Some(device) = self.device.take() {
            device.destroy();
        }
        eprintln!("tucktray: the clipboard device went away (seat removed)");
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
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
        _: <WlSeat as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_list::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let ext_list::Event::Toplevel { toplevel } = event {
            state.windows.insert(toplevel.id(), Window::default());
            if let Some(info) = &state.cosmic_info {
                // The COSMIC handle reports the window's state (activated).
                info.get_cosmic_toplevel(&toplevel, qh, toplevel.id());
            }
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_list::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_handle::Event::AppId { app_id } => {
                if let Some(w) = state.windows.get_mut(&handle.id()) {
                    w.app_id = app_id;
                }
            }
            ext_handle::Event::Done => state.on_window_changed(&handle.id()),
            ext_handle::Event::Closed => {
                state.windows.remove(&handle.id());
                handle.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZcosmicToplevelInfoV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ZcosmicToplevelInfoV1,
        _: cosmic_info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }

    // Only sent below version 2, which is never bound; declared because the
    // event creates an object.
    event_created_child!(State, ZcosmicToplevelInfoV1, [
        cosmic_info::EVT_TOPLEVEL_OPCODE => (ZcosmicToplevelHandleV1, ObjectId::null()),
    ]);
}

/// User data: the id of the `ext_foreign_toplevel_handle_v1` it describes.
impl Dispatch<ZcosmicToplevelHandleV1, ObjectId> for State {
    fn event(
        state: &mut Self,
        _: &ZcosmicToplevelHandleV1,
        event: cosmic_handle::Event,
        window: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let cosmic_handle::Event::State { state: raw } = event {
            let activated = is_activated(&raw);
            if let Some(w) = state.windows.get_mut(window) {
                w.activated = activated;
            }
            state.on_window_changed(window);
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: wlr_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wlr_list::Event::Toplevel { toplevel } = event {
            state.windows.insert(toplevel.id(), Window::default());
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        wlr_list::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: wlr_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = handle.id();
        match event {
            wlr_handle::Event::AppId { app_id } => {
                if let Some(w) = state.windows.get_mut(&id) {
                    w.app_id = app_id;
                }
            }
            wlr_handle::Event::State { state: raw } => {
                if let Some(w) = state.windows.get_mut(&id) {
                    w.activated = is_activated(&raw);
                }
            }
            wlr_handle::Event::Done => state.on_window_changed(&id),
            wlr_handle::Event::Closed => {
                state.windows.remove(&id);
                handle.destroy();
            }
            _ => {}
        }
    }
}

/// The two protocol families have identical events; this writes the
/// `Dispatch` impls for one of them.
macro_rules! data_control_dispatch {
    ($variant:ident, $manager:ty, $device:ident :: $Device:ty, $offer:ident :: $Offer:ty, $source:ident :: $Source:ty) => {
        impl Dispatch<$manager, ()> for State {
            fn event(
                _: &mut Self,
                _: &$manager,
                _: <$manager as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<$Device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$Device,
                event: $device::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $device::Event::DataOffer { id } => {
                        let key = id.id();
                        state.on_new_offer(Offer::$variant(id), key);
                    }
                    $device::Event::Selection { id } => state.on_selection(id.map(|o| o.id())),
                    $device::Event::PrimarySelection { id } => {
                        state.on_primary_selection(id.map(|o| o.id()))
                    }
                    $device::Event::Finished => state.on_finished(),
                    _ => {}
                }
            }

            event_created_child!(State, $Device, [
                $device::EVT_DATA_OFFER_OPCODE => ($Offer, ()),
            ]);
        }

        impl Dispatch<$Offer, ()> for State {
            fn event(
                state: &mut Self,
                offer: &$Offer,
                event: $offer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $offer::Event::Offer { mime_type } = event {
                    state.on_mime(&offer.id(), mime_type);
                }
            }
        }

        impl Dispatch<$Source, Arc<Served>> for State {
            fn event(
                _: &mut Self,
                source: &$Source,
                event: $source::Event,
                served: &Arc<Served>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $source::Event::Send { mime_type, fd } => serve(served, mime_type, fd),
                    // Something else was copied; the data is wiped once the
                    // last writer is done with it.
                    $source::Event::Cancelled => source.destroy(),
                    _ => {}
                }
            }
        }
    };
}

data_control_dispatch!(
    Ext,
    ExtDataControlManagerV1,
    ext_device::ExtDataControlDeviceV1,
    ext_offer::ExtDataControlOfferV1,
    ext_source::ExtDataControlSourceV1
);
data_control_dispatch!(
    Wlr,
    ZwlrDataControlManagerV1,
    wlr_device::ZwlrDataControlDeviceV1,
    wlr_offer::ZwlrDataControlOfferV1,
    wlr_source::ZwlrDataControlSourceV1
);

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    manager: Manager,
    state: State,
}

impl Session {
    fn connect() -> Result<Self> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(Error::Clipboard(
                "Tucktray needs a Wayland session; X11 is not supported yet".into(),
            ));
        }
        let conn = Connection::connect_to_env()
            .map_err(|e| wl_error("cannot connect to the Wayland display")(&e))?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)
            .map_err(|e| wl_error("cannot list Wayland globals")(&e))?;
        let qh = queue.handle();
        let seat: WlSeat = globals
            .bind(&qh, 1..=1, ())
            .map_err(|e| wl_error("no Wayland seat")(&e))?;
        let manager = Manager::bind(&globals, &qh)?;
        let mut state = State {
            device: Some(manager.get_device(&seat, &qh)),
            ..State::default()
        };
        // Active-window tracking. On COSMIC it needs COSMIC's state events
        // (version 2 adds get_cosmic_toplevel). Bound first, so it is there
        // when the window list starts arriving.
        state.cosmic_info = globals.bind(&qh, 2..=3, ()).ok();
        if state.cosmic_info.is_some() {
            let list: Option<ExtForeignToplevelListV1> = globals.bind(&qh, 1..=1, ()).ok();
            TRACKS_ACTIVE_APP.store(list.is_some(), Ordering::Relaxed);
        } else {
            let list: Option<ZwlrForeignToplevelManagerV1> = globals.bind(&qh, 1..=3, ()).ok();
            TRACKS_ACTIVE_APP.store(list.is_some(), Ordering::Relaxed);
        }
        // The compositor answers with the current selection; skip it.
        queue
            .roundtrip(&mut state)
            .map_err(|e| wl_error("Wayland roundtrip failed")(&e))?;
        state.ready = true;
        Ok(Self {
            conn,
            queue,
            qh,
            manager,
            state,
        })
    }

    fn run(
        &mut self,
        commands: &mpsc::Receiver<Command>,
        wake: &PipeReader,
        on_copy: &dyn Fn(Captured),
    ) -> Result<()> {
        let mut drain = [0u8; 64];
        loop {
            self.queue
                .dispatch_pending(&mut self.state)
                .map_err(|e| wl_error("Wayland dispatch failed")(&e))?;
            if let Some((offer, mimes)) = self.state.pending.take() {
                let captured = self.read_capture(&offer, &mimes);
                offer.destroy();
                if let Some(c) = captured {
                    on_copy(c);
                }
            }
            while let Ok(Command::SetText(text, reply)) = commands.try_recv() {
                let _ = reply.send(self.set_text(text));
            }
            self.queue
                .flush()
                .map_err(|e| wl_error("Wayland flush failed")(&e))?;

            // Events may already be queued; dispatch them before sleeping.
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let (wayland_ready, wake_ready) = {
                let fd = guard.connection_fd();
                let mut fds = [
                    PollFd::new(&fd, PollFlags::IN),
                    PollFd::new(wake, PollFlags::IN),
                ];
                match poll(&mut fds, None) {
                    Ok(_) => {}
                    Err(Errno::INTR) => continue,
                    Err(e) => return Err(Error::Clipboard(format!("poll failed: {e}"))),
                }
                (!fds[0].revents().is_empty(), !fds[1].revents().is_empty())
            };
            if wayland_ready {
                match guard.read() {
                    Ok(_) => {}
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(wl_error("lost the Wayland connection")(&e)),
                }
            } else {
                drop(guard);
            }
            if wake_ready {
                // Readable, so this does not block; leftovers wake us again.
                let _ = (&*wake).read(&mut drain);
            }
        }
    }

    fn read_capture(&self, offer: &Offer, mimes: &[String]) -> Option<Captured> {
        let (mime, marked_private) = plan_read(mimes, READ_PRIVATE.load(Ordering::Relaxed))?;
        let (reader, writer) = std::io::pipe().ok()?;
        offer.receive(mime, writer.as_fd());
        self.conn.flush().ok()?;
        // The source app got its own copy of the write end; ours must close
        // or the read never sees the end.
        drop(writer);
        let bytes = read_all(reader, MAX_READ, READ_TIMEOUT)?;
        Some(Captured {
            text: decode(bytes),
            // Wayland does not say which app made a copy.
            source: None,
            marked_private,
        })
    }

    fn set_text(&mut self, text: Vec<u8>) -> Result<()> {
        let device = self
            .state
            .device
            .as_ref()
            .ok_or_else(|| Error::Clipboard("the clipboard device went away".into()))?;
        let source = self
            .manager
            .create_source(&self.qh, Arc::new(Served { text }));
        for mime in Served::MIMES {
            source.offer(mime);
        }
        device.set_selection(&source);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mimes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn prefers_utf8_text() {
        let m = mimes(&["STRING", "text/plain", "text/plain;charset=utf-8"]);
        assert_eq!(
            plan_read(&m, false),
            Some(("text/plain;charset=utf-8", false))
        );
        let m = mimes(&["text/html", "TEXT"]);
        assert_eq!(plan_read(&m, false), Some(("TEXT", false)));
    }

    #[test]
    fn skips_own_and_non_text_copies() {
        assert_eq!(plan_read(&mimes(&["text/plain", OWN_MIME]), true), None);
        assert_eq!(plan_read(&mimes(&["image/png"]), true), None);
    }

    #[test]
    fn private_copies_are_read_only_when_allowed() {
        let m = mimes(&["text/plain", PASSWORD_HINT]);
        assert_eq!(plan_read(&m, false), None);
        assert_eq!(plan_read(&m, true), Some(("text/plain", true)));
    }

    #[test]
    fn serves_text_and_markers() {
        let s = Served {
            text: b"hello".to_vec(),
        };
        assert_eq!(s.bytes_for("UTF8_STRING"), Some(&b"hello"[..]));
        assert_eq!(s.bytes_for(OWN_MIME), Some(&b"1"[..]));
        assert_eq!(s.bytes_for(PASSWORD_HINT), Some(&b"secret"[..]));
        assert_eq!(s.bytes_for("image/png"), None);
    }

    fn piped(data: Vec<u8>, hold_open: Duration) -> PipeReader {
        let (reader, mut writer) = std::io::pipe().unwrap();
        thread::spawn(move || {
            writer.write_all(&data).unwrap();
            thread::sleep(hold_open);
        });
        reader
    }

    #[test]
    fn reads_to_the_end_within_limits() {
        let data = vec![b'x'; 200_000];
        let r = piped(data.clone(), Duration::ZERO);
        assert_eq!(read_all(r, MAX_READ, READ_TIMEOUT), Some(data));
        let r = piped(vec![b'x'; 1000], Duration::ZERO);
        assert_eq!(read_all(r, 999, READ_TIMEOUT), None);
    }

    #[test]
    fn gives_up_on_a_stalled_source() {
        let r = piped(b"partial".to_vec(), Duration::from_secs(2));
        assert_eq!(read_all(r, MAX_READ, Duration::from_millis(100)), None);
    }

    #[test]
    fn invalid_utf8_is_replaced() {
        assert_eq!(decode(b"caf\xe9".to_vec()), "caf\u{fffd}");
    }

    /// Talks to the real compositor and replaces the clipboard content:
    /// `cargo test -- --ignored live_clipboard_roundtrip` in a Wayland session
    /// with `wl-copy`/`wl-paste` installed.
    #[test]
    #[ignore]
    fn live_clipboard_roundtrip() {
        use std::process::Command as Cmd;

        let (tx, rx) = mpsc::channel();
        start_watcher(move |c| {
            let _ = tx.send(c.text);
        })
        .unwrap();

        // A copy made by another app is recorded.
        let marker = format!("tucktray live test {}", crate::now_ms());
        assert!(Cmd::new("wl-copy").arg(&marker).status().unwrap().success());
        let got = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(got, marker);

        // Our own copy reaches other apps and is not recorded again.
        set_clipboard_text("from tucktray ✓").unwrap();
        let out = Cmd::new("wl-paste").arg("--no-newline").output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "from tucktray ✓");
        assert!(rx.recv_timeout(Duration::from_millis(500)).is_err());
    }
}
