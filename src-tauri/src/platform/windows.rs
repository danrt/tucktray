//! Windows backend: clipboard listener, clipboard writes, paste, DPAPI.

use std::{
    ffi::c_void,
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{
            CloseHandle, GlobalFree, HANDLE, HGLOBAL, HLOCAL, HWND, LPARAM, LRESULT, LocalFree,
            WPARAM,
        },
        Security::{
            Cryptography::{
                CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
            },
            GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
        },
        System::{
            DataExchange::{
                AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
                GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
                RegisterClipboardFormatW, SetClipboardData,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::CF_UNICODETEXT,
            Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
        },
        UI::{
            Input::KeyboardAndMouse::{
                INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VIRTUAL_KEY, VK_CONTROL, VK_V,
            },
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow,
                GetMessageW, GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MB_ICONERROR,
                MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MSG, MessageBoxW,
                RegisterClassW, SetForegroundWindow, SetTimer, WINDOW_EX_STYLE, WINDOW_STYLE,
                WM_CLIPBOARDUPDATE, WM_TIMER, WNDCLASSW,
            },
        },
    },
    core::{PCWSTR, PWSTR, w},
};

mod webview;
pub use webview::prepare_webview;

use super::{Captured, WindowHandle};
use crate::{
    crypto::SecretProtector,
    error::{Error, Result},
};

type Handler = Box<dyn Fn(Captured) + Send + Sync>;
static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Whether copies marked private are read at all. When off, their text is
/// never read into this process.
static READ_PRIVATE: AtomicBool = AtomicBool::new(false);

pub fn set_read_private(on: bool) {
    READ_PRIVATE.store(on, Ordering::Relaxed);
}

/// Wait this long after a clipboard change before reading it. Apps that use
/// the OLE clipboard (e.g. .NET, Office) are still finishing their write when
/// the change is announced; opening the clipboard right away makes their copy
/// fail. Changes within the delay are merged into one read.
const SETTLE_MS: u32 = 75;
const SETTLE_TIMER: usize = 1;

struct Formats {
    /// Set on everything Tucktray writes, so the watcher skips it.
    own: u32,
    /// Standard opt-out formats used by password managers and similar apps.
    exclude_monitor: u32,
    can_include_history: u32,
    viewer_ignore: u32,
    can_upload_cloud: u32,
}

fn formats() -> &'static Formats {
    static F: OnceLock<Formats> = OnceLock::new();
    F.get_or_init(|| unsafe {
        Formats {
            own: RegisterClipboardFormatW(w!("TucktrayOwnContent")),
            exclude_monitor: RegisterClipboardFormatW(w!(
                "ExcludeClipboardContentFromMonitorProcessing"
            )),
            can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
            viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
            can_upload_cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
        }
    })
}

fn has_format(format: u32) -> bool {
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

/// Holds the clipboard open; closes it on drop. Retries because other apps
/// often hold the clipboard for a few milliseconds right after a change.
struct OpenGuard;

impl OpenGuard {
    fn open() -> Result<Self> {
        for attempt in 0..10 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(OpenGuard);
            }
            thread::sleep(Duration::from_millis(5 + attempt * 5));
        }
        Err(Error::Clipboard(
            "the clipboard is busy (held by another app)".into(),
        ))
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

/// Reads a clipboard format as raw bytes. The clipboard must be open.
fn read_bytes(format: u32) -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(format).ok()?;
        let mem = HGLOBAL(handle.0);
        let size = GlobalSize(mem);
        let ptr = GlobalLock(mem) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(mem);
        Some(bytes)
    }
}

fn read_capture() -> Option<Captured> {
    let f = formats();
    // Open first and do every check while it is open: the clipboard cannot
    // change under us then, so the opt-out markers, the owner and the text
    // all belong to the same copy (a password copied right after another
    // copy must not slip through on the earlier copy's checks).
    let _guard = OpenGuard::open().ok()?;
    if has_format(f.own) || !has_format(u32::from(CF_UNICODETEXT.0)) {
        return None;
    }
    // A CanIncludeInClipboardHistory DWORD of 0 means "do not keep this".
    let no_history = has_format(f.can_include_history)
        && read_bytes(f.can_include_history)
            .is_some_and(|b| b.len() >= 4 && u32::from_le_bytes([b[0], b[1], b[2], b[3]]) == 0);
    let marked_private = no_history || has_format(f.exclude_monitor) || has_format(f.viewer_ignore);
    if marked_private && !READ_PRIVATE.load(Ordering::Relaxed) {
        return None;
    }
    // Some apps set no owner; the foreground window is then the best guess.
    // Never attribute a copy to Tucktray itself (e.g. settings window in front).
    let source = unsafe { GetClipboardOwner() }
        .ok()
        .or_else(|| Some(unsafe { GetForegroundWindow() }))
        .filter(|h| !h.0.is_null() && !is_own_window(WindowHandle(h.0 as isize)))
        .and_then(process_name);
    let bytes = read_bytes(u32::from(CF_UNICODETEXT.0))?;
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|&u| u != 0)
        .collect();
    let text = String::from_utf16_lossy(&units);
    Some(Captured {
        text,
        source,
        marked_private,
    })
}

