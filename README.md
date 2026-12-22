# Tucktray

Private, fast clipboard history for Windows and Linux (Wayland).

- Every text copy is kept, across restarts, encrypted on disk.
- Press a shortcut to open the history: **Ctrl+Shift+Space** on Windows (configurable),
  or one you bind on Linux (see [Linux](#linux)). On Windows it opens next to your
  mouse pointer or, if you choose, where you last left it; drag it by its header or footer.
- Type to search, **Enter** to paste the item into the app you were using.
- Pin, edit and delete items from the keyboard.

Installers are on the [releases page](https://github.com/danrt/tucktray/releases):
an MSI or setup.exe for Windows, and a deb, rpm or AppImage for Linux (Linux packages
start with the first release after 0.2.1).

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
| Ctrl+H | show or hide a private item's text |
| Ctrl+, | settings |
| Esc | clear the search, then close |

## Linux

Tucktray runs on Wayland desktops that let a clipboard manager watch the clipboard
(the `ext-data-control` or `wlr-data-control` protocol). It is tested on COSMIC
(Pop!_OS 24.04), and on Sway 1.9 in an automated setup. KDE Plasma and Hyprland offer
the protocol too, but are untested.
GNOME does not offer it, so Tucktray cannot run there. X11 sessions are not supported yet.

It also needs:

- **A Secret Service keyring**, such as GNOME Keyring or KWallet, to protect the
  encryption key. Without one, Tucktray shows an error and does not start.
- **The RemoteDesktop portal** (part of xdg-desktop-portal) for pasting. The first
  paste asks you to allow Tucktray to send key presses; the permission is remembered.
  If you decline, items are still copied, and Tucktray asks again after a restart.
  Sway and Hyprland don't have this portal. There Tucktray pastes with the
  virtual-keyboard protocol, which those desktops let any app use without asking. Turn
  off "Paste after choosing an item" in Settings if you don't want that.

**Setting the shortcut.** Wayland does not let apps register a global shortcut. In your
desktop's keyboard settings, add a custom shortcut that runs `tucktray --toggle`.
Settings shows the exact command to use, with a Copy button.

**Known limits on Linux:**

- Wayland doesn't tell apps where the pointer is, so the popup can't open next to it.
  With gtk-layer-shell installed (the deb and rpm recommend it), the popup opens on
  top, centered on the screen you're using, and stays out of the dock and Alt+Tab.
  Without it, the popup is an ordinary window that the desktop places.
- Wayland does not say which app made a copy, so you can't exclude apps by name. Use
  ignore patterns or pause recording instead.
- Terminals paste with Ctrl+Shift+V. Tucktray sends that to terminals where the desktop
  says which app is active: COSMIC, Sway and Hyprland. It recognises most terminals itself, and
  you can add others in Settings. Elsewhere it sends Ctrl+V, so for a terminal, choose
  the item with Shift+Enter and paste it yourself.
- A popup opened from the tray menu only copies the item you choose.

## Privacy and security

- History is stored in `%LOCALAPPDATA%\dev.tucktray.app\history.db` on Windows (local,
  never in a roaming profile) and in `~/.local/share/dev.tucktray.app/history.db` on
  Linux (a folder only you can open). Each item's text and source app are encrypted with
  XChaCha20-Poly1305; duplicates are found by a keyed BLAKE3 fingerprint, so no
  plaintext or plain hash is written to disk. Deleting or editing an item also
  clears it out of SQLite's write-ahead log.
- The encryption key (`key.bin`) is protected with Windows DPAPI and only opens for
  your Windows account. On Linux it is sealed with a random key kept in your desktop
  keyring (an entry labelled "Tucktray history key"). Deleting that entry makes the
  history unreadable.
- Copies that apps mark as private are skipped by default. On Windows the markers are
  `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory = 0`
  and `Clipboard Viewer Ignore`, which desktop password managers set. On Linux it is
  `x-kde-passwordManagerHint`, which KeePassXC sets; not every password manager does.
  Turn on "Record copies that apps mark as private" in settings to keep them too.
  They are then deleted 15 minutes after you last copied or used them (you can choose
  from 1 minute to a week, or keep them like any other item), unless you pin them.
  The popup shows them as dots until you press **Ctrl+H**, and searching never
  matches them, so typing in the search box can't reveal one.
- Copies without such a marker are recorded like any other copy, including those
  from browser-extension password managers and command-line tools such as
  `op read | clip`. To leave them out, add an ignore pattern or pause recording.
- You can also exclude text by regular expression, and on Windows, apps by program name.
- Items Tucktray puts back on the clipboard are marked to stay out of Windows' own
  clipboard history (Win+V) and cloud clipboard. On Linux they carry the
  `x-kde-passwordManagerHint` marker, which clipboard managers such as KDE's Klipper
  honour.
- "Pause recording" in the tray menu stops recording until you resume.
- Tucktray keeps a log in the `logs` folder next to the history (at most about 2 MB) to
  help track down problems. It records what happened, such as errors, startup details
  and settings, but never copied text, search terms or your ignore patterns. "Detailed
  logging" in settings adds a line for each copy and paste, including app names, until
  Tucktray restarts. The log stays on your computer; "Open log folder" in settings shows
  it, so you can attach it to a bug report.
- Your history never leaves the computer. The only network access is the update check
  against this repository's releases (can be turned off in
  settings); updates are signature-checked before they run. The web UI runs under a
  strict CSP, has no network access, and can only call Tucktray's own commands.

## Development

Requires Rust (stable; the MSVC toolchain on Windows) and Node.js. Windows also
needs WebView2 (included in Windows 11). On Debian or Ubuntu, Linux needs:

```sh
sudo apt install build-essential libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  librsvg2-dev libxdo-dev libssl-dev
```

```sh
npm install
npm run tauri dev       # run with hot reload
cd src-tauri && cargo test   # unit tests
npm run check           # Svelte/TypeScript checks
npm run tauri build     # installers in src-tauri/target/release/bundle:
                        # MSI and NSIS on Windows; deb, rpm and AppImage on Linux
npm run tauri build -- --no-sign   # the same, without the update-signing key
```

Some Linux tests use the real desktop, so they only run when asked:
`cargo test -- --ignored live_clipboard_roundtrip` (replaces the clipboard content),
`live_keyring_roundtrip` (creates and deletes a test keyring entry) and
`live_notification`. Set `TUCKTRAY_DATA_DIR` to run the app against a separate history.

### Layout

- `src-tauri/src/crypto.rs`: encryption and key handling
- `src-tauri/src/store.rs`: SQLite storage (ciphertext only)
- `src-tauri/src/history.rs`: in-memory history, search, retention
- `src-tauri/src/settings.rs`: settings and capture filters
- `src-tauri/src/platform/`: OS layer: `windows.rs`, and `linux.rs` with `linux/`
  (`wayland.rs` clipboard and active app, `keyring.rs` key protection, `paste.rs`
  and `virtual_keyboard.rs` paste, `terminal.rs` terminal detection, `layer_shell.rs` popup as a layer
  surface, `dialogs.rs` error dialog and notifications)
- `src-tauri/src/lib.rs`, `commands.rs`: tray, shortcut, windows, UI commands
- `src-tauri/src/updates.rs`: update checks and install
- `src/lib/Popup.svelte`, `src/lib/Settings.svelte`: the two windows

Commits follow [Conventional Commits](https://www.conventionalcommits.org/).

### Releasing

1. Bump the version in `package.json`, `src-tauri/Cargo.toml` and
   `src-tauri/tauri.conf.json`, and write `docs/releases/vX.Y.Z.md`. Its first
   paragraph is the one-line summary the app shows for the update. Without the file
   the notes come from the commits (`cliff.toml`). If the release changes the
   history, the store, the popup or a clipboard watcher, run
   `cargo bench --features bench` and update [docs/nfr.md](docs/nfr.md).
2. Push to `main`, wait for CI, then push the tag: `git tag -a vX.Y.Z -m "Tucktray X.Y.Z" && git push origin vX.Y.Z`.
3. The Release workflow builds signed installers for Windows (MSI, NSIS) and Linux
   (deb, rpm, AppImage) and opens a **draft** release here. Check it, then publish it:
   installed copies only see published releases.

Secrets on this repo: `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`
(the update-signing key; the files live in `%USERPROFILE%\.tauri\` and must be backed
up: without them installed copies can never update again).

Versions up to 0.3.1 look for updates in
[danrt/tucktray-releases](https://github.com/danrt/tucktray-releases), so that repository
has to stay up. Its latest release needs a `latest.json` that points to a version here
that is newer than 0.3.1; from then on those copies update from this repository.

## License

[MIT](LICENSE). The COSMIC protocol file in `src-tauri/protocols/` has its own
permissive license, included at the top of that file.
