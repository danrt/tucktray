//! Which apps are terminals, so a paste into them uses Ctrl+Shift+V
//! (Ctrl+V is a terminal control key there).
//!
//! An app counts as a terminal when the user listed it in settings, when its
//! desktop file has the `TerminalEmulator` category, or when its app id looks
//! like one. A wrong guess costs little: most other apps treat Ctrl+Shift+V
//! as "paste as plain text", and Tucktray only holds plain text.

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// App ids the user listed in settings.
static USER_LIST: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Desktop-file lookups, by app id.
static CATEGORY_CACHE: Mutex<Option<HashMap<String, bool>>> = Mutex::new(None);

/// Last dot-separated parts of app ids of terminals whose name doesn't
/// contain "term" (`com.system76.CosmicTerm` and `org.gnome.Terminal` do).
const KNOWN: &[&str] = &[
    "alacritty",
    "blackbox",
    "console", // org.gnome.Console
    "contour",
    "foot",
    "footclient",
    "ghostty",
    "kgx",
    "kitty",
    "konsole",
    "ptyxis",
    "rio",
    "tilix",
];

pub fn set_user_list(apps: &[String]) {
    *USER_LIST.lock().unwrap() = apps.iter().map(|a| a.trim().to_owned()).collect();
}

pub fn is_terminal(app_id: &str) -> bool {
    USER_LIST
        .lock()
        .unwrap()
        .iter()
        .any(|a| a.eq_ignore_ascii_case(app_id))
        || looks_like_terminal(app_id)
        || desktop_says_terminal(app_id)
}

fn looks_like_terminal(app_id: &str) -> bool {
    let id = app_id.to_ascii_lowercase();
    let last = id.rsplit('.').next().unwrap_or(&id);
    last.contains("term") || KNOWN.contains(&last)
}

fn desktop_says_terminal(app_id: &str) -> bool {
    let mut cache = CATEGORY_CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if let Some(&known) = cache.get(app_id) {
        return known;
    }
    let found = find_desktop_file(app_id, &application_dirs())
        .and_then(|p| fs::read_to_string(p).ok())
        .is_some_and(|text| has_terminal_category(&text));
    cache.insert(app_id.to_owned(), found);
    found
}

/// `applications` folders in XDG data dirs, most specific first.
fn application_dirs() -> Vec<PathBuf> {
    let home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| Path::new(&h).join(".local/share")));
    let system = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(
            system
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        )
        .map(|d| d.join("applications"))
        .collect()
}

/// `<app_id>.desktop`, or else a desktop file whose `StartupWMClass` is the
/// app id (how apps with a short app id point at their desktop file).
fn find_desktop_file(app_id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if app_id.is_empty() || app_id.contains('/') {
        return None;
    }
    let name = format!("{app_id}.desktop");
    if let Some(p) = dirs.iter().map(|d| d.join(&name)).find(|p| p.is_file()) {
        return Some(p);
    }
    dirs.iter()
        .filter_map(|d| fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
        .find(|p| {
            fs::read_to_string(p).is_ok_and(|text| {
                entry_value(&text, "StartupWMClass").is_some_and(|c| c.eq_ignore_ascii_case(app_id))
            })
        })
}

fn has_terminal_category(desktop_file: &str) -> bool {
    entry_value(desktop_file, "Categories")
        .is_some_and(|c| c.split(';').any(|c| c.trim() == "TerminalEmulator"))
}

/// A key's value in the `[Desktop Entry]` group.
fn entry_value<'a>(desktop_file: &'a str, key: &str) -> Option<&'a str> {
    let mut in_entry = false;
    for line in desktop_file.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if in_entry
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            return Some(v.trim());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_terminal_names() {
        for id in [
            "com.system76.CosmicTerm",
            "org.gnome.Terminal",
            "org.gnome.Console",
            "org.gnome.Ptyxis",
            "org.kde.konsole",
            "kitty",
            "Alacritty",
            "foot",
            "org.wezfurlong.wezterm",
            "com.mitchellh.ghostty",
            "com.gexperts.Tilix",
            "xfce4-terminal",
        ] {
            assert!(looks_like_terminal(id), "{id}");
        }
        for id in [
            "firefox",
            "org.gnome.TextEditor",
            "com.system76.CosmicEdit",
            "code",
        ] {
            assert!(!looks_like_terminal(id), "{id}");
        }
    }

    #[test]
    fn reads_categories_from_the_desktop_entry_only() {
        let term = "[Desktop Entry]\nName=T\nCategories=System;TerminalEmulator;\n";
        assert!(has_terminal_category(term));
        let other = "[Desktop Entry]\nCategories=Development;\n\n\
                     [Desktop Action x]\nCategories=TerminalEmulator;\n";
        assert!(!has_terminal_category(other));
        assert!(!has_terminal_category("[Desktop Entry]\nName=X\n"));
    }

    #[test]
    fn finds_desktop_files_by_name_or_wm_class() {
        let dir = std::env::temp_dir().join(format!("tucktray-term-{}", std::process::id()));
        let apps = dir.join("applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("org.x.Shell.desktop"), "[Desktop Entry]\n").unwrap();
        fs::write(
            apps.join("herd.desktop"),
            "[Desktop Entry]\nStartupWMClass=herd-app\n",
        )
        .unwrap();
        let dirs = [dir.join("missing"), apps.clone()];
        assert_eq!(
            find_desktop_file("org.x.Shell", &dirs),
            Some(apps.join("org.x.Shell.desktop"))
        );
        assert_eq!(
            find_desktop_file("herd-app", &dirs),
            Some(apps.join("herd.desktop"))
        );
        assert_eq!(find_desktop_file("nope", &dirs), None);
        assert_eq!(find_desktop_file("../applications/herd", &dirs), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn user_list_is_case_insensitive() {
        set_user_list(&[" Herdr-App ".into()]);
        assert!(is_terminal("herdr-app"));
        set_user_list(&[]);
    }
}
