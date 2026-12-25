//! Find Quick Share receivers on the LAN, including "hidden" ones.
//!
//! Phones in Everyone mode still advertise the hidden form (no name) unless a nearby
//! sender triggers them over BLE, which macOS apps can't do. They accept transfers
//! anyway, so hidden devices are reported too, with `name: None` unless they scanned our QR
//! code (see `qr.rs`), which reveals their name. The Wi-Fi router often knows a hidden phone's
//! name too, because Android sends it along when it asks for an address. Devices are keyed by IP:
//! the Quick Share endpoint id rotates every few minutes, the address doesn't.

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use anyhow::Result;
use base64::Engine;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use tokio::sync::mpsc;

use crate::qr;

const SERVICE: &str = "_FC9F5ED42C8A._tcp.local.";
/// Devices drop and re-add their advertisement when the endpoint id rotates; only report
/// them gone if they stay gone this long, so the AirDrop entry doesn't flicker.
const LOST_GRACE: Duration = Duration::from_secs(30);
/// Routers answer within milliseconds; don't hold up discovery for one that doesn't.
const ROUTER_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub enum Event {
    /// `router_name`: what the router calls a device that sent no `name`.
    /// `qr`: the device scanned our QR code and is waiting for us to send.
    Found { ip: Ipv4Addr, name: Option<String>, router_name: Option<String>, addr: String, qr: bool },
    Lost { ip: Ipv4Addr },
}

pub fn start(qr: qr::Key) -> Result<mpsc::Receiver<Event>> {
    let daemon = ServiceDaemon::new()?;
    let browse = daemon.browse(SERVICE)?;
    let (tx, rx) = mpsc::channel(32);
    tokio::spawn(async move {
        let _daemon = daemon; // keep browsing alive
        let mut by_ip: HashMap<Ipv4Addr, HashSet<String>> = HashMap::new();
        let mut leaving: HashMap<Ipv4Addr, Instant> = HashMap::new();
        let mut router_names: HashMap<Ipv4Addr, String> = HashMap::new();
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            let ev = tokio::select! {
                ev = browse.recv_async() => match ev {
                    Ok(ev) => ev,
                    Err(_) => return,
                },
                _ = tick.tick() => {
                    let gone: Vec<_> = leaving.iter().filter(|(_, t)| t.elapsed() >= LOST_GRACE).map(|(ip, _)| *ip).collect();
                    for ip in gone {
                        leaving.remove(&ip);
                        router_names.remove(&ip); // the address may go to another device
                        if tx.send(Event::Lost { ip }).await.is_err() {
                            return;
                        }
                    }
                    continue;
                }
            };
            let out = match ev {
                ServiceEvent::ServiceResolved(info) => {
                    let Some(ip) = info.get_addresses_v4().into_iter().next().copied() else { continue };
                    if local_ipv4s().contains(&ip) {
                        continue; // our own Quick Share receiver
                    }
                    let n = info.get_property_val_str("n");
                    if n.is_some_and(is_computer) {
                        // PCs and Macs running Quick Share apps; Macs already show in AirDrop.
                        log::debug!("skipping computer {} at {ip}", info.get_fullname());
                        continue;
                    }
                    let (name, scanned) = n.map(|n| endpoint(n, &qr)).unwrap_or_default();
                    by_ip.entry(ip).or_default().insert(info.get_fullname().to_string());
                    leaving.remove(&ip);
                    if name.is_none() && !router_names.contains_key(&ip) {
                        if let Some(n) = router_name(ip).await {
                            router_names.insert(ip, n);
                        }
                    }
                    let router_name = if name.is_none() { router_names.get(&ip).cloned() } else { None };
                    Event::Found { ip, name, router_name, addr: format!("{ip}:{}", info.get_port()), qr: scanned }
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    let Some(ip) = by_ip.iter_mut().find_map(|(ip, names)| names.remove(&fullname).then_some(*ip)) else {
                        continue;
                    };
                    if !by_ip[&ip].is_empty() {
                        continue; // the device re-advertised under a new endpoint id
                    }
                    by_ip.remove(&ip);
                    leaving.insert(ip, Instant::now());
                    continue
                }
                _ => continue,
            };
            if tx.send(out).await.is_err() {
                return;
            }
        }
    });
    Ok(rx)
}

/// Device type 3 (laptop/desktop) in bits 1..3 of the endpoint info's first byte.
fn is_computer(n: &str) -> bool {
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n.trim_end_matches('='));
    b.ok().and_then(|b| b.first().copied()).is_some_and(|f| (f >> 1) & 7 == 3)
}

/// Name, and whether the device scanned our QR code, from the base64url endpoint info.
/// Byte 0: flags (0x10 = hidden), bytes 1..17: salt + encrypted key, then for visible devices a
/// length-prefixed name, then TLV records (type, length, value). Type 1 is the QR code record:
/// a visible device puts our advertising token there, a hidden one its name, encrypted.
fn endpoint(n: &str, qr: &qr::Key) -> (Option<String>, bool) {
    let parse = || {
        let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n.trim_end_matches('=')).ok()?;
        let mut rest = b.get(17..)?;
        let mut name = None;
        if b[0] & 0x10 == 0 {
            let (&len, tail) = rest.split_first()?;
            name = String::from_utf8(tail.get(..len as usize)?.to_vec()).ok().filter(|n| !n.is_empty());
            rest = &tail[len as usize..];
        }
        while let [t, len, tail @ ..] = rest {
            let Some(value) = tail.get(..*len as usize) else { break };
            if *t == 1 {
                if value == qr.token() {
                    return Some((name, true));
                }
                let hidden = qr.name(value);
                let ours = hidden.is_some();
                return Some((name.or(hidden), ours));
            }
            rest = &tail[value.len()..];
        }
        Some((name, false))
    };
    parse().unwrap_or_default()
}

