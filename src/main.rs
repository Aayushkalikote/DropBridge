//! dropbridge: Android phones (Quick Share) appear in macOS AirDrop, and the Mac
//! appears in Android's Quick Share sheet.

mod airdrop;
mod app;
mod archive;
mod bonjour;
mod discovery;
mod inbound;
mod menu;
mod names;
mod qr;
mod settings;
mod tls;
mod update;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use rqs_lib::channel::{ChannelDirection, ChannelMessage};
use rqs_lib::{OutboundPayload, SendInfo, State, Visibility, RQS};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

/// TXT flags sharingd accepts for a non-Apple receiver: OpenDrop's default (0x88) plus
/// SUPPORTS_URL (0x01). Without it a shared link is announced as a .webloc that is never uploaded.
const AIRDROP_FLAGS: u32 = 0x89;
/// How long Finder may wait for the phone's owner to accept.
const SEND_TIMEOUT: Duration = Duration::from_secs(600);

const USAGE: &str = "\
dropbridge: show Android phones in macOS AirDrop, and receive Quick Share on this Mac

USAGE: dropbridge [--auto-accept] [--download-dir <path>] [--test-peer]
       dropbridge doctor      check the setup and list Quick Share devices in reach
       dropbridge qr [<file>...]
                              show a QR code to scan on a phone that doesn't show up in AirDrop;
                              with files, send them as soon as the phone has scanned it
       dropbridge menu        show the menu bar icon and open the menu (starts DropBridge if needed)
       dropbridge install-app add DropBridge.app to Applications (Homebrew installs do this on their own)

  --auto-accept          accept incoming Quick Share files without asking
  --download-dir <path>  where incoming files go (default: ~/Downloads)
  --test-peer            also show a \"dropbridge test\" device in AirDrop that saves
                         what you drop on it to the download folder (checks the AirDrop half)

The menu bar icon changes the same settings; options given here win for this run.

The phone must be on the same Wi-Fi as this Mac with Quick Share visible to Everyone.";

struct Options {
    doctor: bool,
    qr: bool,
    menu: bool,
    install_app: bool,
    /// `qr <file>...`: what to send to the phone that scans the code.
    files: Vec<PathBuf>,
    auto_accept: bool,
    download_dir: Option<PathBuf>,
    test_peer: bool,
}

fn parse_args() -> Result<Options> {
    let mut o = Options { doctor: false, qr: false, menu: false, install_app: false, files: Vec::new(), auto_accept: false, download_dir: None, test_peer: false };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "doctor" => o.doctor = true,
            "qr" => o.qr = true,
            "menu" => o.menu = true,
            "install-app" => o.install_app = true,
            "--auto-accept" => o.auto_accept = true,
            "--test-peer" => o.test_peer = true,
            "--download-dir" => o.download_dir = Some(args.next().context("--download-dir needs a path")?.into()),
            "-V" | "--version" => {
                println!("dropbridge {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            file if o.qr && !file.starts_with('-') => o.files.push(file.into()),
            other => bail!("unknown argument {other:?}\n\n{USAGE}"),
        }
    }
    Ok(o)
}

