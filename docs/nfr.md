# Non-functional requirements

These are the performance and resource targets Tucktray is held to, how each is
measured, and the last measured value. Re-measure before a release whenever a
change touches the history, the store, the popup or a platform watcher, and update
the tables with the date and version.

The 100,000-item rows are the worst case: the most `maxItems` allows. The default
is 1,000.

## Responsiveness

| ID | Requirement | Target | Measured | Status |
|----|-------------|--------|----------|--------|
| R1 | Search, per keystroke, 1k items | ≤ 5 ms | 0.06–1.7 ms | met |
| R2 | Search, per keystroke, 100k items | ≤ 16 ms (one frame) | 1.2–2.5 ms when matches fill the list; 6.2 ms for a rare word, 4.3 ms for no match | met |
| R3 | List on popup open (empty search + JSON for the web view) | ≤ 5 ms | 1.2 ms (1k and 100k) | met |
| R4 | Copy stored (a new copy into a full history, retention included) | ≤ 50 ms | 2.5 ms (1k), 4.5 ms (100k) | met |
| R5 | Repeat copy moved to the top | ≤ 50 ms | 0.02 ms (1k), 0.6 ms (100k) | met |
| R6 | Edit or delete an item | ≤ 50 ms | edit 2.3 ms; delete 8.2 ms (1k), 1.9 ms (100k) | met |
| R7 | History load at startup (read, decrypt, index) | ≤ 100 ms (1k), ≤ 1 s (100k) | 9.4 ms, 0.95 s | met (100k is at the limit) |
| R8 | Shortcut pressed → popup visible | ≤ 150 ms Linux, ≤ 100 ms Windows | — | not measured |
| R9 | Item picked → pasted into the app | ≤ 300 ms | — | not measured |

R1–R7 cover only the backend work, measured by `src-tauri/benches/history.rs`. They
don't include the web view's rendering or the IPC hop. R8 and R9 need the app
running and are not measured yet.

**R2:** a query that matches few items scans every search key: at 100k items
that's about 90 MB of text. In 0.3.4 that took 21–25 ms. Two changes since:
- Matching uses memchr's SIMD `memmem`, which brought no match down to 12 ms and
  a rare word to 4.7 ms.
- From 10k items, the scan is split across up to 8 threads, which brought no
  match down to 4.3 ms. A rare word went from 4.7 to 6.2 ms, because each
  thread scans its share to the end, where one thread stops once the list is
  full. Common queries cost about 0.2 ms more.

The threads are kept because they halve the worst case, which is what a slower
machine would feel. Previews are built only for the items returned, after the
scan.

**R6:** delete is slower at 1k items than at 100k. This is unexplained and still
well within the target.

## Resources

| ID | Requirement | Target | Measured | Status |
|----|-------------|--------|----------|--------|
| S1 | CPU while idle | ≤ 0.1% | 0.05% (30 ms of CPU in 60 s) | met |
| S2 | Wakeups while idle | ≤ 1 per second | **20 per second** in 0.3.4 | **not met**, fix to re-measure |
| S3 | Memory, whole app (PSS of the app and its WebKit processes), everyday history | ≤ 250 MB | 220 MB: app 94, web process 108, network process 19 | met |
| S4 | Memory with 100k items | ≤ 500 MB | — (the history alone is about 180 MB of text and search keys, estimated) | not measured |
| S5 | Installer and package size (not the AppImage, which bundles WebKit) | ≤ 10 MB | deb 6.8, rpm 6.8, NSIS 3.5, MSI 4.8 MB; AppImage 85 MB | met |

**S2:** the global-shortcut plugin was registered on Linux even though it isn't used
there (the desktop binds the shortcut). Its X11 thread polls every 50 ms. Fixed
after 0.3.4: `lib.rs::run` registers the plugin only where
`platform::app_shortcuts_work()` is true. Re-measure on the next build.

## Where these were measured

- **Benchmarks (R1–R7):** 2026-12-21, main after 0.3.4 (R1 and R2 after the
  search fix), rustc 1.100.1, release profile. Intel i9-10885H, 32 GB RAM, NVMe,
  Pop!_OS 24.04 (Linux 7.2). Each value is criterion's median estimate.
- **Live app (S1–S3):** the installed 0.3.4 deb, idle for 14 minutes after start,
  COSMIC on Wayland, same machine.
- **Sizes (S5):** the v0.3.4 release assets.
- **Windows:** nothing is measured on Windows yet.

## How to measure

**Backend (R1–R7):**

```sh
cd src-tauri
cargo bench --features bench            # everything, about 10 minutes
cargo bench --features bench -- search  # one group
```

The bench builds a synthetic history in a temp SQLite file: 70% short snippets
and URLs, 25% paragraphs, 5% blocks of 5–20 KB, about 0.9 KB per item on average.
The data is deterministic, so runs can be compared. Criterion keeps the last run
in `target/criterion/` and reports changes against it. Compare on the same machine
with nothing else busy; shared CI runners are too noisy for this.

**Idle CPU and wakeups (S1, S2)**, for a running app, on Linux:

```sh
p=$(pgrep -x tucktray)
awk '{print $14+$15}' /proc/$p/stat; sleep 60; awk '{print $14+$15}' /proc/$p/stat  # CPU ticks, 100 per second
s() { cat /proc/$p/task/*/status | awk '/ctxt_switches/{n+=$2} END{print n}'; }
a=$(s); sleep 30; echo $(( ($(s) - a) / 30 )) wakeups/s
```

**Memory (S3, S4):** add up `Pss` from `/proc/<pid>/smaps_rollup` for `tucktray` and
its `WebKitWebProcess` and `WebKitNetworkProcess` children. Use PSS, not RSS: RSS
counts shared libraries in full in every process.

**On Windows:** use Task Manager's "Memory (active private working set)" for the app
and its `msedgewebview2.exe` children, and Process Explorer for CPU and wakeups
("Context Switch Delta").
