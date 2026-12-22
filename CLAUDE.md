# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Tucktray is a private clipboard-history tray app: Tauri 2 (Rust, edition 2024) backend in `src-tauri/`, SvelteKit + Svelte 5 + TypeScript frontend in `src/`. Windows is the shipped platform; a Linux port (Wayland only) is in progress. The crate builds and tests on both, and other targets hit a `compile_error!` in `src-tauri/src/platform/mod.rs`. Windows-only code can't be checked from Linux (`--target x86_64-pc-windows-msvc` fails building `ring` without MSVC), so CI's Windows job is the check for it.

Linux build deps: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev`.

## Commands

```sh
npm install
npm run tauri dev            # run the app with hot reload
npm run check                # svelte-check / TypeScript
npm run build                # build the frontend into build/ (the Rust crate embeds it, so build it before cargo in a clean tree)
npm run tauri build          # MSI + NSIS installers in src-tauri/target/release/bundle

cd src-tauri
cargo test                   # all Rust unit tests
cargo test history::         # one module's tests
cargo test <test_name>       # a single test by name
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test -- --ignored live_clipboard_roundtrip   # Linux: real compositor via wl-copy/wl-paste; overwrites the clipboard
cargo bench --features bench   # history load/search/write benchmarks; results and targets in docs/nfr.md
```

CI (`.github/workflows/ci.yml`, on windows-latest and ubuntu-24.04) runs exactly: `npm ci`, `npm run check`, `npm run build`, `cargo fmt --check`, clippy with `-D warnings`, `cargo test --locked`. Keep all of these clean.

`TUCKTRAY_DATA_DIR=<dir>` points the app at a separate data folder (useful for manual testing without touching the real history). On Unix the data folder is forced to `0700`.

## Releases and commits

Commits follow Conventional Commits; `cliff.toml` (git-cliff) turns `feat`/`fix`/`perf`/`refactor`/`docs` into release notes and skips `style`/`test`/`chore`/`ci`/`build`. Releasing = push a tag `vX.Y.Z` that matches `version` in `src-tauri/tauri.conf.json` (the release workflow fails otherwise). Keep the version in `Cargo.toml`/`package.json` in step. The README's "Releasing" section has the full steps.

The release workflow has three jobs:
1. `prepare` checks the tag and creates one draft release in this repo. (Versions up to 0.3.1 update from `danrt/tucktray-releases`; see the README's "Releasing" section.)
2. `build` runs on Windows and on ubuntu-22.04 and uploads into that draft by `releaseId`. It produces MSI and NSIS installers, plus deb, rpm and AppImage packages, each with a `.sig`.
3. `latest-json` writes the updater manifest from the uploaded `.sig` files and then deletes them from the draft (people mistook them for installers), with keys `windows-x86_64[-nsis|-msi]` and `linux-x86_64[-appimage|-deb|-rpm]`.

Builds don't upload `latest.json` themselves, so the parallel builds can't race on it. The updater picks its entry by the bundle type stamped into the binary, and installs deb/rpm updates with `pkexec`. Linux bundle settings live in `src-tauri/tauri.linux.conf.json`, which Tauri merges over `tauri.conf.json` on Linux. `npm run tauri build -- --no-sign` builds locally without the signing key.

## Architecture

**Data flow for a copy:** `platform::start_watcher` (Windows: hidden message-only window on its own thread with `AddClipboardFormatListener`) → `lib.rs::on_copy` → checks `paused` and `CaptureFilter::rejects` (ignored apps, regex patterns, size limit, private-marked copies) → `History::capture` → `enforce_retention` → emits `history-changed` to the UI.

**Layers (`src-tauri/src/`):**
- `crypto.rs` — `Vault`: XChaCha20-Poly1305 for payloads plus a keyed BLAKE3 fingerprint for dedup. 64 bytes of key material in `key.bin`, wrapped by a `SecretProtector` (DPAPI in production, `NoopProtector` in tests).
- `store.rs` — SQLite (`rusqlite`, bundled). Only id, fingerprint, pinned flag and timestamps are in the clear; text and source app are a sealed JSON payload. WAL + `secure_delete`; deletes/edits must also scrub the WAL. Never add a plaintext column or index.
- Private copies (marked by the copying app, recorded only if the user opts in) carry a `private` flag inside the sealed payload, not in a column. `History` never lets a search query match them, and `ItemView` sends no preview or length for them. A thread in `lib.rs` (`start_private_expiry`, parked until the next deadline, woken by `wake_private_expiry`) deletes unpinned ones `private_keep_minutes` after their last use; `toggle_popup` also expires them before showing the popup.
- `history.rs` — everything is decrypted once at startup into an in-memory `Vec<Row>` (most-recently-used first) with a precomputed lowercase/whitespace-collapsed search key. Search never touches disk. Every mutation goes through `History`, which keeps memory and `Store` in sync. Produces `ItemView` (truncated preview, camelCase-serialized) for the UI.
- `settings.rs` — `Settings` (serde camelCase, `#[serde(default)]`, persisted as `settings.json`) and the compiled `CaptureFilter`.
- `platform/` — OS abstraction as free functions (`start_watcher`, `set_clipboard_text`, `foreground_window`, `paste_into`, `is_own_window`, `protector`, `set_read_private`), documented in `platform/mod.rs`; `windows.rs` and `linux.rs` each provide the full set. Text Tucktray writes is tagged so its own watcher skips it: on Windows with the private `TucktrayOwnContent` format, plus the opt-out formats that keep it out of Win+V and the cloud clipboard; on Linux with `application/x-tucktray-own`, plus `x-kde-passwordManagerHint: secret`, which other clipboard managers honour.
- `platform/linux/wayland.rs` — one thread owns the Wayland connection and uses data-control (`ext-data-control-v1`, falling back to `zwlr-data-control`; one macro writes the `Dispatch` impls for both) to watch the clipboard and to serve what Tucktray copies. Other threads reach it via a command channel plus a wake pipe. GNOME has neither protocol. Wayland gives no source app, so `source` is `None` and ignored-apps filtering does nothing there. Where COSMIC's toplevel-info protocol exists (bindings generated by `cosmic_toplevel.rs` from the vendored `src-tauri/protocols/` XML, because the `cosmic-protocols` crate is GPL), the thread also tracks the active app's id, ignoring Tucktray's own windows. On Sway, Hyprland and similar it uses `wlr-foreign-toplevel-management` for that instead.
- `platform/linux/keyring.rs` — the Linux counterpart of DPAPI. A random wrapping key is stored in the Secret Service keyring (`oo7`; items with attribute `application=dev.tucktray.app`), and `key.bin` holds the history key material sealed with it. With no keyring the app refuses to start; it never falls back to an unprotected key file. `cargo test -- --ignored live_keyring_roundtrip` exercises the real keyring using a throwaway entry.
- `platform/linux/paste.rs` — Wayland paste: the compositor refocuses the previous window when the popup hides (so `foreground_window()` returns a placeholder handle), then Ctrl+V (modifiers sent by keycode, since a keysym Ctrl isn't held on COSMIC's portal; V by keysym) (Ctrl+Shift+V when `terminal.rs` judges the active app at popup-open a terminal: a user list in settings, the desktop file's `TerminalEmulator` category, or the app id's name) is sent through the RemoteDesktop portal (`ashpd`), by keysym with a keycode fallback. The one-time consent is kept as a restore token in `paste-permission.token` in the data folder; one portal session stays open while the app runs. If the user declines, the app doesn't ask again until it restarts.
- `platform/linux/virtual_keyboard.rs` — paste for desktops with no RemoteDesktop portal (Sway, Hyprland), through `zwp_virtual_keyboard_v1`. Used only when the portal is absent, never when it exists but declined or failed. Its small keymap must define Alt, Super and Num Lock, or GTK apps ignore the shortcut.
- `platform/linux/layer_shell.rs` — `prepare_popup` makes the popup a wlr-layer-shell overlay (no dock/Alt+Tab entry, centered, exclusive keyboard) through libgtk-layer-shell loaded at runtime with `libloading`. Without the library (a deb/rpm "recommends", not a dependency) the popup stays a normal window. Must run before the popup is first shown. `set_popup_size` must also set the GTK size request: without it Sway never shows a layer surface that holds a web view (COSMIC does, so check on both).
- `updates.rs` — signed auto-updates via `tauri-plugin-updater` from this repo's GitHub releases; offered, never installed silently. On Windows the installer restarts Tucktray; on Linux the package is installed while it runs, so `install` quits the app and the `RunEvent::Exit` handler starts the new binary (releasing the single-instance lock first, or the new process would forward to the old one and quit).
- `logging.rs` — the `log` crate's logger, writing `logs/tucktray.log` in the data folder (1 MB, then one `tucktray.old.log`), plus a panic hook. Use `log::error!/warn!/info!/debug!`, never `eprintln!`: release builds on Windows have no console. Debug lines are off until the user turns on "Detailed logging" (lasts until restart); other crates are kept from warnings up. **Never log clipboard text or previews, search queries, edits, ignore patterns, window titles or keys, at any level, nor error messages that can quote them** (serde_json's do: log only the line and column). App names only at debug level. Log ids, lengths, counts, timings and reasons instead.
- `lib.rs` — `AppState` (Mutex-wrapped history/settings/filter, etc.), tray menu, global shortcut, popup placement/sizing, `setup()` (data dir resolution incl. one-time roaming→local migration, key/db load), and the `invoke_handler` list. `write_atomic` is the helper for files that must not be left half-written.
- `commands.rs` — `#[tauri::command]` functions called by the UI.