/// One Android device shown in AirDrop.
struct Peer {
    name: String,
    /// `name` without the number `distinct_name` may have added.
    base: String,
    /// What the router calls it.
    router_name: Option<String>,
    addr: Arc<Mutex<String>>,
    _ad: bonjour::Advertisement,
    server: JoinHandle<()>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn main() -> Result<()> {
    let opts = parse_args()?;
    if std::env::var_os("RUST_LOG").is_none() {
        // `qr` starts rqs invisible, which makes mdns_sd log a harmless "cannot find such service".
        let mdns = if opts.qr { "off" } else { "error" };
        std::env::set_var("RUST_LOG", format!("info,rqs_lib=warn,mdns_sd={mdns}"));
    }
    tracing_subscriber::fmt::init();

    let home = PathBuf::from(std::env::var_os("HOME").context("HOME not set")?);
    let support = home.join("Library/Application Support/dropbridge");
    let rt = tokio::runtime::Runtime::new()?;
    let qr = qr::load(&support)?;
    if opts.qr {
        return rt.block_on(show_qr(qr, opts.files));
    }
    if opts.doctor {
        return rt.block_on(doctor(names::Names::load(support.join("names.tsv")), qr));
    }
    std::fs::create_dir_all(&support)?;
    settings::load(support.join("settings"));
    if opts.install_app {
        return app::install(&home);
    }
    if opts.menu {
        return app::show_menu(&support);
    }
    // `dropbridge menu` signals SIGUSR1, which would kill this process before serve() handles it.
    // SAFETY: setting a signal to ignored; tokio's handler replaces it later.
    unsafe { libc::signal(libc::SIGUSR1, libc::SIG_IGN) };
    // Held for the life of the process (main never returns); closes on exec for restarts.
    let Some(_lock) = app::claim(&support)? else {
        let pid = app::running(&support).map_or_else(String::new, |p| format!(" (pid {p})"));
        bail!("DropBridge is already running{pid}. To open its menu: dropbridge menu");
    };
    app::ensure(&home);
    if opts.auto_accept {
        settings::set_for_run(|s| s.auto_accept = true);
    }
    if let Some(dir) = opts.download_dir {
        settings::set_for_run(|s| s.download_dir = Some(dir));
    }

    let mtm = objc2::MainThreadMarker::new().context("dropbridge must start on the main thread")?;
    let (commands, commands_rx) = mpsc::unbounded_channel();
    let qr_url = qr.url();
    let test_peer = opts.test_peer;
    // AppKit needs the main thread for the menu bar, so the service runs on this one.
    std::thread::spawn(move || {
        let code = match rt.block_on(serve(home, support, qr, test_peer, commands_rx)) {
            Ok(true) => restart(),
            Ok(false) => 0,
            Err(e) => {
                eprintln!("Error: {e:?}");
                1
            }
        };
        std::process::exit(code);
    });
    menu::run(mtm, commands, &qr_url)
}

/// Starts this binary again with the same arguments, to pick up changed settings.
fn restart() -> i32 {
    use std::os::unix::process::CommandExt;
    log::info!("restarting");
    let err = match std::env::current_exe() {
        Ok(exe) => std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec(),
        Err(e) => e,
    };
    log::error!("could not restart: {err}");
    1
}

/// The service: runs until stopped. Ok(true) asks for a restart.
async fn serve(
    home: PathBuf,
    support: PathBuf,
    qr: qr::Key,
    test_peer: bool,
    mut commands: mpsc::UnboundedReceiver<menu::Command>,
) -> Result<bool> {
    let tls = tls::acceptor(&support)?;
    let spool = home.join("Library/Caches/dropbridge");
    if bonjour::awdl_address().is_none() {
        bail!("awdl0 is not available; AirDrop needs Wi-Fi turned on");
    }

    let download_dir = settings::get().download_dir;
    let downloads = download_dir.clone().unwrap_or_else(|| home.join("Downloads"));
    let _test = if test_peer { Some(self::test_peer(downloads, &tls, &spool)?) } else { None };

    let mut rqs = RQS::new(Visibility::Visible, None, download_dir);
    let (send_tx, _) = rqs.run().await?;
    let mut disc = discovery::start(qr)?;
    let mut names = names::Names::load(support.join("names.tsv"));
    let (learn_tx, mut learned) = mpsc::channel(8);
    tokio::spawn(inbound::run(rqs.message_sender.clone(), learn_tx));
    tokio::spawn(update::watch(support.join("update-notified")));
    log::info!("dropbridge running; waiting for Quick Share devices on this network");

    let mut peers: HashMap<std::net::Ipv4Addr, Peer> = HashMap::new();
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    let mut show_menu = signal(SignalKind::user_defined1())?; // from `dropbridge menu`
    let mut restart = false;
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = show_menu.recv() => menu::show(),
            Some(cmd) = commands.recv() => {
                restart = matches!(cmd, menu::Command::Restart);
                break;
            }
            ev = disc.recv() => match ev {
                Some(ev) => on_discovery(ev, &mut names, &mut peers, &tls, &spool, &send_tx, &rqs),
                None => break,
            },
            Some((ip, name)) = learned.recv() => {
                // A phone can send without being listed: then ask the router now.
                let router_name = match peers.get(&ip).and_then(|p| p.router_name.clone()) {
                    Some(r) => Some(r),
                    None => discovery::router_name(ip).await,
                };
                // Re-announce under the real name if this device is in AirDrop.
                if names.learn(ip, &name, router_name.as_deref()) {
                    if let Some(addr) = peers.get(&ip).map(|p| p.addr.lock().unwrap().clone()) {
                        let ev = discovery::Event::Found { ip, name: None, router_name, addr, qr: false };
                        on_discovery(ev, &mut names, &mut peers, &tls, &spool, &send_tx, &rqs);
                    }
                }
            }
        }
        // A phone leaving or changing its name can free up one that another had to number.
        drop_spare_numbers(&mut peers, &tls, &spool, &send_tx, &rqs);
        menu::set_phones(peers.iter().map(|(ip, p)| (p.name.clone(), phone_detail(ip, &p.base))).collect());
    }
    log::info!("stopping");
    peers.clear(); // unregisters from AirDrop
    tokio::time::sleep(Duration::from_millis(300)).await; // let mDNS goodbyes go out
    rqs.stop().await;
    Ok(restart)
}

