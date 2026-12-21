//! The app's log: `logs/tucktray.log` in the data folder, for investigating
//! problems. It stays on this computer; a user who reports a bug can attach
//! it (Settings → Troubleshooting → Open log folder).
//!
//! **What may be logged:** what happened, never what was copied. Item ids,
//! lengths, counts, timings, error kinds and settings that aren't text are
//! fine. Clipboard text and previews, search queries, edits, the
//! never-record patterns, window titles and key material must never reach a
//! log line, at any level. Names of apps (copy sources, paste targets) only
//! at debug level, which the user turns on for the current session.
//!
//! Lines go to the file once [`open`] knows the data folder; earlier ones
//! wait in memory. Past [`MAX_BYTES`] the file becomes `tucktray.old.log`
//! and a new one starts, so the logs never take more than about 2 MB.
//! Records from other crates are kept from warnings up.

use std::{
    fs::{File, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 1024 * 1024;
const FILE_NAME: &str = "tucktray.log";
const OLD_NAME: &str = "tucktray.old.log";
/// Lines kept in memory until the file is open.
const MAX_PENDING: usize = 200;
const OWN_CRATE: &str = "tucktray_lib";

enum Sink {
    /// The data folder isn't known yet.
    Pending(Vec<String>),
    File {
        path: PathBuf,
        file: File,
        len: u64,
    },
    /// The file couldn't be opened; nothing is kept.
    Off,
}

struct Logger {
    sink: Mutex<Sink>,
}

static LOGGER: Logger = Logger {
    sink: Mutex::new(Sink::Pending(Vec::new())),
};
static DETAILED: AtomicBool = AtomicBool::new(false);
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Installs the logger and a panic hook that logs panics. Call first thing.
pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "(no message)".into());
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let thread = std::thread::current();
        log::error!(
            "panic in thread '{}' at {location}: {}",
            thread.name().unwrap_or("unnamed"),
            truncate(&message, 300)
        );
        default_hook(info);
    }));
}

/// Starts writing to `<data_dir>/logs`, including the lines logged so far.
pub fn open(data_dir: &Path) {
    let dir = data_dir.join("logs");
    let path = dir.join(FILE_NAME);
    let opened = std::fs::create_dir_all(&dir).and_then(|_| {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let len = file.metadata()?.len();
        Ok((file, len))
    });
    let mut sink = LOGGER.lock();
    let pending = match std::mem::replace(&mut *sink, Sink::Off) {
        Sink::Pending(lines) => lines,
        _ => Vec::new(),
    };
    match opened {
        Ok((file, len)) => {
            let _ = DIR.set(dir);
            *sink = Sink::File { path, file, len };
            for line in pending {
                write_line(&mut sink, &line);
            }
        }
        Err(e) => eprintln!("tucktray: cannot open the log file: {e}"),
    }
}

/// The folder holding the log files, once [`open`] has succeeded.
pub fn dir() -> Option<&'static Path> {
    DIR.get().map(PathBuf::as_path)
}

/// Turns debug lines on or off until Tucktray restarts.
pub fn set_detailed(on: bool) {
    if DETAILED.swap(on, Ordering::Relaxed) != on {
        log::set_max_level(if on {
            LevelFilter::Debug
        } else {
            LevelFilter::Info
        });
        log::info!("detailed logging {}", if on { "on" } else { "off" });
    }
}

pub fn detailed() -> bool {
    DETAILED.load(Ordering::Relaxed)
}

impl Logger {
    fn lock(&self) -> std::sync::MutexGuard<'_, Sink> {
        // A panic while logging must not stop later lines.
        self.sink.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Log for Logger {
    fn enabled(&self, meta: &Metadata) -> bool {
        let own = meta.target().starts_with(OWN_CRATE);
        let max = match (own, detailed()) {
            (false, _) => Level::Warn,
            (true, false) => Level::Info,
            (true, true) => Level::Debug,
        };
        meta.level() <= max
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let target = record.target();
        let target = target
            .strip_prefix(OWN_CRATE)
            .map(|t| t.trim_start_matches("::"))
            .unwrap_or(target);
        let target = if target.is_empty() { "app" } else { target };
        let line = format!(
            "{} {:<5} {target}: {}\n",
            timestamp(now_ms()),
            record.level(),
            record.args()
        );
        if cfg!(debug_assertions) {
            eprint!("{line}");
        }
        write_line(&mut self.lock(), &line);
    }

    fn flush(&self) {}
}

fn write_line(sink: &mut Sink, line: &str) {
    match sink {
        Sink::Pending(lines) => {
            if lines.len() < MAX_PENDING {
                lines.push(line.to_string());
            }
        }
        Sink::File { path, file, len } => {
            if *len > 0 && *len + line.len() as u64 > MAX_BYTES {
                let old = path.with_file_name(OLD_NAME);
                let reopened = std::fs::rename(&*path, &old).and_then(|_| File::create(&*path));
                match reopened {
                    Ok(f) => {
                        *file = f;
                        *len = 0;
                    }
                    Err(_) => {
                        // Keep appending rather than lose lines.
                    }
                }
            }
            if file.write_all(line.as_bytes()).is_ok() {
                *len += line.len() as u64;
            }
        }
        Sink::Off => {}
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `2026-12-21 09:30:15.123Z` (UTC).
fn timestamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        ms.rem_euclid(1000)
    )
}

/// At most `max` characters of `s`.
pub fn truncate(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00.000Z");
        assert_eq!(timestamp(1_798_190_415_123), "2026-12-25 09:20:15.123Z");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29 00:00:00.000Z");
    }

    #[test]
    fn rotation_keeps_one_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let file = File::create(&path).unwrap();
        let mut sink = Sink::File {
            path: path.clone(),
            file,
            len: 0,
        };
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..1100 {
            write_line(&mut sink, &line);
        }
        let new = std::fs::metadata(&path).unwrap().len();
        let old = std::fs::metadata(dir.path().join(OLD_NAME)).unwrap().len();
        assert!(old <= MAX_BYTES && old > MAX_BYTES - 1024);
        assert_eq!(new, 1100 * 1024 - old);
    }

    #[test]
    fn truncates_on_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "hé");
        assert_eq!(truncate("hi", 5), "hi");
    }
}
