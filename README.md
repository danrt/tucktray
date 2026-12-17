# clipmem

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
| Ctrl+, | settings |
| Esc | clear the search, then close |

## Privacy and security

- History is stored in `%APPDATA%\dev.clipmem.app\history.db`. Each item's text and
  source app are encrypted with XChaCha20-Poly1305; duplicates are found by a keyed
  BLAKE3 fingerprint, so no plaintext or plain hash is written to disk.
- The encryption key (`key.bin`) is protected with Windows DPAPI and only opens for
  your Windows account.
- Copies that apps mark as private (`ExcludeClipboardContentFromMonitorProcessing`,
  `CanIncludeInClipboardHistory = 0`, `Clipboard Viewer Ignore`) are never recorded.
  Password managers set these.
- You can also exclude apps by program name and text by regular expression.
- "Pause recording" in the tray menu stops recording until you resume.
- The app has no network code. The web UI runs under a strict CSP and can only call
  clipmem's own commands.

## Development

Requires Rust (stable, MSVC toolchain), Node.js and WebView2 (included in Windows 11).

```sh
npm install
npm run tauri dev       # run with hot reload
cd src-tauri && cargo test   # unit tests (core + DPAPI)
npm run check           # Svelte/TypeScript checks
npm run tauri build     # MSI and NSIS installers in src-tauri/target/release/bundle
```

### Layout

- `src-tauri/src/crypto.rs`: encryption and key handling
- `src-tauri/src/store.rs`: SQLite storage (ciphertext only)
- `src-tauri/src/history.rs`: in-memory history, search, retention
- `src-tauri/src/settings.rs`: settings and capture filters
- `src-tauri/src/platform/`: OS layer (`windows.rs`); a Linux backend goes next to it
- `src-tauri/src/lib.rs`, `commands.rs`: tray, shortcut, windows, UI commands
- `src/lib/Popup.svelte`, `src/lib/Settings.svelte`: the two windows

Commits follow [Conventional Commits](https://www.conventionalcommits.org/).