/// The menu's second line for a phone: its IP, or why its name is missing.
fn phone_detail(ip: &std::net::Ipv4Addr, name: &str) -> String {
    if name == fallback_name(ip) {
        "Name hidden until it sends a file".into()
    } else {
        ip.to_string()
    }
}

/// Hidden phones carry no name or brand; without a name from elsewhere, the IP's last byte
/// tells several apart.
fn fallback_name(ip: &std::net::Ipv4Addr) -> String {
    format!("Android {}", ip.octets()[3])
}

fn on_discovery(
    ev: discovery::Event,
    names: &mut names::Names,
    peers: &mut HashMap<std::net::Ipv4Addr, Peer>,
    tls: &tokio_rustls::TlsAcceptor,
    spool: &std::path::Path,
    send_tx: &mpsc::Sender<SendInfo>,
    rqs: &RQS,
) {
    let (ip, name, router_name, addr) = match ev {
        discovery::Event::Lost { ip } => {
            if let Some(p) = peers.remove(&ip) {
                log::info!("{} left", p.name);
            }
            return;
        }
        discovery::Event::Found { ip, name, router_name, addr, .. } => (ip, name, router_name, addr),
    };
    let name = match name {
        Some(n) => {
            names.learn(ip, &n, router_name.as_deref());
            n
        }
        None => {
            if let Some(r) = &router_name {
                names.note_router(ip, r);
            }
            names.known(&ip, router_name.as_deref()).map_or_else(|| fallback_name(&ip), |(n, _)| n.to_string())
        }
    };
    let base = name.clone();
    let others = peers.iter().filter(|(other, _)| **other != ip).map(|(_, p)| p.name.as_str());
    let name = distinct_name(name, ip, peers.get(&ip).map(|p| p.name.as_str()), others);
    if let Some(p) = peers.get_mut(&ip) {
        if p.name == name {
            // Same device, new Quick Share endpoint (they rotate): keep the AirDrop entry.
            *p.addr.lock().unwrap() = addr;
            (p.base, p.router_name) = (base, router_name);
            return;
        }
        peers.remove(&ip); // name changed (e.g. hidden -> visible): re-advertise
    }
    let addr = Arc::new(Mutex::new(addr));
    match add_peer(ip, &name, base, router_name, addr, tls, spool, send_tx, rqs) {
        Ok(p) => {
            log::info!("{name} ({ip}) is now in AirDrop");
            peers.insert(ip, p);
        }
        Err(e) => log::warn!("could not add {name} to AirDrop: {e:#}"),
    }
}

/// Adds the IP's last byte when another phone in AirDrop already has this name (two of one model).
/// A phone keeps the numbered name it is `shown` under while it shares the name, so its entry
/// doesn't flicker; `drop_spare_numbers` takes the number away once it doesn't.
fn distinct_name<'a>(name: String, ip: std::net::Ipv4Addr, shown: Option<&str>, mut others: impl Iterator<Item = &'a str>) -> String {
    let numbered = format!("{name} {}", ip.octets()[3]);
    let same = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let taken = !shown.is_some_and(|s| same(s, &name)) && others.any(|n| same(n, &name));
    if taken || shown.is_some_and(|s| same(s, &numbered)) { numbered } else { name }
}

/// Phones shown with a number although no other phone in AirDrop shares their name any more.
/// Takes (IP, shown name, name without number) of every phone.
fn spare_numbers(listed: &[(std::net::Ipv4Addr, &str, &str)]) -> Vec<std::net::Ipv4Addr> {
    let alone = |ip, base: &str| !listed.iter().any(|&(other, _, b)| other != ip && b.eq_ignore_ascii_case(base));
    listed.iter().filter(|&&(ip, shown, base)| shown != base && alone(ip, base)).map(|&(ip, ..)| ip).collect()
}