fn process_name(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        ok.ok()?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(['\\', '/']).next().map(str::to_owned)
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CLIPBOARDUPDATE {
        // (Re)start the settle timer; the read happens when it fires.
        unsafe { SetTimer(Some(hwnd), SETTLE_TIMER, SETTLE_MS, None) };
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == SETTLE_TIMER {
        let _ = unsafe { KillTimer(Some(hwnd), SETTLE_TIMER) };
        if let (Some(handler), Some(c)) = (HANDLER.get(), read_capture()) {
            handler(c);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Starts the clipboard listener on its own thread. Call once.
pub fn start_watcher(on_copy: impl Fn(Captured) + Send + Sync + 'static) -> Result<()> {
    HANDLER
        .set(Box::new(on_copy))
        .map_err(|_| Error::Clipboard("watcher already started".into()))?;
    let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
    thread::Builder::new()
        .name("clipboard-watcher".into())
        .spawn(move || unsafe {
            let setup = || -> windows::core::Result<HWND> {
                let instance = GetModuleHandleW(None)?;
                let class = w!("TucktrayWatcher");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: instance.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    PCWSTR::null(),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(instance.into()),
                    None,
                )?;
                AddClipboardFormatListener(hwnd)?;
                Ok(hwnd)
            };
            match setup() {
                Ok(_) => {
                    let _ = tx.send(Ok(()));
                }
                Err(e) => {
                    let _ = tx.send(Err(Error::Clipboard(format!(
                        "cannot listen to the clipboard: {e}"
                    ))));
                    return;
                }
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        })?;
    rx.recv()
        .unwrap_or_else(|_| Err(Error::Clipboard("watcher thread died".into())))
}

/// Allocates a movable global block holding `bytes`.
fn global_from(bytes: &[u8]) -> Result<HGLOBAL> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))
            .map_err(|e| Error::Clipboard(e.to_string()))?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return Err(Error::Clipboard("GlobalLock failed".into()));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        Ok(mem)
    }
}

fn put(format: u32, bytes: &[u8]) -> Result<()> {
    let mem = global_from(bytes)?;
    // On success the clipboard owns the memory; on failure we must free it.
    if let Err(e) = unsafe { SetClipboardData(format, Some(HANDLE(mem.0))) } {
        let _ = unsafe { GlobalFree(Some(mem)) };
        return Err(Error::Clipboard(e.to_string()));
    }
    Ok(())
}

pub fn set_clipboard_text(text: &str) -> Result<()> {
    let mut bytes: Vec<u8> = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    let _guard = OpenGuard::open()?;
    unsafe { EmptyClipboard() }.map_err(|e| Error::Clipboard(e.to_string()))?;
    put(u32::from(CF_UNICODETEXT.0), &bytes)?;
    let f = formats();
    put(f.own, &[1])?;
    // Keep what Tucktray puts back (possibly edited or pinned secrets) out of
    // Windows' own clipboard history and cloud clipboard.
    put(f.can_include_history, &0u32.to_le_bytes())?;
    put(f.can_upload_cloud, &0u32.to_le_bytes())?;
    // Best effort: don't leave a plaintext copy in our own heap.
    bytes.iter_mut().for_each(|b| *b = 0);
    Ok(())
}

pub fn init(data_dir: &std::path::Path) {
    webview::set_data_dir(data_dir.to_path_buf());
}

pub fn knows_copy_source() -> bool {
    true
}

/// Windows terminals take Ctrl+V, so the paste keys never change.
pub fn paste_keys_per_app() -> bool {
    false
}

pub fn set_terminal_apps(_apps: &[String]) {}

/// The popup is an ordinary window on Windows.
pub fn prepare_popup(_popup: &tauri::WebviewWindow) {}

pub fn set_popup_size(popup: &tauri::WebviewWindow, size: tauri::LogicalSize<f64>) {
    let _ = popup.set_size(size);
}

/// A blocking error box, for failures that stop Tucktray from starting.
pub fn show_fatal_error(message: &str) {
    let text = windows::core::HSTRING::from(format!("Tucktray cannot start.\n\n{message}"));
    unsafe { MessageBoxW(None, &text, w!("Tucktray"), MB_OK | MB_ICONERROR) };
}

/// A warning box, for failures the user should know about but that don't
/// stop Tucktray (a paste that couldn't be sent). Blocks the calling thread
/// until dismissed, so call it from a worker thread.
pub fn notify_error(summary: &str, body: &str) {
    let text = windows::core::HSTRING::from(format!("{summary}\n\n{body}"));
    unsafe {
        MessageBoxW(
            None,
            &text,
            w!("Tucktray"),
            MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
}

/// Whether the process is elevated (run as administrator). A token we may
/// not even read belongs to a process above ours, which counts as elevated.
fn process_elevated(process: HANDLE) -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elevation.TokenIsElevated != 0
    }
}

