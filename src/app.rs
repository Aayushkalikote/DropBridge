//! DropBridge.app in ~/Applications, and the lock that keeps one DropBridge running.
//!
//! The app is a launcher: its executable is a script that runs `dropbridge menu`, which tells
//! the running DropBridge (SIGUSR1) to show its menu bar icon and menu, or starts it. A script
//! keeps working across `brew upgrade`, which a copy of the binary would not.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};

const ICON: &[u8] = include_bytes!("../assets/DropBridge.icns");
const LOCK: &str = "dropbridge.pid";

fn open_lock(dir: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(LOCK))
}

/// Takes the single-instance lock for this process. `None`: another DropBridge holds it.
/// The lock lasts as long as the returned file is open (it closes on exec, for restarts).
pub fn claim(dir: &Path) -> Result<Option<File>> {
    let mut f = open_lock(dir).context("could not open the instance lock")?;
    // SAFETY: flock on a file descriptor we own.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(None);
    }
    f.set_len(0)?;
    write!(f, "{}", std::process::id())?;
    Ok(Some(f))
}

/// The pid of the running DropBridge, if there is one.
pub fn running(dir: &Path) -> Option<i32> {
    let f = open_lock(dir).ok()?;
    // SAFETY: flock on a file descriptor we own. Getting the lock means nobody holds it.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        return None;
    }
    std::fs::read_to_string(dir.join(LOCK)).ok()?.trim().parse().ok()
}

/// `dropbridge menu`: show the menu bar icon and open the menu, starting DropBridge if needed.
pub fn show_menu(dir: &Path) -> Result<()> {
    crate::settings::update(|s| s.menu_icon = true);
    if let Some(pid) = running(dir) {
        // SAFETY: plain kill(2); DropBridge handles SIGUSR1 by showing its menu.
        unsafe { libc::kill(pid, libc::SIGUSR1) };
        return Ok(());
    }
    start()?;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        if let Some(pid) = running(dir) {
            // Give the menu bar a moment to exist before asking for the menu.
            std::thread::sleep(Duration::from_millis(500));
            // SAFETY: as above.
            unsafe { libc::kill(pid, libc::SIGUSR1) };
            return Ok(());
        }
    }
    anyhow::bail!("DropBridge did not start; see `dropbridge doctor`")
}

/// Starts DropBridge in the background: as the Homebrew service when installed with Homebrew
/// (so it also starts at login), else as a detached process.
fn start() -> Result<()> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe()?.canonicalize()?;
    if let Some(prefix) = brew_prefix(&exe) {
        let ok = std::process::Command::new(prefix.join("bin/brew")).args(["services", "start", "dropbridge"]).status()?.success();
        anyhow::ensure!(ok, "brew services start dropbridge failed");
        return Ok(());
    }
    std::process::Command::new(exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// Homebrew's prefix if `exe` is a Homebrew-installed DropBridge (`<prefix>/Cellar/dropbridge/<version>/...`).
fn brew_prefix(exe: &Path) -> Option<PathBuf> {
    let s = exe.to_str()?;
    let i = s.find("/Cellar/dropbridge/")?;
    Some(PathBuf::from(&s[..i]))
}

/// `dropbridge install-app`: writes ~/Applications/DropBridge.app.
pub fn install(home: &Path) -> Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    // The stable `bin` link, not the versioned Cellar path that `brew upgrade` removes.
    let target = brew_prefix(&exe).map_or(exe, |p| p.join("bin/dropbridge"));
    let app = home.join("Applications/DropBridge.app");
    let contents = app.join("Contents");
    std::fs::create_dir_all(contents.join("MacOS"))?;
    std::fs::create_dir_all(contents.join("Resources"))?;
    std::fs::write(contents.join("Info.plist"), info_plist(env!("CARGO_PKG_VERSION")))?;
    std::fs::write(contents.join("Resources/DropBridge.icns"), ICON)?;
    let script = contents.join("MacOS/DropBridge");
    std::fs::write(&script, launcher(&target))?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    println!("Added {}.\nOpen DropBridge from Spotlight, Launchpad or Finder to show its menu.", app.display());
    Ok(())
}

fn launcher(target: &Path) -> String {
    let quoted = target.to_string_lossy().replace('\'', r"'\''");
    format!("#!/bin/sh\n# Opens DropBridge's menu; written by `dropbridge install-app`.\nexec '{quoted}' menu\n")
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>DropBridge</string>
	<key>CFBundleIdentifier</key><string>io.github.aayushkalikote.dropbridge</string>
	<key>CFBundleName</key><string>DropBridge</string>
	<key>CFBundleDisplayName</key><string>DropBridge</string>
	<key>CFBundleIconFile</key><string>DropBridge</string>
	<key>CFBundlePackageType</key><string>APPL</string>
	<key>CFBundleShortVersionString</key><string>{version}</string>
	<key>CFBundleVersion</key><string>{version}</string>
	<key>LSMinimumSystemVersion</key><string>26.0</string>
	<key>LSUIElement</key><true/>
</dict>
</plist>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_homebrew_prefix() {
        assert_eq!(brew_prefix(Path::new("/opt/homebrew/Cellar/dropbridge/0.3.0/bin/dropbridge")), Some("/opt/homebrew".into()));
        assert_eq!(brew_prefix(Path::new("/Users/me/src/bridgedrop/target/release/dropbridge")), None);
    }

    #[test]
    fn launcher_quotes_the_path() {
        assert_eq!(launcher(Path::new("/a b/it's")).lines().last(), Some(r"exec '/a b/it'\''s' menu"));
    }

    #[test]
    fn lock_is_exclusive() {
        let dir = std::env::temp_dir().join(format!("dropbridge-test-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(running(&dir), None);
        let held = claim(&dir).unwrap().expect("first claim wins");
        assert!(claim(&dir).unwrap().is_none(), "second claim loses");
        assert_eq!(running(&dir), Some(std::process::id() as i32));
        drop(held);
        assert_eq!(running(&dir), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plist_parses() {
        let v: plist::Value = plist::from_bytes(info_plist("1.2.3").as_bytes()).unwrap();
        let d = v.as_dictionary().unwrap();
        assert_eq!(d.get("CFBundleExecutable").and_then(|v| v.as_string()), Some("DropBridge"));
        assert_eq!(d.get("LSUIElement").and_then(|v| v.as_boolean()), Some(true));
    }
}