/// Puts those phones back into AirDrop under their own name.
fn drop_spare_numbers(
    peers: &mut HashMap<std::net::Ipv4Addr, Peer>,
    tls: &tokio_rustls::TlsAcceptor,
    spool: &std::path::Path,
    send_tx: &mpsc::Sender<SendInfo>,
    rqs: &RQS,
) {
    let listed: Vec<_> = peers.iter().map(|(ip, p)| (*ip, p.name.as_str(), p.base.as_str())).collect();
    for ip in spare_numbers(&listed) {
        let Some(old) = peers.get(&ip) else { continue };
        // The same address record, so a transfer that is running still learns of a new port.
        match add_peer(ip, &old.base, old.base.clone(), old.router_name.clone(), old.addr.clone(), tls, spool, send_tx, rqs) {
            Ok(p) => {
                log::info!("{} is now shown as {}", old.name, p.name);
                peers.insert(ip, p); // drops the numbered entry, only now that the new one is there
            }
            Err(e) => log::warn!("could not rename {} in AirDrop: {e:#}", old.name),
        }
    }
}

fn add_peer(
    ip: std::net::Ipv4Addr,
    name: &str,
    base: String,
    router_name: Option<String>,
    addr: Arc<Mutex<String>>,
    tls: &tokio_rustls::TlsAcceptor,
    spool: &std::path::Path,
    send_tx: &mpsc::Sender<SendInfo>,
    rqs: &RQS,
) -> Result<Peer> {
    let forward: airdrop::Forward = {
        let (addr, name, send_tx, msgs) = (addr.clone(), name.to_string(), send_tx.clone(), rqs.message_sender.clone());
        Arc::new(move |files| {
            let target = addr.lock().unwrap().clone();
            Box::pin(send_files(send_tx.clone(), msgs.clone(), name.clone(), target, files))
        })
    };
    let (ad, server) = advertise_peer(&ip.to_string(), name, forward, tls, spool)?;
    Ok(Peer { name: name.to_string(), base, router_name, addr, _ad: ad, server })
}

/// Name shown in AirDrop, marked so it doesn't pass for an Apple device. Finder's share panel has
/// two short lines per name and cuts the middle of the second. A marker in front can take up the
/// whole first line; at the end it uses the space left over.
fn airdrop_name(name: &str) -> String {
    format!("{name} 📱")
}

/// Show `name` in AirDrop; files dropped on it go to `forward`.
fn advertise_peer(
    key: &str,
    name: &str,
    forward: airdrop::Forward,
    tls: &tokio_rustls::TlsAcceptor,
    spool: &std::path::Path,
) -> Result<(bonjour::Advertisement, JoinHandle<()>)> {
    // Stable per device so Finder keeps one entry across restarts. The Mac's hostname is
    // mixed in so two Macs bridging the same phone don't fight over one AirDrop hostname.
    let mut host = [0u8; 256];
    // SAFETY: writes at most host.len() bytes into host.
    unsafe { libc::gethostname(host.as_mut_ptr().cast(), host.len()) };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (key, name, host).hash(&mut h);
    let tag = format!("{:012x}", h.finish() & 0xffff_ffff_ffff);
    let listener = airdrop::bind()?;
    let port = listener.local_addr()?.port();
    let receiver = airdrop::Receiver { name: airdrop_name(name), model: "Android".into(), spool: spool.join(&tag), forward };
    let ad = bonjour::advertise(&tag, &format!("dropbridge-{tag}"), port, AIRDROP_FLAGS)?;
    log::debug!("{name}: service {tag}._airdrop._tcp, host dropbridge-{tag}.local, port {port}");
    Ok((ad, tokio::spawn(airdrop::serve(listener, tls.clone(), Arc::new(receiver)))))
}

/// `--test-peer`: an AirDrop device that just moves received files into `dir`.
fn test_peer(dir: PathBuf, tls: &tokio_rustls::TlsAcceptor, spool: &std::path::Path) -> Result<(bonjour::Advertisement, JoinHandle<()>)> {
    let forward: airdrop::Forward = Arc::new(move |files| {
        let dir = dir.clone();
        Box::pin(async move {
            for f in files {
                let to = dir.join(f.file_name().context("file without a name")?);
                tokio::fs::copy(&f, &to).await?;
                log::info!("test peer saved {}", to.display());
            }
            Ok(())
        })
    });
    advertise_peer("test", "dropbridge test", forward, tls, spool)
}

