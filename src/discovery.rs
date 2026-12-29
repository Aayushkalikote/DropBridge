//! Find Quick Share receivers on the LAN, including "hidden" ones.
//!
//! Phones in Everyone mode still advertise the hidden form (no name) unless a nearby
//! sender triggers them over BLE, which macOS apps can't do. They accept transfers
//! anyway, so hidden devices are reported too, with `name: None` unless they scanned our QR
//! code (see `qr.rs`), which reveals their name. The Wi-Fi router often knows a hidden phone's
//! name too, because Android sends it along when it asks for an address. Devices are keyed by IP:
//! the Quick Share endpoint id rotates every few minutes, the address doesn't.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::Ipv4Addr;
use std::sync::Mutex;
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
/// How often to check that listed phones are still on the Wi-Fi: often while the user looks at
/// them, else seldom, to spare the phones' batteries.
const CHECK_WATCHED: Duration = Duration::from_secs(1);
const CHECK_IDLE: Duration = Duration::from_secs(5);
/// Finder asks each device for its name about every 40 s while its AirDrop window is open.
const WATCHED_FOR: Duration = Duration::from_secs(45);
/// A phone is gone after this many checks in a row without an answer.
const SILENT_MAX: u32 = 4;

/// Addresses that have answered a check, so silence from them means something.
static ANSWERS: Mutex<BTreeSet<Ipv4Addr>> = Mutex::new(BTreeSet::new());
static WATCHED: Mutex<Option<Instant>> = Mutex::new(None);
static REFRESH: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Call when the user is looking at the phones, in the menu or in Finder.
pub fn watched() {
    *WATCHED.lock().unwrap() = Some(Instant::now());
}

/// Asks the network for phones again and checks the listed ones now.
pub fn refresh() {
    REFRESH.notify_one();
}

#[derive(Clone, Debug)]
pub enum Event {
    /// `router_name`: what the router calls the device's IP.
    /// `qr`: the device scanned our QR code and is waiting for us to send.
    Found { ip: Ipv4Addr, name: Option<String>, router_name: Option<String>, addr: String, qr: bool },
    Lost { ip: Ipv4Addr },
}

/// Which address each Quick Share service was last seen at. A phone can have several services at
/// one address while its endpoint id rotates, but a service is only ever at one address.
#[derive(Default)]
struct Seen(HashMap<String, Place>);

struct Place {
    ip: Ipv4Addr,
    /// Every address in the service's last answer.
    addrs: HashSet<Ipv4Addr>,
}

impl Seen {
    /// Notes a service's current addresses. Returns the one to use, and the one it moved away
    /// from if no other service is left there.
    fn resolved(&mut self, service: &str, addrs: HashSet<Ipv4Addr>) -> Option<(Ipv4Addr, Option<Ipv4Addr>)> {
        let old = self.0.get(service);
        // After a move, the old address stays in mdns-sd's cache for a while next to the new one.
        let new = old.and_then(|o| addrs.difference(&o.addrs).next().copied());
        let same = old.map(|o| o.ip).filter(|ip| addrs.contains(ip));
        let ip = new.or(same).or_else(|| addrs.iter().next().copied())?;
        let old = self.0.insert(service.to_string(), Place { ip, addrs });
        Some((ip, old.map(|o| o.ip).filter(|&o| o != ip && !self.in_use(o))))
    }

    /// Forgets a service. Returns its address if no other service is left there.
    fn removed(&mut self, service: &str) -> Option<Ipv4Addr> {
        let ip = self.0.remove(service)?.ip;
        (!self.in_use(ip)).then_some(ip)
    }

    fn in_use(&self, ip: Ipv4Addr) -> bool {
        self.0.values().any(|p| p.ip == ip)
    }
}

/// A phone reported as found, for the checks between mDNS events. A phone that drops off the Wi-Fi
/// can't say goodbye, and mdns-sd keeps it for up to 75 minutes. It also reports nothing when the
/// phone is back within that time, so the last event is kept to be sent again.
struct Listed {
    found: Event,
    away: bool,
    silent: u32,
}