/// Asks the network's DNS server, usually the router, for the name of `ip`.
async fn router_name(ip: Ipv4Addr) -> Option<String> {
    let lookup = tokio::task::spawn_blocking(move || reverse_dns(ip));
    device_name(&tokio::time::timeout(ROUTER_TIMEOUT, lookup).await.ok()?.ok()??, ip)
}

fn reverse_dns(ip: Ipv4Addr) -> Option<String> {
    let addr = socket2::SockAddr::from(std::net::SocketAddrV4::new(ip, 0));
    let mut host = [0u8; libc::NI_MAXHOST as usize];
    // SAFETY: addr is valid for addr.len() bytes, and at most host.len() bytes are written.
    let rc = unsafe {
        libc::getnameinfo(
            addr.as_ptr().cast(),
            addr.len(),
            host.as_mut_ptr().cast(),
            host.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            libc::NI_NAMEREQD,
        )
    };
    if rc != 0 {
        return None;
    }
    Some(std::ffi::CStr::from_bytes_until_nul(&host).ok()?.to_str().ok()?.to_string())
}

/// "Galaxy-A56.fritz.box" -> "Galaxy A56"; None for names that don't tell phones apart, such as
/// "android-1a2b3c", "PC-192-168-178-20" or a bare MAC address.
fn device_name(host: &str, ip: Ipv4Addr) -> Option<String> {
    let label = host.split('.').next()?;
    let words: Vec<&str> = label.split(['-', '_']).filter(|w| !w.is_empty()).collect();
    let first = words.first()?.to_ascii_lowercase();
    let generic = ["android", "client", "device", "dhcp", "host", "unknown"].contains(&first.as_str())
        || label.contains(&ip.to_string().replace('.', "-"))
        || label.bytes().all(|b| b.is_ascii_digit())
        || (label.len() == 12 && label.bytes().all(|b| b.is_ascii_hexdigit()));
    if generic {
        return None;
    }
    if label.bytes().any(|b| b.is_ascii_uppercase()) {
        return Some(words.join(" "));
    }
    // getnameinfo on macOS returns names in lower case.
    let mut name = words.join(" ");
    for i in 0..name.len() {
        if i == 0 || name.as_bytes()[i - 1] == b' ' {
            if let Some(c) = name.get_mut(i..i + 1) {
                c.make_ascii_uppercase();
            }
        }
    }
    Some(name)
}

pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    // SAFETY: standard getifaddrs walk; the list is freed before returning.
    unsafe {
        let mut ifs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifs) != 0 {
            return out;
        }
        let mut cur = ifs;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && (*ifa.ifa_addr).sa_family as i32 == libc::AF_INET {
                let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                out.push(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifs);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{device_name, endpoint, is_computer};
    use crate::qr;
    use base64::Engine;

    #[test]
    fn hidden_endpoint_has_no_name() {
        // Captured from a Galaxy A56 in Everyone mode with the screen off.
        assert_eq!(endpoint("MrBfzSJmz0QMn60JuiT_f9k", &qr::tests::key()), (None, false));
    }

    #[test]
    fn hidden_endpoint_with_qr_record() {
        let k = qr::tests::key();
        let mut b = vec![0x32u8]; // hidden phone
        b.extend([0u8; 16]);
        b.extend([2, 1, 1]); // vendor id record, skipped
        let record = qr::tests::encrypt(&k, b"Galaxy A56");
        b.extend([1, record.len() as u8]);
        b.extend(&record);
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b);
        assert_eq!(endpoint(&n, &k), (Some("Galaxy A56".into()), true));
        // Cut short: no panic, no name.
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b[..b.len() - 5]);
        assert_eq!(endpoint(&n, &k), (None, false));
        // Someone else's QR code: not ours, no name.
        let other = qr::tests::encrypt(&qr::tests::other_key(), b"Galaxy A56");
        let mut b = b[..20].to_vec();
        b.extend([1, other.len() as u8]);
        b.extend(&other);
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b);
        assert_eq!(endpoint(&n, &k), (None, false));
    }

    #[test]
    fn skips_computers_only() {
        assert!(!is_computer("MrBfzSJmz0QMn60JuiT_f9k")); // hidden Galaxy A56: phone
        let enc = |f: u8| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([f; 18]);
        assert!(is_computer(&enc(3 << 1)));
        assert!(!is_computer(&enc(1 << 1)));
    }

    #[test]
    fn router_names() {
        let name = |host| device_name(host, [192, 168, 178, 20].into());
        assert_eq!(name("Galaxy-A56.fritz.box").as_deref(), Some("Galaxy A56"));
        assert_eq!(name("pixel-9").as_deref(), Some("Pixel 9"));
        assert_eq!(name("élodie-s23").as_deref(), Some("élodie S23")); // not ASCII: no panic
        for generic in ["", "Android.lan", "android-1a2b3c4d5e6f", "PC-192-168-178-20.fritz.box", "192.168.178.20", "1a2b3c4d5e6f"] {
            assert_eq!(name(generic), None, "{generic}");
        }
    }

    #[test]
    fn visible_endpoint_name() {
        let mut b = vec![0x06u8];
        b.extend([0u8; 16]);
        b.push(6);
        b.extend(b"Pixel9");
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b);
        assert_eq!(endpoint(&n, &qr::tests::key()), (Some("Pixel9".into()), false));
        // Visible device that scanned our code: the record is our advertising token.
        let k = qr::tests::key();
        b.extend([1, 16]);
        b.extend(k.token());
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&b);
        assert_eq!(endpoint(&n, &k), (Some("Pixel9".into()), true));
    }
}
