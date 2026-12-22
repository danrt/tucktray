//! User settings, persisted as JSON next to the database.

use std::{collections::HashSet, fs, path::Path};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Global shortcut in Tauri accelerator syntax, e.g. `Ctrl+Shift+Space`.
    pub shortcut: String,
    /// After choosing an item, send Ctrl+V to the window that was active.
    pub paste_on_select: bool,
    /// Unpinned entries kept; older ones are dropped. Pinned entries never count.
    pub max_items: usize,
    /// Drop unpinned entries older than this many days; 0 keeps them forever.
    pub max_age_days: u32,
    /// Copies larger than this are not recorded.
    pub max_text_kb: usize,
    /// Executable names (e.g. `KeePassXC.exe`) whose copies are never recorded.
    pub ignore_apps: Vec<String>,
    /// Regular expressions; text matching any of them is never recorded.
    pub ignore_patterns: Vec<String>,
    /// Also record copies that apps (e.g. password managers) mark as private.
    pub record_private: bool,
    /// Minutes a private copy is kept after it was last copied or used,
    /// unless pinned; 0 keeps it like any other item.
    pub private_keep_minutes: u32,
    pub start_at_login: bool,
    /// Where the popup opens.
    pub popup_position: PopupPosition,
    /// Show the full text of the selected item next to the list. Off makes
    /// the popup about half as wide.
    pub show_preview: bool,
    /// Look for new versions in the background (installing always asks).
    pub auto_update: bool,
    /// App ids that paste with Ctrl+Shift+V, besides the terminals Tucktray
    /// recognises itself (Linux).
    pub terminal_apps: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PopupPosition {
    /// Next to the mouse pointer.
    #[default]
    Cursor,
    /// Where the popup was last shown or dragged to.
    Last,
}

/// Password managers whose copies are never recorded. Only Windows says which
/// app made a copy; on Wayland the list would do nothing.
fn default_ignore_apps() -> Vec<String> {
    if cfg!(windows) {
        [
            "1Password.exe",
            "Bitwarden.exe",
            "KeePass.exe",
            "KeePassXC.exe",
            "Dashlane.exe",
        ]
        .map(String::from)
        .to_vec()
    } else {
        Vec::new()
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shortcut: "Ctrl+Shift+Space".into(),
            paste_on_select: true,
            max_items: 1000,
            max_age_days: 0,
            max_text_kb: 1024,
            ignore_apps: default_ignore_apps(),
            ignore_patterns: Vec::new(),
            record_private: false,
            private_keep_minutes: 15,
            start_at_login: false,
            show_preview: true,
            auto_update: true,
            terminal_apps: Vec::new(),
            popup_position: PopupPosition::Cursor,
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Settings {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                // Only where: serde's message can quote the file's values.
                log::warn!(
                    "settings file is invalid ({:?} error at line {}, column {}); using defaults",
                    e.classify(),
                    e.line(),
                    e.column()
                );
                Settings::default()
            }),
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(|e| Error::Invalid(e.to_string()))?;
        crate::write_atomic(path, &json)
    }

    /// The settings for the log: switches and numbers only. Lists that
    /// could reveal what the user copies (patterns) or uses (apps) appear
    /// as counts.
    pub fn summary(&self, first_run: bool) -> String {
        format!(
            "settings{}: shortcut {}, paste {}, record private {} (kept {} min), popup at {:?}, \
             full text {}, keep {} items / {} days / {} KB, {} ignored apps, \
             {} patterns, {} terminal apps, start at login {}, auto-update {}",
            if first_run { " (first run)" } else { "" },
            self.shortcut,
            self.paste_on_select,
            self.record_private,
            self.private_keep_minutes,
            self.popup_position,
            self.show_preview,
            self.max_items,
            self.max_age_days,
            self.max_text_kb,
            self.ignore_apps.len(),
            self.ignore_patterns.len(),
            self.terminal_apps.len(),
            self.start_at_login,
            self.auto_update,
        )
    }

    /// Checks values and trims list entries. Returns the cleaned settings.
    pub fn validated(mut self) -> Result<Settings> {
        self.shortcut = self.shortcut.trim().to_string();
        if self.shortcut.is_empty() {
            return Err(Error::Invalid("the shortcut cannot be empty".into()));
        }
        if !(10..=100_000).contains(&self.max_items) {
            return Err(Error::Invalid(
                "history size must be between 10 and 100000".into(),
            ));
        }
        if self.max_age_days > 3650 {
            return Err(Error::Invalid(
                "days to keep must be between 0 and 3650".into(),
            ));
        }
        if self.private_keep_minutes > 10_080 {
            return Err(Error::Invalid(
                "private items can be kept for at most a week".into(),
            ));
        }
        if !(1..=10_240).contains(&self.max_text_kb) {
            return Err(Error::Invalid(
                "maximum item size must be between 1 and 10240 KB".into(),
            ));
        }
        let clean = |v: Vec<String>| -> Vec<String> {
            v.into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        };
        self.ignore_apps = clean(self.ignore_apps);
        self.ignore_patterns = clean(self.ignore_patterns);
        CaptureFilter::new(&self)?;
        Ok(self)
    }
}

