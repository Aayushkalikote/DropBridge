//! Android -> Mac: ask before accepting, then show, copy or open what arrived.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use rqs_lib::channel::{ChannelAction, ChannelDirection, ChannelMessage, TransferType};
use rqs_lib::{DeviceType, State};
use tokio::io::AsyncWriteExt;
use tokio::sync::{broadcast, mpsc};

use crate::{menu, notify, settings};

/// Longest file list and text preview the dialog shows.
const LIST_MAX: usize = 10;
const TEXT_MAX: usize = 300;

/// What the user picked for an accepted transfer.
#[derive(Default)]
struct Pick {
    /// "Accept & Show" / "Accept & Open".
    show: bool,
    /// Where the first file will be saved, to reveal it in Finder.
    first: Option<PathBuf>,
}

pub async fn run(msgs: broadcast::Sender<ChannelMessage>, learn: mpsc::Sender<(Ipv4Addr, String)>) {
    let mut rx = msgs.subscribe();
    // Ids being asked about or accepted; consent messages repeat while the dialog is open.
    let picks: Arc<Mutex<HashMap<String, Option<Pick>>>> = Arc::default();
    loop {
        let m = match rx.recv().await {
            Ok(m) => m,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => return,
        };
        if m.direction != ChannelDirection::LibToFront || m.rtype != Some(TransferType::Inbound) {
            continue;
        }
        let meta = m.meta.clone().unwrap_or_default();
        let from = meta.source.as_ref().map_or("A device".to_string(), |s| s.name.clone());
        // Inbound ids are the sender's "ip:port"; a sender always includes its name.
        // Computers are skipped: they never show in AirDrop, and their name would stick to the IP.
        if let (Some(src), Some(Ok(ip))) = (&meta.source, m.id.split(':').next().map(str::parse)) {
            if src.device_type != DeviceType::Laptop {
                let _ = learn.try_send((ip, src.name.clone()));
            }
        }
        match m.state {
            Some(State::WaitingForUserConsent) => {
                // Keep an earlier answer: consent messages can repeat after it.
                if let std::collections::hash_map::Entry::Vacant(e) = picks.lock().unwrap().entry(m.id.clone()) {
                    e.insert(None);
                    tokio::spawn(consent(msgs.clone(), picks.clone(), m, from));
                }
            }
            Some(State::Finished) => {
                let pick = picks.lock().unwrap().remove(&m.id).flatten().unwrap_or_default();
                finished(&m, &from, pick).await;
            }
            Some(State::Rejected | State::Cancelled | State::Disconnected) => {
                picks.lock().unwrap().remove(&m.id);
            }
            _ => {}
        }
    }
}

async fn consent(
    msgs: broadcast::Sender<ChannelMessage>,
    picks: Arc<Mutex<HashMap<String, Option<Pick>>>>,
    m: ChannelMessage,
    from: String,
) {
    let (id, meta) = (m.id.clone(), m.meta.clone().unwrap_or_default());
    let files = meta.files.clone().unwrap_or_default();
    let answer = if let Some(bad) = files.iter().find(|f| !safe_name(f)) {
        // rqs_lib joins the name onto the download folder unchecked: "/x" or "../x" would land outside it.
        log::warn!("declined a transfer from {from}: unsafe file name {bad:?}");
        notify("Quick Share", &format!("Declined a file from {from}: its name is unsafe")).await;
        None
    } else if settings::get().auto_accept {
        Some(false)
    } else {
        let answer = ask(&consent_text(&from, &m), !files.is_empty()).await;
        if answer.is_none() {
            menu::record(&files, &from, false, "Declined");
        }
        answer
    };
    if let Some(show) = answer {
        let first = meta.destination.as_deref().zip(files.first()).map(|(dir, f)| saved_path(Path::new(dir), f));
        picks.lock().unwrap().insert(id.clone(), Some(Pick { show, first }));
    }
    let action = if answer.is_some() { ChannelAction::AcceptTransfer } else { ChannelAction::RejectTransfer };
    let _ = msgs.send(ChannelMessage { id, direction: ChannelDirection::FrontToLib, action: Some(action), ..Default::default() });
}

async fn finished(m: &ChannelMessage, from: &str, pick: Pick) {
    let meta = m.meta.clone().unwrap_or_default();
    if let Some(text) = &meta.text_payload {
        // shortcut: rqs_lib doesn't export TextPayloadType, so match its Debug name; use the type if it ever does.
        let kind = meta.text_type.as_ref().map(|t| format!("{t:?}")).unwrap_or_default();
        match kind.as_str() {
            "Wifi" => {
                let ssid = meta.text_description.clone().unwrap_or_default();
                copy(wifi_password(text, &ssid)).await;
                menu::record(&[format!("Wi-Fi password for {ssid}")], from, false, "Copied");
                notify("Quick Share", &format!("Password for Wi-Fi \"{ssid}\" from {from} copied")).await;
            }
            "Url" => {
                copy(text).await;
                menu::record(&[short(text, 80)], from, false, "Copied");
                notify("Quick Share", &format!("Link from {from} copied: {}", short(text, 80))).await;
                if pick.show && is_web_link(text) {
                    open(&[text.trim()]).await;
                }
            }
            _ => {
                copy(text).await;
                menu::record(&["Text".into()], from, false, "Copied");
                notify("Quick Share", &format!("Text from {from} copied")).await;
            }
        }
        return;
    }
    let files = meta.files.clone().unwrap_or_default();
    menu::record(&files, from, false, "Received");
    notify("Quick Share", &received_text(&files, from)).await;
    if pick.show {
        match pick.first.filter(|p| p.exists()) {
            Some(p) => open(&["-R", &p.to_string_lossy()]).await,
            None => {
                if let Some(dir) = &meta.destination {
                    open(&[dir]).await;
                }
            }
        }
    }
}