/// Send files over Quick Share; resolves when the phone finished receiving them.
async fn send_files(
    send_tx: mpsc::Sender<SendInfo>,
    msgs: broadcast::Sender<ChannelMessage>,
    name: String,
    addr: String,
    files: Vec<PathBuf>,
) -> Result<()> {
    let mut rx = msgs.subscribe();
    let labels: Vec<String> = files.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
    let files = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    send_tx
        .send(SendInfo { id: addr.clone(), name: name.clone(), addr: addr.clone(), ob: OutboundPayload::Files(files) })
        .await?;
    let wait = async {
        loop {
            let m = match rx.recv().await {
                Ok(m) => m,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(e) => return Err(e.into()),
            };
            if m.id != addr || m.direction != ChannelDirection::LibToFront {
                continue;
            }
            match m.state {
                Some(State::Finished) => return Ok(()),
                Some(State::Rejected) => bail!("declined on {name}"),
                Some(State::Cancelled) => bail!("cancelled on {name}"),
                Some(State::Disconnected) => bail!("{name} disconnected"),
                _ => {}
            }
        }
    };
    // rqs_lib reports nothing when it can't connect, or when the phone drops off the Wi-Fi midway.
    let gone = async {
        let Some(ip) = addr.rsplit_once(':').and_then(|(ip, _)| ip.parse().ok()) else { return std::future::pending().await };
        discovery::gone(ip).await
    };
    let sent = tokio::select! {
        r = tokio::time::timeout(SEND_TIMEOUT, wait) => r.context("no answer from the phone").and_then(|r| r),
        _ = gone => Err(anyhow::anyhow!("{name} is not on this Wi-Fi any more")),
    };
    let status = match &sent {
        Ok(()) => "Sent",
        Err(e) if e.to_string().starts_with("declined") => "Declined",
        Err(_) => "Failed",
    };
    menu::record(&labels, &name, true, status);
    sent
}

async fn notify(title: &str, text: &str) {
    let _ = tokio::process::Command::from(notification(title, text)).status().await;
}

/// The command that shows a macOS notification.
fn notification(title: &str, text: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("/usr/bin/osascript");
    cmd.args(["-e", "on run argv", "-e", "display notification (item 2 of argv) with title (item 1 of argv)", "-e", "end run", title, text]);
    cmd
}

/// `dropbridge qr`: scanning the code makes a phone advertise itself, name included, so the
/// running service shows it in AirDrop. The phone then waits for the Mac to connect, so with
/// files this sends them to it straight away.
async fn show_qr(qr: qr::Key, files: Vec<PathBuf>) -> Result<()> {
    let files = files.into_iter().map(|f| f.canonicalize().with_context(|| format!("{}", f.display()))).collect::<Result<Vec<_>>>()?;
    let url = qr.url();
    print!("{}", qr::render(&url)?);
    println!("\nScan this with the phone's camera app, on the same Wi-Fi as this Mac.");
    if files.is_empty() {
        println!("The phone then shows in AirDrop; drop files on it while its Quick Share screen is open.");
        println!("Code: {url}");
        return Ok(());
    }
    println!("Code: {url}\nWaiting for the phone (Ctrl-C to stop)...");
    // Invisible: only sends, so this Mac isn't advertised twice next to the service.
    let mut rqs = RQS::new(Visibility::Invisible, None, None);
    let (send_tx, _) = rqs.run().await?;
    let mut disc = discovery::start(qr)?;
    let (name, addr) = tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            match disc.recv().await {
                Some(discovery::Event::Found { name, addr, qr: true, .. }) => return Ok((name.unwrap_or("the phone".into()), addr)),
                Some(_) => {}
                None => bail!("device discovery stopped"),
            }
        }
    })
    .await
    .context("no phone scanned the code within 5 minutes")??;
    println!("Sending {} file(s) to {name}; accept on the phone...", files.len());
    let sent = send_files(send_tx, rqs.message_sender.clone(), name.clone(), addr, files).await;
    rqs.stop().await;
    sent?;
    println!("Sent to {name}.");
    Ok(())
}