/// Decides whether a copy should be recorded.
pub struct CaptureFilter {
    apps: HashSet<String>,
    patterns: Vec<Regex>,
    max_bytes: usize,
    record_private: bool,
}

impl CaptureFilter {
    pub fn new(s: &Settings) -> Result<Self> {
        let patterns = s
            .ignore_patterns
            .iter()
            .map(|p| {
                Regex::new(p).map_err(|e| Error::Invalid(format!("invalid pattern `{p}`: {e}")))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            apps: s.ignore_apps.iter().map(|a| a.to_lowercase()).collect(),
            patterns,
            max_bytes: s.max_text_kb * 1024,
            record_private: s.record_private,
        })
    }

    /// Whether a copy should be recorded. `marked_private` is the copying
    /// app's own "don't keep this" flag.
    #[cfg(test)]
    pub fn allows(&self, text: &str, source: Option<&str>, marked_private: bool) -> bool {
        self.rejects(text, source, marked_private).is_none()
    }

    /// Why a copy is not recorded, or `None` if it is.
    pub fn rejects(
        &self,
        text: &str,
        source: Option<&str>,
        marked_private: bool,
    ) -> Option<&'static str> {
        if marked_private && !self.record_private {
            return Some("marked private by the app");
        }
        if text.trim().is_empty() {
            return Some("only whitespace");
        }
        if text.len() > self.max_bytes {
            return Some("larger than the size limit");
        }
        if let Some(src) = source
            && self.apps.contains(&src.to_lowercase())
        {
            return Some("from an ignored app");
        }
        self.patterns
            .iter()
            .any(|r| r.is_match(text))
            .then_some("matches a never-record pattern")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_ignore_list_only_on_windows() {
        assert_eq!(Settings::default().ignore_apps.is_empty(), !cfg!(windows));
    }

    #[test]
    fn filter_rules() {
        let s = Settings {
            ignore_apps: vec!["KeePassXC.exe".into()],
            ignore_patterns: vec![r"^sk-[A-Za-z0-9]{20,}$".into()],
            max_text_kb: 1,
            ..Settings::default()
        };
        let f = CaptureFilter::new(&s).unwrap();
        assert!(f.allows("hello", Some("notepad.exe"), false));
        assert!(!f.allows("   \n", None, false));
        assert!(!f.allows("hello", Some("keepassxc.EXE"), false));
        assert!(!f.allows("sk-abcdefghijklmnopqrstuvwxyz", None, false));
        assert!(!f.allows(&"x".repeat(2000), None, false));
        assert!(!f.allows("pw", None, true));
        let f = CaptureFilter::new(&Settings {
            record_private: true,
            ..Settings::default()
        })
        .unwrap();
        assert!(f.allows("pw", None, true));
    }

    #[test]
    fn validation() {
        let bad = Settings {
            ignore_patterns: vec!["(".into()],
            ..Settings::default()
        };
        assert!(bad.validated().is_err());
        let s = Settings {
            ignore_apps: vec!["  a.exe ".into(), "".into()],
            ..Settings::default()
        }
        .validated()
        .unwrap();
        assert_eq!(s.ignore_apps, vec!["a.exe"]);
        assert!(
            Settings {
                max_age_days: 3651,
                ..Settings::default()
            }
            .validated()
            .is_err()
        );
        assert!(
            Settings {
                max_age_days: 3650,
                ..Settings::default()
            }
            .validated()
            .is_ok()
        );
    }

    #[test]
    fn missing_fields_use_defaults() {
        let s: Settings = serde_json::from_str(r#"{"maxItems": 50}"#).unwrap();
        assert_eq!(s.max_items, 50);
        assert_eq!(s.shortcut, "Ctrl+Shift+Space");
        assert_eq!(s.popup_position, PopupPosition::Cursor);
        assert!(s.show_preview);
        let s: Settings = serde_json::from_str(r#"{"popupPosition": "last"}"#).unwrap();
        assert_eq!(s.popup_position, PopupPosition::Last);
    }
}
