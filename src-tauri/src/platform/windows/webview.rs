//! The WebView2 environment shared by Tucktray's windows (Windows only).
//!
//! Tauri would create one with default options, which let WebView2 upload
//! crash dumps to Microsoft when the OS allows it. A dump of the popup's
//! renderer can hold copied text, so Tucktray creates the environment itself
//! with custom crash reporting on: dumps then stay in the local data folder
//! (`EBWebView\Crashpad\reports`), and Tucktray deletes them at startup.

use std::{cell::OnceCell, path::PathBuf, sync::OnceLock, sync::mpsc};

use webview2_com::{
    CoreWebView2EnvironmentOptions, CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Environment,
        ICoreWebView2EnvironmentOptions,
    },
};
use windows_core_wv2::{HRESULT, HSTRING, PCWSTR};

/// The arguments wry passes when it creates the environment itself.
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

thread_local! {
    // COM objects stay on the thread that made them: the main thread.
    static ENVIRONMENT: OnceCell<Option<ICoreWebView2Environment>> = const { OnceCell::new() };
}

/// Where WebView2 keeps its profile: `EBWebView` inside Tucktray's data folder.
pub fn set_data_dir(dir: PathBuf) {
    let _ = DATA_DIR.set(dir);
}

/// Gives a window the shared environment. Call on the main thread. If the
/// environment can't be created, the window gets Tauri's default one.
pub fn prepare_webview<'a>(
    builder: tauri::WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle>,
) -> tauri::WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle> {
    let env = ENVIRONMENT.with(|cell| {
        cell.get_or_init(|| match create() {
            Ok(env) => Some(env),
            Err(e) => {
                eprintln!("tucktray: cannot create the WebView2 environment: {e}");
                None
            }
        })
        .clone()
    });
    match env {
        Some(env) => builder.with_environment(env),
        None => builder,
    }
}

fn create() -> Result<ICoreWebView2Environment, String> {
    let dir = DATA_DIR.get().ok_or("data folder not set")?;
    // Dumps from earlier crashes may hold copied text in the clear.
    let _ = std::fs::remove_dir_all(dir.join("EBWebView").join("Crashpad").join("reports"));

    // Setup runs before the first window initialises COM on this thread.
    // Apartment-threaded, as the windows themselves need; a second call is a
    // harmless no-op.
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
    }
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        options.set_additional_browser_arguments(BROWSER_ARGS.to_owned());
        options.set_is_custom_crash_reporting_enabled(true);
    }
    let options = ICoreWebView2EnvironmentOptions::from(options);
    let (tx, rx) = mpsc::channel();
    let handler =
        CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, env| {
            let result = code.and_then(|()| {
                env.ok_or_else(|| {
                    windows_core_wv2::Error::from_hresult(HRESULT(0x8000_4003u32 as i32))
                })
            });
            let _ = tx.send(result);
            Ok(())
        }));
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(dir.as_path()),
            &options,
            &handler,
        )
    }
    .map_err(|e| e.to_string())?;
    webview2_com::wait_with_pump(rx)
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}