/// `dropbridge doctor`: plain-language checks for the usual reasons a phone doesn't show up.
async fn doctor(names: names::Names, qr: qr::Key) -> Result<()> {
    let check = |good: bool, what: &str, fix: &str| {
        println!("{} {what}", if good { "✓" } else { "✗" });
        if !good {
            println!("    → {fix}");
        }
    };
    check(bonjour::awdl_address().is_some(), "AirDrop's Wi-Fi link (awdl0) is up", "Turn Wi-Fi on. AirDrop needs it.");
    check(
        discovery::local_ipv4s().iter().any(|ip| ip.is_private()),
        "This Mac is on a local network",
        "Join the same Wi-Fi network as your phone.",
    );
    let me = std::process::id().to_string();
    let pids = std::process::Command::new("/usr/bin/pgrep").args(["-x", "dropbridge"]).output()?.stdout;
    check(
        String::from_utf8_lossy(&pids).lines().any(|p| p != me),
        "The dropbridge service is running",
        "Start it: brew services start dropbridge",
    );
    if let Some(v) = update::available().await {
        check(false, &format!("DropBridge {v} is available (this is {})", env!("CARGO_PKG_VERSION")), "Update: brew upgrade dropbridge");
    }

    println!("\nLooking for Quick Share devices for 8 seconds...");
    let mut rx = discovery::start(qr)?;
    let mut found = HashMap::new();
    let wait = tokio::time::sleep(Duration::from_secs(8));
    tokio::pin!(wait);
    loop {
        tokio::select! {
            _ = &mut wait => break,
            Some(ev) = rx.recv() => if let discovery::Event::Found { ip, name, router_name, .. } = ev {
                found.insert(ip, (name, router_name));
            },
        }
    }
    for (ip, (name, router_name)) in &found {
        match (name, names.known(ip, router_name.as_deref())) {
            (Some(n), _) => println!("  • {n} ({ip})"),
            (None, Some((n, source))) => println!("  • {n} ({ip}, hidden; name {source})"),
            (None, None) => println!("  • Android phone ({ip}, hidden; send one file from it to learn its name)"),
        }
    }
    if found.is_empty() {
        println!("✗ No Quick Share devices found. On the phone:");
        println!("    → Use the same Wi-Fi as this Mac.");
        println!("    → Unlock it and keep the screen on (Android hides Quick Share while asleep).");
        println!("    → Quick Share → Who can share with you → Everyone.");
        println!("    → On the Mac: System Settings → Privacy & Security → Local Network → allow dropbridge.");
        println!("    → Still nothing? Run `dropbridge qr` and scan the code with the phone.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{airdrop_name, distinct_name, spare_numbers};

    #[test]
    fn marker_follows_the_name() {
        assert_eq!(airdrop_name("Android 165"), "Android 165 📱");
    }

    #[test]
    fn phones_of_one_model_stay_apart() {
        let name = |shown, others: &[&'static str]| distinct_name("Pixel 9".into(), [192, 168, 0, 20].into(), shown, others.iter().copied());
        assert_eq!(name(None, &["Galaxy A56"]), "Pixel 9");
        assert_eq!(name(None, &["Pixel 9"]), "Pixel 9 20");
        assert_eq!(name(None, &["pixel 9"]), "Pixel 9 20");
        assert_eq!(name(Some("Android 20"), &["Pixel 9"]), "Pixel 9 20");
        // Entries already shown keep their name here; see `number_goes_when_the_name_is_free`.
        assert_eq!(name(Some("Pixel 9"), &["Pixel 9"]), "Pixel 9");
        assert_eq!(name(Some("pixel 9"), &["Pixel 9"]), "Pixel 9");
        assert_eq!(name(Some("Pixel 9 20"), &[]), "Pixel 9 20");
        assert_eq!(name(Some("pixel 9 20"), &[]), "Pixel 9 20");
    }

    #[test]
    fn number_goes_when_the_name_is_free() {
        let ip = |last| std::net::Ipv4Addr::new(192, 168, 0, last);
        let first = (ip(10), "Pixel 9", "Pixel 9");
        let second = (ip(20), "Pixel 9 20", "Pixel 9");
        let third = (ip(30), "Pixel 9 30", "pixel 9");
        let other = (ip(40), "Galaxy A56", "Galaxy A56");
        assert!(spare_numbers(&[first, second, other]).is_empty());
        assert_eq!(spare_numbers(&[second, other]), [ip(20)]);
        // Two phones still share the name: both keep their numbers.
        assert!(spare_numbers(&[second, third]).is_empty());
        assert!(spare_numbers(&[first, other]).is_empty());
    }
}