impl Listed {
    /// What to report after a check, if anything changed.
    fn checked(&mut self, ip: Ipv4Addr, reach: Reach) -> Option<Event> {
        self.silent = if reach == Reach::Silent { self.silent + 1 } else { 0 };
        let gone = reach == Reach::Down || self.silent >= SILENT_MAX;
        match (reach, self.away) {
            _ if gone && !self.away => {
                self.away = true;
                Some(Event::Lost { ip })
            }
            (Reach::Up, true) => {
                self.away = false;
                Some(self.found.clone())
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    Up,
    /// The address doesn't answer ARP: nothing has it on this network. Sleeping phones do answer.
    /// macOS only asks again after about 2 minutes, so `Silent` tells sooner.
    Down,
    /// No answer, from a device that has answered before.
    Silent,
    /// No answer, from a device that may just ignore checks.
    Unknown,
}

/// Whether a device has `ip` right now: it answers a ping, or a connection to any port (a refusal
/// is an answer too). Some phones only do one of them in time.
pub async fn reach(ip: Ipv4Addr) -> Reach {
    let answer = async {
        tokio::select! {
            r = verdict(ping(ip)) => r,
            r = verdict(async { tokio::net::TcpStream::connect((ip, 9)).await.map(drop) }) => r,
        }
    };
    // Done before the next tick of CHECK_WATCHED, or every other check would be skipped.
    let answered = tokio::time::timeout(CHECK_WATCHED - Duration::from_millis(100), answer).await;
    let mut answers = ANSWERS.lock().unwrap();
    match answered {
        Ok(Reach::Up) => {
            if answers.insert(ip) {
                log::debug!("{ip} answers checks");
            }
            Reach::Up
        }
        Ok(r) => r,
        Err(_) if answers.contains(&ip) => Reach::Silent,
        Err(_) => Reach::Unknown,
    }
}

/// `Up` or `Down`; never returns if the result says nothing about the device.
async fn verdict(check: impl std::future::Future<Output = std::io::Result<()>>) -> Reach {
    match check.await {
        Ok(()) => Reach::Up,
        Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => Reach::Up,
        Err(e) if e.raw_os_error() == Some(libc::EHOSTDOWN) => Reach::Down,
        Err(_) => std::future::pending().await,
    }
}

/// Sends an ICMP echo request and waits for the reply. macOS allows this without root.
async fn ping(ip: Ipv4Addr) -> std::io::Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    const REQUEST: u8 = 8;
    const REPLY: u8 = 0;
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
    s.connect(&std::net::SocketAddrV4::new(ip, 0).into())?; // only take packets from `ip`
    s.set_nonblocking(true)?;
    let s = tokio::net::UdpSocket::from_std(s.into())?;
    // Type, code, checksum, id and sequence number (0). The checksum of such a packet is the
    // complement of its only non-zero word.
    let sum = (!(u16::from(REQUEST) << 8)).to_be_bytes();
    s.send(&[REQUEST, 0, sum[0], sum[1], 0, 0, 0, 0]).await?;
    let mut buf = [0u8; 128];
    loop {
        let n = s.recv(&mut buf).await?;
        // The reply comes with its IP header.
        let header = usize::from(buf[0] & 0x0f) * 4;
        if buf[..n].get(header) == Some(&REPLY) {
            return Ok(());
        }
    }
}

/// Waits until the device at `ip` is gone. Slower to decide than the list, because a busy
/// transfer can delay answers.
pub async fn gone(ip: Ipv4Addr) {
    let mut silent = 0;
    loop {
        match reach(ip).await {
            Reach::Down => return,
            Reach::Silent => silent += 1,
            _ => silent = 0,
        }
        if silent > SILENT_MAX + 1 {
            return;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

pub fn start(qr: qr::Key) -> Result<mpsc::Receiver<Event>> {
    let daemon = ServiceDaemon::new()?;
    let mut browse = daemon.browse(SERVICE)?;
    let (tx, rx) = mpsc::channel(32);
    tokio::spawn(async move {
        let mut seen = Seen::default();
        let mut leaving: HashMap<Ipv4Addr, Instant> = HashMap::new();
        let mut router_names: HashMap<Ipv4Addr, String> = HashMap::new();
        let mut listed: HashMap<Ipv4Addr, Listed> = HashMap::new();
        let mut checks = tokio::task::JoinSet::new();
        let mut tick = tokio::time::interval(CHECK_WATCHED);
        let mut checked = Instant::now();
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
                        listed.remove(&ip);
                        ANSWERS.lock().unwrap().remove(&ip);
                        if tx.send(Event::Lost { ip }).await.is_err() {
                            return;
                        }
                    }
                    let watched = WATCHED.lock().unwrap().is_some_and(|t| t.elapsed() < WATCHED_FOR);
                    if checks.is_empty() && (watched || checked.elapsed() >= CHECK_IDLE) {
                        checked = Instant::now();
                        for &ip in listed.keys() {
                            checks.spawn(async move { (ip, reach(ip).await) });
                        }
                    }
                    continue;
                }
                _ = REFRESH.notified() => {
                    match daemon.browse(SERVICE) {
                        Ok(b) => browse = b,
                        Err(e) => log::warn!("could not search again: {e}"),
                    }
                    for &ip in listed.keys() {
                        checks.spawn(async move {
                            for _ in 0..SILENT_MAX {
                                let r = reach(ip).await;
                                if r != Reach::Silent {
                                    return (ip, r);
                                }
                            }
                            (ip, Reach::Down)
                        });
                    }
                    continue;
                }
                Some(Ok((ip, reach))) = checks.join_next() => {
                    if let Some(ev) = listed.get_mut(&ip).and_then(|l| l.checked(ip, reach)) {
                        log::debug!("{ip} is {}", if reach == Reach::Up { "back" } else { "gone from the Wi-Fi" });
                        if tx.send(ev).await.is_err() {
                            return;
                        }
                    }
                    continue;
                }
            };
            let out = match ev {
                ServiceEvent::ServiceResolved(info) => {
                    let addrs: HashSet<Ipv4Addr> = info.get_addresses_v4().into_iter().copied().collect();
                    if local_ipv4s().iter().any(|ip| addrs.contains(ip)) {
                        continue; // our own Quick Share receiver
                    }
                    let n = info.get_property_val_str("n");
                    if n.is_some_and(is_computer) {
                        // PCs and Macs running Quick Share apps; Macs already show in AirDrop.
                        log::debug!("skipping computer {} at {addrs:?}", info.get_fullname());
                        continue;
                    }
                    let (name, scanned) = n.map(|n| endpoint(n, &qr)).unwrap_or_default();
                    let Some((ip, moved_from)) = seen.resolved(info.get_fullname(), addrs) else { continue };
                    leaving.remove(&ip);
                    if let Some(old) = moved_from {
                        // No grace period: the phone is known to be somewhere else now.
                        log::debug!("{} moved from {old} to {ip}", info.get_fullname());
                        leaving.remove(&old);
                        router_names.remove(&old);
                        listed.remove(&old);
                        ANSWERS.lock().unwrap().remove(&old);
                        if tx.send(Event::Lost { ip: old }).await.is_err() {
                            return;
                        }
                    }
                    if !router_names.contains_key(&ip) {
                        if let Some(n) = router_name(ip).await {
                            router_names.insert(ip, n);
                        }
                    }
                    let router_name = router_names.get(&ip).cloned();
                    let found = Event::Found { ip, name, router_name, addr: format!("{ip}:{}", info.get_port()), qr: scanned };
                    // A search repeats what mdns-sd remembers, also phones that are gone: those come
                    // back once they answer a check.
                    let away = listed.get(&ip).is_some_and(|l| l.away) && ANSWERS.lock().unwrap().contains(&ip);
                    listed.insert(ip, Listed { found: found.clone(), away, silent: 0 });
                    if away {
                        continue;
                    }
                    found
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    // None: the device re-advertised under a new endpoint id.
                    if let Some(ip) = seen.removed(&fullname) {
                        leaving.insert(ip, Instant::now());
                    }
                    continue;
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
pub async fn router_name(ip: Ipv4Addr) -> Option<String> {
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
    use super::{device_name, endpoint, is_computer, Event, Listed, Reach, Seen, SILENT_MAX};
    use crate::qr;
    use base64::Engine;

    const A: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 0, 78);
    const B: std::net::Ipv4Addr = std::net::Ipv4Addr::new(192, 168, 0, 136);

    #[test]
    fn moved_phone_leaves_its_old_address() {
        let mut seen = Seen::default();
        assert_eq!(seen.resolved("x", [A].into()), Some((A, None)));
        // The old address is still cached next to the new one.
        assert_eq!(seen.resolved("x", [A, B].into()), Some((B, Some(A))));
        assert_eq!(seen.resolved("x", [A, B].into()), Some((B, None)), "stays at the new one");
        assert_eq!(seen.resolved("x", [B].into()), Some((B, None)));
        assert_eq!(seen.removed("x"), Some(B));
        assert!(!seen.in_use(A) && !seen.in_use(B));
        // Without the old address in the answer.
        seen.resolved("x", [A].into());
        assert_eq!(seen.resolved("x", [B].into()), Some((B, Some(A))));
    }

    #[test]
    fn address_stays_while_another_service_is_there() {
        let mut seen = Seen::default();
        seen.resolved("old id", [A].into());
        seen.resolved("new id", [A].into());
        assert_eq!(seen.removed("old id"), None);
        assert_eq!(seen.removed("old id"), None, "unknown service");
        seen.resolved("third id", [A].into());
        assert_eq!(seen.resolved("new id", [B].into()), Some((B, None)));
        assert_eq!(seen.removed("third id"), Some(A));
        assert_eq!(seen.resolved("no address", [].into()), None);
    }

    #[test]
    fn missing_phone_leaves_and_comes_back() {
        let found = Event::Found { ip: A, name: Some("Pixel".into()), router_name: None, addr: format!("{A}:1"), qr: false };
        let mut l = Listed { found, away: false, silent: 0 };
        assert!(l.checked(A, Reach::Up).is_none());
        assert!(l.checked(A, Reach::Unknown).is_none(), "no answer in time proves nothing");
        assert!(matches!(l.checked(A, Reach::Down), Some(Event::Lost { ip: A })));
        assert!(l.checked(A, Reach::Down).is_none(), "reported once");
        assert!(l.checked(A, Reach::Unknown).is_none());
        assert!(matches!(l.checked(A, Reach::Up), Some(Event::Found { ip: A, .. })));
        assert!(l.checked(A, Reach::Up).is_none());
        // Off the Wi-Fi, but macOS still remembers its address.
        for _ in 1..SILENT_MAX {
            assert!(l.checked(A, Reach::Silent).is_none());
        }
        assert!(l.checked(A, Reach::Up).is_none(), "an answer starts the count again");
        for _ in 1..SILENT_MAX {
            assert!(l.checked(A, Reach::Silent).is_none());
        }
        assert!(matches!(l.checked(A, Reach::Silent), Some(Event::Lost { ip: A })));
        assert!(l.checked(A, Reach::Silent).is_none(), "reported once");
        assert!(matches!(l.checked(A, Reach::Up), Some(Event::Found { ip: A, .. })));
    }

    #[tokio::test]
    async fn ping_gets_an_answer() {
        let reply = super::ping(std::net::Ipv4Addr::LOCALHOST);
        tokio::time::timeout(std::time::Duration::from_secs(2), reply).await.expect("no reply").unwrap();
    }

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
