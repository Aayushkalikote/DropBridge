//! DropBridge.app in /Applications, and the lock that keeps one DropBridge running.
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
const BUNDLE_ID: &str = "io.github.aayushkalikote.dropbridge";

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

/// Homebrew's prefix if this DropBridge was installed with it.
pub fn homebrew() -> Option<PathBuf> {
    brew_prefix(&std::env::current_exe().ok()?.canonicalize().ok()?)
}

/// The installed app's icon file, for dialogs.
pub fn icon() -> Option<PathBuf> {
    let own = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Applications");
    [PathBuf::from("/Applications"), own].map(|d| d.join("DropBridge.app/Contents/Resources/DropBridge.icns")).into_iter().find(|p| p.exists())
}

/// Homebrew's prefix if `exe` is a Homebrew-installed DropBridge (`<prefix>/Cellar/dropbridge/<version>/...`).
fn brew_prefix(exe: &Path) -> Option<PathBuf> {
    let s = exe.to_str()?;
    let i = s.find("/Cellar/dropbridge/")?;
    Some(PathBuf::from(&s[..i]))
}

/// `dropbridge install-app`: adds DropBridge.app.
pub fn install(home: &Path) -> Result<()> {
    let app = write_app(home, Path::new("/Applications"))?;
    println!("Added {}.\nOpen DropBridge from Spotlight or Finder to show its menu.", app.display());
    Ok(())
}

/// Adds or updates DropBridge.app when a Homebrew-installed DropBridge starts. A formula can't do
/// this itself: Homebrew keeps it out of /Applications.
pub fn ensure(home: &Path) {
    if homebrew().is_some() {
        if let Err(e) = write_app(home, Path::new("/Applications")) {
            log::warn!("could not add DropBridge.app: {e:#}");
        }
    }
}

/// Writes the app into `shared` (/Applications), which Finder and Spotlight show, or into
/// ~/Applications if this user may not write there.
fn write_app(home: &Path, shared: &Path) -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    // The stable `bin` link, not the versioned Cellar path that `brew upgrade` removes.
    let target = brew_prefix(&exe).map_or(exe, |p| p.join("bin/dropbridge"));
    let own = home.join("Applications/DropBridge.app");
    let app = shared.join("DropBridge.app");
    match fill(&app, &target) {
        Ok(()) => {
            // Versions before 1.0.1 put it here.
            if is_ours(&own) {
                let _ = std::fs::remove_dir_all(&own);
            }
            Ok(app)
        }
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied) => {
            fill(&own, &target)?;
            Ok(own)
        }
        Err(e) => Err(e),
    }
}

fn fill(app: &Path, target: &Path) -> Result<()> {
    anyhow::ensure!(!app.exists() || is_ours(app), "{} is another app", app.display());
    let contents = app.join("Contents");
    std::fs::create_dir_all(contents.join("MacOS"))?;
    std::fs::create_dir_all(contents.join("Resources"))?;
    put(&contents.join("Info.plist"), info_plist(env!("CARGO_PKG_VERSION")).as_bytes())?;
    put(&contents.join("Resources/DropBridge.icns"), ICON)?;
    let script = contents.join("MacOS/DropBridge");
    put(&script, launcher(target).as_bytes())?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

/// Writes only what changed: this runs at every start.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    std::fs::write(path, bytes)
}

/// Whether `app` is a DropBridge.app written by us.
fn is_ours(app: &Path) -> bool {
    std::fs::read_to_string(app.join("Contents/Info.plist")).is_ok_and(|p| p.contains(BUNDLE_ID))
}

fn launcher(target: &Path) -> String {
    let quoted = target.to_string_lossy().replace('\'', r"'\''");
    format!("#!/bin/sh\n# Opens DropBridge's menu; written by DropBridge.\nexec '{quoted}' menu\n")
}

fn info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key><string>DropBridge</string>
	<key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>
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
    fn app_goes_to_applications() {
        let root = std::env::temp_dir().join(format!("dropbridge-test-app-{}", std::process::id()));
        let (home, shared) = (root.join("home"), root.join("Applications"));
        std::fs::create_dir_all(&shared).unwrap();
        let own = home.join("Applications/DropBridge.app");
        fill(&own, Path::new("/old")).unwrap(); // from an older version

        assert_eq!(write_app(&home, &shared).unwrap(), shared.join("DropBridge.app"));
        assert!(!own.exists(), "the old copy is gone");
        let mode = std::fs::metadata(shared.join("DropBridge.app/Contents/MacOS/DropBridge")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);

        // Someone else's app of that name stays as it is.
        let plist = shared.join("DropBridge.app/Contents/Info.plist");
        std::fs::write(&plist, "other").unwrap();
        assert!(write_app(&home, &shared).is_err());
        assert_eq!(std::fs::read_to_string(&plist).unwrap(), "other");

        // Not allowed to write there: the user's own folder.
        std::fs::remove_dir_all(shared.join("DropBridge.app")).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(write_app(&home, &shared).unwrap(), own);
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn plist_parses() {
        let v: plist::Value = plist::from_bytes(info_plist("1.2.3").as_bytes()).unwrap();
        let d = v.as_dictionary().unwrap();
        assert_eq!(d.get("CFBundleExecutable").and_then(|v| v.as_string()), Some("DropBridge"));
        assert_eq!(d.get("LSUIElement").and_then(|v| v.as_boolean()), Some(true));
    }
}
