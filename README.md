# Tucktray

Private, fast clipboard history for Windows (Linux planned).

- Every text copy is kept, across restarts, encrypted on disk.
- Press **Ctrl+Shift+Space** (configurable) to open the history next to your mouse pointer
  (or, if you choose, where you last left it; drag it by its header or footer).
- Type to search, **Enter** to paste the item into the app you were using.
- Pin, edit and delete items from the keyboard.

## Keys in the popup

| Key | Action |
| --- | --- |
| type | search (every word must match) |
| ↑ / ↓, PgUp / PgDn | move |
| Enter | paste into the previous app (or copy only, if pasting is turned off) |
| Shift+Enter | copy only |
| Ctrl+1 … Ctrl+9 | paste one of the first nine items |
| Ctrl+P | pin / unpin |
| Ctrl+E or F2 | edit (Ctrl+Enter saves, Esc cancels) |
| Del | delete (when the cursor is at the end of the search box) |
| Ctrl+I | show or hide the full text (narrower popup when hidden) |
| Ctrl+, | settings |
| Esc | clear the search, then close |

## Privacy and security

- History is stored in `%LOCALAPPDATA%\dev.tucktray.app\history.db` (local, never in a
  roaming profile). Each item's text and source app are encrypted with
  XChaCha20-Poly1305; duplicates are found by a keyed BLAKE3 fingerprint, so no
  plaintext or plain hash is written to disk. Deleting or editing an item also
  clears it out of SQLite's write-ahead log.
- The encryption key (`key.bin`) is protected with Windows DPAPI and only opens for
  your Windows account.
- Copies that apps mark as private (`ExcludeClipboardContentFromMonitorProcessing`,
  `CanIncludeInClipboardHistory = 0`, `Clipboard Viewer Ignore`) are skipped by
  default. Desktop password managers set these. Turn on "Record copies that apps mark
  as private" in settings to keep them too.
- Copies without such a marker are recorded like any other copy, including those
  from browser-extension password managers and command-line tools such as
  `op read | clip`. To leave them out, add an ignore pattern or pause recording.
- You can also exclude apps by program name and text by regular expression.
- Items Tucktray puts back on the clipboard are marked to stay out of Windows' own
  clipboard history (Win+V) and cloud clipboard.
- "Pause recording" in the tray menu stops recording until you resume.
- Your history never leaves the computer. The only network access is the update check
  against the public `danrt/tucktray-releases` repository (can be turned off in
  settings); updates are signature-checked before they run. The web UI runs under a
  strict CSP, has no network access, and can only call Tucktray's own commands.

## Development

Requires Rust (stable, MSVC toolchain), Node.js and WebView2 (included in Windows 11).

```sh
npm install
npm run tauri dev       # run with hot reload
cd src-tauri && cargo test   # unit tests (core + DPAPI)
npm run check           # Svelte/TypeScript checks
npm run tauri build     # installers in src-tauri/target/release/bundle:
                        # MSI and NSIS on Windows; deb, rpm and AppImage on Linux
```

### Layout

- `src-tauri/src/crypto.rs`: encryption and key handling
- `src-tauri/src/store.rs`: SQLite storage (ciphertext only)
- `src-tauri/src/history.rs`: in-memory history, search, retention
- `src-tauri/src/settings.rs`: settings and capture filters
- `src-tauri/src/platform/`: OS layer (`windows.rs`); a Linux backend goes next to it
- `src-tauri/src/lib.rs`, `commands.rs`: tray, shortcut, windows, UI commands
- `src-tauri/src/updates.rs`: update checks and install
- `src/lib/Popup.svelte`, `src/lib/Settings.svelte`: the two windows

Commits follow [Conventional Commits](https://www.conventionalcommits.org/).

### Releasing

1. Bump the version in `package.json`, `src-tauri/Cargo.toml` and
   `src-tauri/tauri.conf.json`, and write `docs/releases/vX.Y.Z.md`. Its first
   paragraph is the one-line summary the app shows for the update. Without the file
   the notes come from the commits (`cliff.toml`).
2. Push to `main`, wait for CI, then push the tag: `git tag -a vX.Y.Z -m "Tucktray X.Y.Z" && git push origin vX.Y.Z`.
3. The Release workflow builds signed installers for Windows (MSI, NSIS) and Linux
   (deb, rpm, AppImage) and opens a **draft** in the public
   [danrt/tucktray-releases](https://github.com/danrt/tucktray-releases) repo. Check it,
   then publish it: installed copies only see published releases.

Secrets on this repo: `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
(the update-signing key; the files live in `%USERPROFILE%\.tauri\` and must be backed
up: without them installed copies can never update again), and `RELEASES_TOKEN`
(a fine-grained token with Contents: read and write on the releases repo; renew it
before it expires).