/// A Quick Share file name that stays inside the download folder.
fn safe_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.chars().any(|c| c == '/' || c.is_control())
}

/// Where rqs_lib saves `name`: it prefixes "1_", "2_", ... while the name is taken.
fn saved_path(dir: &Path, name: &str) -> PathBuf {
    let mut p = dir.join(name);
    let mut n = 1;
    while p.exists() {
        p = dir.join(format!("{n}_{name}"));
        n += 1;
    }
    p
}

fn consent_text(from: &str, m: &ChannelMessage) -> String {
    let meta = m.meta.clone().unwrap_or_default();
    let pin = meta.pin_code.as_deref().unwrap_or_default();
    let what = match &meta.files {
        Some(files) if !files.is_empty() => {
            let mut list: Vec<String> = files.iter().take(LIST_MAX).map(|f| short(f, 60)).collect();
            if files.len() > LIST_MAX {
                list.push(format!("…and {} more", files.len() - LIST_MAX));
            }
            format!("{} file(s):\n\n{}", files.len(), list.join("\n"))
        }
        // rqs_lib only says whether it is a link, text or Wi-Fi once it has arrived.
        _ => format!("a link, text or Wi-Fi network:\n\n{}", short(meta.text_description.as_deref().unwrap_or_default(), TEXT_MAX)),
    };
    format!("{from} wants to send you {what}\n\nPIN: {pin}")
}

fn received_text(files: &[String], from: &str) -> String {
    match files {
        [] => format!("Received from {from}"),
        [one] => format!("Received {one} from {from}"),
        [first, rest @ ..] => format!("Received {first} and {} more from {from}", rest.len()),
    }
}

/// rqs_lib hands over a Wi-Fi share as "<ssid>: <payload>", where the payload is the start of a
/// WifiCredentials protobuf (0x0A, length byte, password) trimmed of whitespace.
fn wifi_password<'a>(text: &'a str, ssid: &str) -> &'a str {
    let rest = text.strip_prefix(&format!("{ssid}: ")).unwrap_or(text);
    match rest.as_bytes().first() {
        Some(&len) if len < 0x80 && len as usize == rest.len() - 1 => &rest[1..],
        _ => rest,
    }
}

fn is_web_link(s: &str) -> bool {
    let s = s.trim().to_ascii_lowercase();
    s.starts_with("https://") || s.starts_with("http://")
}

fn short(s: &str, max: usize) -> String {
    let s: String = s.chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect();
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

/// Accept/Decline dialog; text is passed as an argument so it needs no escaping.
/// None: declined. Some(true): "Accept & Show"/"Accept & Open".
async fn ask(text: &str, files: bool) -> Option<bool> {
    let extra = if files { "Accept & Show" } else { "Accept & Open" };
    let dialog = format!(
        r#"display dialog (item 1 of argv) with title "Quick Share" buttons {{"Decline", "{extra}", "Accept"}} default button "Accept" giving up after 60"#
    );
    let out = tokio::process::Command::new("/usr/bin/osascript").args(["-e", "on run argv", "-e", &dialog, "-e", "end run", text]).output().await;
    let out = String::from_utf8_lossy(&out.ok()?.stdout).into_owned();
    if out.contains(&format!("button returned:{extra}")) {
        Some(true)
    } else if out.contains("button returned:Accept") {
        Some(false)
    } else {
        None
    }
}

async fn copy(text: &str) {
    // launchd starts the service without LANG, and pbcopy would then mangle non-ASCII text.
    let child = tokio::process::Command::new("/usr/bin/pbcopy").env("LANG", "en_US.UTF-8").stdin(Stdio::piped()).spawn();
    match child {
        Ok(mut c) => {
            if let Some(mut stdin) = c.stdin.take() {
                let _ = stdin.write_all(text.as_bytes()).await;
            }
            let _ = c.wait().await;
        }
        Err(e) => log::warn!("pbcopy: {e}"),
    }
}

async fn open(args: &[&str]) {
    let _ = tokio::process::Command::new("/usr/bin/open").args(args).status().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsafe_names_are_caught() {
        for ok in ["photo.jpg", ".hidden", "a..b", "日本.txt", "a:b"] {
            assert!(safe_name(ok), "{ok:?}");
        }
        for bad in ["", ".", "..", "../x", "/etc/x", "a/b", "a\0b", "a\nb"] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn wifi_password_drops_the_protobuf_length() {
        assert_eq!(wifi_password("Home: \x07hunter2", "Home"), "hunter2");
        assert_eq!(wifi_password("Home: (0123456789012345678901234567890123456789", "Home"), "0123456789012345678901234567890123456789");
        assert_eq!(wifi_password("Cafe: Net: secret", "Cafe: Net"), "secret"); // length byte already trimmed
    }

    #[test]
    fn texts() {
        assert_eq!(received_text(&["a.jpg".into(), "b".into(), "c".into()], "Pixel"), "Received a.jpg and 2 more from Pixel");
        assert_eq!(received_text(&["a.jpg".into()], "Pixel"), "Received a.jpg from Pixel");
        assert_eq!(short("abcdef", 3), "abc…");
        assert!(is_web_link(" HTTPS://x.org "));
        assert!(!is_web_link("file:///etc/passwd"));
        let dir = std::env::temp_dir().join(format!("dropbridge-test-saved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(saved_path(&dir, "a.txt"), dir.join("1_a.txt"));
        assert_eq!(saved_path(&dir, "b.txt"), dir.join("b.txt"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