**Frontend:** both windows (`popup`, declared in `tauri.conf.json`, hidden until the shortcut; `settings`, created on demand) load the same page; `src/routes/+page.svelte` picks `Popup.svelte` or `Settings.svelte` by window label. All backend calls go through `src/lib/api.ts`, whose TS interfaces mirror the Rust camelCase-serialized structs.

**Adding a backend command** touches: the function in `commands.rs`, `generate_handler!` in `lib.rs::run`, and a wrapper + types in `src/lib/api.ts`. Tauri plugin/core permissions are deliberately minimal (`src-tauri/capabilities/default.json`) and the CSP in `tauri.conf.json` is strict; the app has no network code — don't add filesystem/shell/network plugins or loosen these without a clear need.

Closing windows must not quit the app (`RunEvent::ExitRequested` is prevented; the popup hides on blur/close). A setup failure is shown with `platform::show_fatal_error` (GTK dialog / MessageBox) before exiting, because a panic in setup would abort silently in release builds; `setup` wraps `try_setup` for this. Paste failures go to `platform::notify_error` (a desktop notification on Linux). `get_status` reports `platform` and the capability flags, which Settings uses to adapt its text and fields. `--background` (used by autostart) suppresses opening settings on launch; `--settings` opens them (used when restarting after an update installed from Settings). `--toggle` shows or hides the popup, and a second launch forwards it to the running instance through the single-instance plugin. Where `platform::can_place_windows()` is false (Wayland), popup placement and the remembered position are skipped because the compositor places windows, and Settings hides the popup-position choice. Where `platform::app_shortcuts_work()` is false (Linux/Wayland), the global-shortcut plugin isn't used: Settings shows `toggle_command()` for the user to bind in their desktop's keyboard settings.
