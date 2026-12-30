//! Tells the user when a newer release is out, and installs it from the menu with Homebrew,
//! which only upgrades when asked.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};

const LATEST: &str = "https://github.com/Aayushkalikote/dropbridge/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const EVERY: Duration = Duration::from_secs(3600);
/// Opening the menu checks too, but not more often than this.
const MIN_GAP: Duration = Duration::from_secs(5 * 60);

static MENU_OPENED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// The menu was opened: look for a new version now.
pub fn check_soon() {
    MENU_OPENED.notify_one();
}

/// Newest release version if it is newer than this build. GitHub redirects the "latest" page
/// to `.../releases/tag/vX.Y.Z`, which skips pre-releases and needs no API token.
pub async fn available() -> Option<String> {
    let out = tokio::process::Command::new("/usr/bin/curl")
        .args(["-fsS", "--max-time", "20", "-o", "/dev/null", "-w", "%{redirect_url}", LATEST])
        .output()
        .await
        .ok()?;
    let url = String::from_utf8(out.stdout).ok()?;
    let latest = url.trim().rsplit_once("/tag/v")?.1.to_string();
    newer(&latest, CURRENT).then_some(latest)
}

fn newer(latest: &str, current: &str) -> bool {
    let parse = |v: &str| v.split('.').map(|p| p.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    matches!((parse(latest), parse(current)), (Some(l), Some(c)) if l > c)
}

/// Upgrades the DropBridge installed under Homebrew's `prefix`. Takes a while; the new version runs
/// after a restart. Homebrew's output goes to the service's log.
pub fn upgrade(prefix: &Path) -> Result<()> {
    let brew = |args: &[&str]| {
        Command::new(prefix.join("bin/brew")).args(args).env("HOMEBREW_NO_ASK", "1").stdin(Stdio::null()).status().context("running brew")
    };
    // Also fails when an unrelated tap can't update, so only the version check below decides.
    brew(&["update"])?;
    ensure!(brew(&["upgrade", "dropbridge"])?.success(), "brew upgrade failed");
    let out = Command::new(prefix.join("bin/dropbridge")).arg("--version").output()?;
    let version = String::from_utf8_lossy(&out.stdout).trim().trim_start_matches("dropbridge ").to_string();
    ensure!(newer(&version, CURRENT), "Homebrew still has version {version}");
    Ok(())
}

/// Checks a minute after start, then hourly and when the menu opens; asks once per new version (`seen` remembers it).
pub async fn watch(seen: PathBuf) {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(60), EVERY);
    let mut last: Option<Instant> = None;
    loop {
        let in_menu = tokio::select! {
            _ = tick.tick() => false,
            _ = MENU_OPENED.notified() => true,
        };
        if last.is_some_and(|t| t.elapsed() < MIN_GAP) {
            continue;
        }
        last = Some(Instant::now());
        let Some(v) = available().await else { continue };
        crate::menu::set_update(v.clone());
        // The open menu shows the update itself.
        if in_menu || std::fs::read_to_string(&seen).ok().as_deref() == Some(v.as_str()) {
            continue;
        }
        log::info!("DropBridge {v} is available (running {CURRENT})");
        let update = match crate::app::homebrew() {
            Some(prefix) => match ask(&v).await {
                Some(yes) => yes.then_some(prefix),
                None => continue, // not answered: ask again at the next check
            },
            None => {
                crate::notify("DropBridge", &format!("Version {v} is available.")).await;
                None
            }
        };
        let _ = std::fs::write(&seen, &v);
        if let Some(prefix) = update {
            crate::menu::start_upgrade(prefix);
        }
    }
}

/// Update/Later dialog; notifications sent by osascript can't have buttons. None: it was not answered.
async fn ask(version: &str) -> Option<bool> {
    let icon = crate::app::icon();
    let with_icon = if icon.is_some() { "with icon (POSIX file (item 2 of argv))" } else { "" };
    let dialog = format!(
        r#"display dialog (item 1 of argv) with title "DropBridge" {with_icon} buttons {{"Later", "Update"}} default button "Update""#
    );
    let out = tokio::process::Command::new("/usr/bin/osascript")
        .args(["-e", "on run argv", "-e", &dialog, "-e", "end run"])
        .arg(format!("DropBridge {version} is available.\n\nUpdating can take a minute. DropBridge restarts when done."))
        .args(icon)
        .kill_on_drop(true) // no dialog left behind after a restart
        .output()
        .await
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).contains("button returned:Update"))
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn compares_versions_numerically() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("0.2.0-beta", "0.1.0"), "pre-releases are not offered");
        assert!(!newer("", "0.1.0"));
    }
}
