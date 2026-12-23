//! What the menu bar can change: `~/Library/Application Support/dropbridge/settings`,
//! one `key=value` per line. Command-line options win over it for the run they start.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Accept incoming Quick Share files without asking.
    pub auto_accept: bool,
    /// Where incoming files go; `None` is `~/Downloads`.
    pub download_dir: Option<PathBuf>,
    /// Show the icon in the menu bar.
    pub menu_icon: bool,
}

const DEFAULT: Settings = Settings { auto_accept: false, download_dir: None, menu_icon: true };

static CURRENT: Mutex<Settings> = Mutex::new(DEFAULT);
static PATH: OnceLock<PathBuf> = OnceLock::new();

impl Settings {
    fn parse(text: &str) -> Self {
        let mut s = DEFAULT;
        for (key, value) in text.lines().filter_map(|l| l.split_once('=')) {
            match key.trim() {
                "auto_accept" => s.auto_accept = value.trim() == "true",
                "download_dir" if !value.trim().is_empty() => s.download_dir = Some(value.trim().into()),
                "menu_icon" => s.menu_icon = value.trim() != "hidden",
                _ => {}
            }
        }
        s
    }

    fn render(&self) -> String {
        let dir = self.download_dir.as_deref().map(Path::to_string_lossy).unwrap_or_default();
        let icon = if self.menu_icon { "shown" } else { "hidden" };
        format!("auto_accept={}\ndownload_dir={dir}\nmenu_icon={icon}\n", self.auto_accept)
    }
}

/// Reads the file at `path`; later `update`s save there.
pub fn load(path: PathBuf) -> Settings {
    let s = Settings::parse(&std::fs::read_to_string(&path).unwrap_or_default());
    *CURRENT.lock().unwrap() = s.clone();
    let _ = PATH.set(path);
    s
}

pub fn get() -> Settings {
    CURRENT.lock().unwrap().clone()
}

/// Changes this run's settings without saving them (command-line options).
pub fn set_for_run(f: impl FnOnce(&mut Settings)) {
    f(&mut CURRENT.lock().unwrap());
}

/// Changes the settings and saves them.
pub fn update(f: impl FnOnce(&mut Settings)) {
    let mut s = CURRENT.lock().unwrap();
    f(&mut s);
    if let Some(path) = PATH.get() {
        if let Err(e) = std::fs::write(path, s.render()) {
            log::warn!("could not save settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = Settings { auto_accept: true, download_dir: Some("/Users/me/Phone files".into()), menu_icon: false };
        assert_eq!(Settings::parse(&s.render()), s);
        assert_eq!(Settings::parse(&DEFAULT.render()), DEFAULT);
    }

    #[test]
    fn missing_or_odd_lines_keep_defaults() {
        assert_eq!(Settings::parse(""), DEFAULT);
        assert_eq!(Settings::parse("junk\nauto_accept=yes\ndownload_dir=\nother=1"), DEFAULT);
    }
}