/// Windows silently drops keystrokes sent to an elevated app from a
/// non-elevated one (UIPI), so this has to be checked before pasting.
fn input_blocked(hwnd: HWND) -> bool {
    unsafe {
        if process_elevated(GetCurrentProcess()) {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(process) => {
                let elevated = process_elevated(process);
                let _ = CloseHandle(process);
                elevated
            }
            Err(_) => true,
        }
    }
}

pub fn can_place_windows() -> bool {
    true
}

pub fn app_shortcuts_work() -> bool {
    true
}

pub fn foreground_window() -> Option<WindowHandle> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.0.is_null()).then_some(WindowHandle(hwnd.0 as isize))
}

pub fn is_own_window(w: WindowHandle) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(HWND(w.0 as *mut c_void), Some(&mut pid)) };
    pid == unsafe { GetCurrentProcessId() }
}

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Focuses `target` and sends Ctrl+V to it.
pub fn paste_into(target: WindowHandle) -> Result<()> {
    let hwnd = HWND(target.0 as *mut c_void);
    if input_blocked(hwnd) {
        return Err(Error::Clipboard(
            "Windows doesn't let Tucktray type into apps running as administrator".into(),
        ));
    }
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        // Give the target a moment to become active and process focus messages.
        for _ in 0..20 {
            if GetForegroundWindow() == hwnd {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        if GetForegroundWindow() != hwnd {
            return Err(Error::Clipboard(
                "could not focus the previous window".into(),
            ));
        }
        thread::sleep(Duration::from_millis(30));
        // Check again right before typing: focus may have moved meanwhile
        // (a dialog, a toast, the user clicking), and Ctrl+V must not land
        // in some other window.
        if GetForegroundWindow() != hwnd {
            return Err(Error::Clipboard("focus moved away; paste skipped".into()));
        }
        let inputs = [
            key(VK_CONTROL, false),
            key(VK_V, false),
            key(VK_V, true),
            key(VK_CONTROL, true),
        ];
        let sent = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if sent as usize != inputs.len() {
            return Err(Error::Clipboard("the paste keystroke was blocked".into()));
        }
    }
    Ok(())
}

/// Reads a string or number under the Windows version key.
fn version_value(name: PCWSTR, dword: bool) -> Option<String> {
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    unsafe {
        if dword {
            let mut value = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                name,
                RRF_RT_REG_DWORD,
                None,
                Some((&mut value as *mut u32).cast()),
                Some(&mut size),
            )
            .ok()
            .ok()?;
            Some(value.to_string())
        } else {
            let mut buf = [0u16; 64];
            let mut size = std::mem::size_of_val(&buf) as u32;
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                name,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .ok()
            .ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }
}

/// For the log, e.g. `Windows build 26100.2605 (24H2)`.
pub fn os_version() -> String {
    let build = version_value(w!("CurrentBuild"), false).unwrap_or_else(|| "?".into());
    let mut out = format!("Windows build {build}");
    if let Some(ubr) = version_value(w!("UBR"), true) {
        out += &format!(".{ubr}");
    }
    if let Some(release) = version_value(w!("DisplayVersion"), false) {
        out += &format!(" ({release})");
    }
    out
}

/// Shows a folder in File Explorer.
pub fn open_folder(dir: &std::path::Path) -> Result<()> {
    // By full path, so a stray explorer.exe elsewhere on PATH isn't run.
    let explorer = std::env::var_os("SystemRoot")
        .map(|root| std::path::PathBuf::from(root).join("explorer.exe"))
        .unwrap_or_else(|| "explorer.exe".into());
    std::process::Command::new(explorer).arg(dir).spawn()?;
    Ok(())
}

/// DPAPI: secrets are bound to the current Windows user account.
pub struct Dpapi;

pub fn protector() -> Box<dyn SecretProtector> {
    Box::new(Dpapi)
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    }
}

fn take_blob(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    unsafe {
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(Some(HLOCAL(out.pbData as *mut c_void)));
        v
    }
}

/// Domain separation for the DPAPI blob. This is not a secret (it ships in
/// the binary): the protection comes from DPAPI binding the key to the
/// Windows user account.
const ENTROPY: &[u8] = b"tucktray/v1/history-key";

impl SecretProtector for Dpapi {
    fn protect(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let input = blob(plain);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input,
                w!("Tucktray history key"),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| Error::Crypto(format!("DPAPI protect failed: {e}")))?;
        Ok(take_blob(out))
    }

    fn unprotect(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        let input = blob(sealed);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| Error::Crypto(format!("DPAPI unprotect failed: {e}")))?;
        Ok(take_blob(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip() {
        let sealed = Dpapi.protect(b"key material").unwrap();
        assert_ne!(sealed, b"key material");
        assert_eq!(Dpapi.unprotect(&sealed).unwrap(), b"key material");
    }
}
