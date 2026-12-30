//! The menu bar icon and its popover. AppKit owns the main thread; the popover is a web view
//! showing `menu.html`, which posts commands here and gets the state as JSON.
//!
//! The popover is a borderless panel, not an NSPopover: an NSPopover re-anchors to the status
//! item on every resize, and jumps to the screen edge when a menu bar manager or System Settings
//! hides the item (it then sits off screen).

use std::cell::{Cell, OnceCell};
use std::time::{Duration, Instant};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSBackingStoreType, NSColor, NSImage, NSModalResponseOK, NSOpenPanel, NSPanel,
    NSPopUpMenuWindowLevel, NSScreen, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWindowCollectionBehavior,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{ns_string, NSData, NSNotification, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use objc2_web_kit::{WKScriptMessage, WKScriptMessageHandler, WKUserContentController, WKWebView, WKWebViewConfiguration};
use tokio::sync::mpsc;

use crate::settings;

const HTML: &str = include_str!("menu.html");
const WIDTH: f64 = 380.0;
/// Menu bar template image (black on clear; macOS tints it): the logo from `assets/icon.swift`,
/// without its tile.
const ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="18" viewBox="187 286 650 487" fill="none" stroke="black" stroke-linecap="round"><path stroke-width="44" d="M285.8 577.6A250 250 0 0 1 738.2 577.6M220 624H804"/><path stroke-width="30" d="M362 624V494M662 624V494"/><path fill="black" stroke="none" d="M512 434.8L464.1 523.7A52 52 0 1 0 559.9 523.7Z"/></svg>"#;
const RECENT_MAX: usize = 5;

/// What the menu asks the service to do.
pub enum Command {
    /// Stop and start again, to pick up new settings.
    Restart,
    /// Stop for good.
    Quit,
}

struct Transfer {
    file: String,
    peer: String,
    sent: bool,
    status: &'static str,
    at: u64,
}

struct Snapshot {
    /// (name, detail) of each phone shown in AirDrop.
    phones: Vec<(String, String)>,
    recent: VecDeque<Transfer>,
    update: Option<String>,
    upgrade: Upgrade,
}

/// How the update started from the menu is going.
#[derive(Clone, Copy, PartialEq)]
enum Upgrade {
    Idle,
    Running,
    Failed,
}

static STATE: Mutex<Snapshot> = Mutex::new(Snapshot { phones: Vec::new(), recent: VecDeque::new(), update: None, upgrade: Upgrade::Idle });
static COMMANDS: OnceLock<mpsc::UnboundedSender<Command>> = OnceLock::new();
/// Homebrew installs can update from the menu.
static HOMEBREW: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| crate::app::homebrew().is_some());
static QR_SVG: OnceLock<String> = OnceLock::new();

thread_local! {
    /// The menu, on the main thread.
    static MENU: OnceCell<Retained<Menu>> = const { OnceCell::new() };
}

/// Shows the menu bar icon and opens the menu (`dropbridge menu`, DropBridge.app). Any thread.
pub fn show() {
    settings::update(|s| s.menu_icon = true);
    dispatch2::DispatchQueue::main().exec_async(|| {
        MENU.with(|m| {
            if let Some(m) = m.get() {
                if let Some(item) = m.ivars().item.get() {
                    item.setVisible(true);
                }
                m.open();
            }
        })
    });
}

pub fn set_phones(phones: Vec<(String, String)>) {
    STATE.lock().unwrap().phones = phones;
}

pub fn set_update(version: String) {
    STATE.lock().unwrap().update = Some(version);
}

/// Installs the new version in the background, then restarts into it.
pub fn start_upgrade(prefix: std::path::PathBuf) {
    if std::mem::replace(&mut STATE.lock().unwrap().upgrade, Upgrade::Running) == Upgrade::Running {
        return;
    }
    std::thread::spawn(move || match crate::update::upgrade(&prefix) {
        Ok(()) => {
            log::info!("updated; restarting");
            let _ = crate::notification("DropBridge", "DropBridge was updated.").status();
            if let Some(tx) = COMMANDS.get() {
                let _ = tx.send(Command::Restart);
            }
        }
        Err(e) => {
            log::warn!("update failed: {e:#}");
            STATE.lock().unwrap().upgrade = Upgrade::Failed;
            let _ = crate::notification("DropBridge", "The update failed. Open the DropBridge menu to see what to do.").status();
        }
    });
}

/// Remembers a transfer for the Recent list. `files` are their names; `status` is shown as is.
pub fn record(files: &[String], peer: &str, sent: bool, status: &'static str) {
    let file = match files {
        [] => "Text".to_string(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} and {} more", rest.len()),
    };
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut s = STATE.lock().unwrap();
    s.recent.push_front(Transfer { file, peer: peer.to_string(), sent, status, at });
    s.recent.truncate(RECENT_MAX);
}

/// True when `brew services` started this process.
pub fn under_brew() -> bool {
    // Newer Homebrew labels services sh.brew.<name>, older ones homebrew.mxcl.<name>.
    std::env::var("XPC_SERVICE_NAME").is_ok_and(|n| n == "sh.brew.dropbridge" || n == "homebrew.mxcl.dropbridge")
}

/// Runs the menu bar on the main thread; never returns.
pub fn run(mtm: MainThreadMarker, commands: mpsc::UnboundedSender<Command>, qr_url: &str) -> ! {
    let _ = COMMANDS.set(commands);
    if let Ok(code) = qrcode::QrCode::new(qr_url) {
        let svg = code.render::<qrcode::render::svg::Color>().quiet_zone(false).build();
        // Drop the XML prolog; the SVG goes inline into the page.
        let _ = QR_SVG.set(svg[svg.find("<svg").unwrap_or(0)..].to_string());
    }
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    MENU.with(|m| {
        let menu = m.get_or_init(|| Menu::new(mtm));
        app.setDelegate(Some(ProtocolObject::from_ref(&**menu)));
    });
    app.run();
    std::process::exit(0)
}

struct Ivars {
    item: OnceCell<Retained<NSStatusItem>>,
    panel: OnceCell<Retained<Panel>>,
    web: OnceCell<Retained<WKWebView>>,
    /// When the panel last closed: a click on the icon closes it first (it loses focus), and
    /// must not open it again straight away.
    closed_at: Cell<Option<Instant>>,
}

define_class!(
    // A borderless panel can't take keyboard focus unless it says so.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "DropBridgePanel"]
    struct Panel;

    impl Panel {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "DropBridgeMenu"]
    #[ivars = Ivars]
    struct Menu;

    unsafe impl NSObjectProtocol for Menu {}

    unsafe impl WKScriptMessageHandler for Menu {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive(&self, _ucc: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: body is read on the main thread, where WebKit delivers messages.
            let body = unsafe { message.body() };
            if let Ok(text) = body.downcast::<NSString>() {
                self.handle(&text.to_string());
            }
        }
    }

    unsafe impl NSWindowDelegate for Menu {
        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _note: &NSNotification) {
            self.close();
        }
    }

    unsafe impl NSApplicationDelegate for Menu {
        /// A DropBridge started by DropBridge.app counts as that app, so opening it again
        /// comes here instead of running the launcher.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            show();
            false
        }
    }

    impl Menu {
        #[unsafe(method(toggle:))]
        fn toggle(&self, _sender: Option<&AnyObject>) {
            let Some(panel) = self.ivars().panel.get() else { return };
            if panel.isVisible() {
                self.close();
                return;
            }
            if self.ivars().closed_at.get().is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
                return;
            }
            self.open();
        }
    }
);

impl Menu {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            item: OnceCell::new(),
            panel: OnceCell::new(),
            web: OnceCell::new(),
            closed_at: Cell::new(None),
        });
        // SAFETY: NSObject's init on a freshly allocated object.
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let ucc = unsafe { config.userContentController() };
        unsafe { ucc.addScriptMessageHandler_name(ProtocolObject::from_ref(&*this), ns_string!("dropbridge")) };
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, 400.0));
        let web = unsafe { WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), frame, &config) };
        // Transparent: the page draws its own rounded card.
        // SAFETY: drawsBackground is a BOOL key WKWebView has always supported.
        let _: () = unsafe { msg_send![&*web, setValue: &*NSNumber::new_bool(false), forKey: ns_string!("drawsBackground")] };
        unsafe { web.loadHTMLString_baseURL(&NSString::from_str(HTML), None) };

        // SAFETY: the standard NSWindow initializer.
        let panel: Retained<Panel> = unsafe {
            msg_send![Panel::alloc(mtm),
                initWithContentRect: frame,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false]
        };
        // SAFETY: the panel is kept in `ivars` for the life of the app.
        unsafe { panel.setReleasedWhenClosed(false) };
        panel.setOpaque(false);
        panel.setBackgroundColor(Some(&NSColor::clearColor()));
        panel.setHasShadow(true);
        panel.setLevel(NSPopUpMenuWindowLevel);
        panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
        panel.setContentView(Some(&web));
        panel.setDelegate(Some(ProtocolObject::from_ref(&*this)));

        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(mtm) {
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON.as_bytes()));
            match image {
                Some(image) => {
                    image.setTemplate(true);
                    button.setImage(Some(&image));
                }
                None => button.setTitle(ns_string!("DropBridge")),
            }
            button.setToolTip(Some(ns_string!("DropBridge")));
            // SAFETY: `this` lives as long as the app (the web view's handler keeps it).
            unsafe {
                button.setTarget(Some(&this));
                button.setAction(Some(sel!(toggle:)));
            }
        }
        item.setVisible(settings::get().menu_icon);

        let ivars = this.ivars();
        let _ = ivars.item.set(item);
        let _ = ivars.panel.set(panel);
        let _ = ivars.web.set(web);
        this
    }

    fn open(&self) {
        let Some(panel) = self.ivars().panel.get() else { return };
        crate::discovery::watched();
        crate::discovery::refresh();
        crate::update::check_soon();
        self.eval("opened()");
        self.refresh();
        panel.setFrame_display(self.place(panel.frame().size.height), true);
        NSApplication::sharedApplication(self.mtm()).activate();
        panel.makeKeyAndOrderFront(None);
    }

    fn close(&self) {
        if let Some(panel) = self.ivars().panel.get() {
            if panel.isVisible() {
                panel.orderOut(None);
                self.ivars().closed_at.set(Some(Instant::now()));
            }
        }
    }

    /// The panel's frame, `height` tall: under the menu bar icon, or at the top right of the
    /// main screen when the icon is hidden or off screen.
    fn place(&self, height: f64) -> NSRect {
        let mtm = self.mtm();
        let icon = self.ivars().item.get().and_then(|i| i.button(mtm)).and_then(|b| b.window()).map(|w| w.frame());
        let screens = NSScreen::screens(mtm);
        let on = |r: NSRect| screens.iter().find(|s| {
            let f = s.frame();
            r.origin.x >= f.origin.x && r.origin.x < f.origin.x + f.size.width && r.origin.y >= f.origin.y && r.origin.y < f.origin.y + f.size.height
        });
        let (screen, x, top) = match icon.and_then(|r| on(r).map(|s| (s, r))) {
            Some((s, r)) => (s.visibleFrame(), r.origin.x + r.size.width / 2.0 - WIDTH / 2.0, r.origin.y - 6.0),
            None => {
                let vf = NSScreen::mainScreen(mtm).map_or(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)), |s| s.visibleFrame());
                (vf, vf.origin.x + vf.size.width - WIDTH - 12.0, vf.origin.y + vf.size.height - 6.0)
            }
        };
        let x = x.clamp(screen.origin.x + 8.0, screen.origin.x + screen.size.width - WIDTH - 8.0);
        NSRect::new(NSPoint::new(x, top - height), NSSize::new(WIDTH, height))
    }

    fn handle(&self, msg: &str) {
        let send = |c| {
            if let Some(tx) = COMMANDS.get() {
                let _ = tx.send(c);
            }
        };
        match msg {
            "refresh" => {
                if self.ivars().panel.get().is_some_and(|p| p.isVisible()) {
                    crate::discovery::watched();
                }
            }
            "sync" => crate::discovery::refresh(),
            "close" => return self.close(),
            "auto:on" | "auto:off" => settings::update(|s| s.auto_accept = msg == "auto:on"),
            "folder" => {
                if let Some(dir) = self.choose_folder() {
                    settings::update(|s| s.download_dir = Some(dir));
                    send(Command::Restart);
                }
            }
            "update" => {
                if let Some(prefix) = crate::app::homebrew() {
                    start_upgrade(prefix);
                }
            }
            "copy" => copy("brew upgrade dropbridge"),
            "hide" => {
                settings::update(|s| s.menu_icon = false);
                self.close();
                if let Some(item) = self.ivars().item.get() {
                    item.setVisible(false);
                }
            }
            "stop" if under_brew() => {
                // Unloads the service, so it stays off after login; launchd then stops this process.
                let brew = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"].into_iter().find(|b| std::path::Path::new(b).exists());
                match brew.map(|b| std::process::Command::new(b).args(["services", "stop", "dropbridge"]).spawn()) {
                    Some(Ok(_)) => {}
                    _ => send(Command::Quit),
                }
            }
            "stop" => send(Command::Quit),
            other => match other.strip_prefix("height:").and_then(|h| h.parse::<f64>().ok()) {
                Some(h) => {
                    // Grow or shrink downward: the top edge stays where it is.
                    if let Some(panel) = self.ivars().panel.get() {
                        let f = panel.frame();
                        let h = h.clamp(120.0, 800.0);
                        let top = f.origin.y + f.size.height;
                        panel.setFrame_display(NSRect::new(NSPoint::new(f.origin.x, top - h), NSSize::new(WIDTH, h)), true);
                        panel.invalidateShadow();
                    }
                    return;
                }
                None => log::debug!("menu: unknown message {other:?}"),
            },
        }
        self.refresh();
    }

    fn refresh(&self) {
        self.eval(&format!("update({})", state_json()));
    }

    fn eval(&self, js: &str) {
        if let Some(web) = self.ivars().web.get() {
            unsafe { web.evaluateJavaScript_completionHandler(&NSString::from_str(js), None) };
        }
    }

    fn choose_folder(&self) -> Option<std::path::PathBuf> {
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setAllowsMultipleSelection(false);
        panel.setPrompt(Some(ns_string!("Choose")));
        panel.setMessage(Some(ns_string!("Where should files from phones go?")));
        NSApplication::sharedApplication(self.mtm()).activate();
        if panel.runModal() != NSModalResponseOK {
            return None;
        }
        panel.URL()?.path().map(|p| p.to_string().into())
    }
}

fn copy(text: &str) {
    use std::io::Write;
    if let Ok(mut child) = std::process::Command::new("/usr/bin/pbcopy").stdin(std::process::Stdio::piped()).spawn() {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        let _ = child.wait();
    }
}

/// The Mac's name as Finder shows it.
fn mac_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "This Mac".into())
    })
}

/// `~/x` for paths in the home folder.
fn tilde(path: &std::path::Path) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    match path.strip_prefix(&home) {
        Ok(rest) if !home.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

fn state_json() -> String {
    let s = STATE.lock().unwrap();
    let set = settings::get();
    let folder = set.download_dir.as_deref().map_or_else(|| "~/Downloads".to_string(), tilde);
    let phones: Vec<String> = s.phones.iter().map(|(n, d)| format!(r#"{{"name":{},"detail":{}}}"#, json(n), json(d))).collect();
    let recent: Vec<String> = s
        .recent
        .iter()
        .map(|t| format!(r#"{{"file":{},"peer":{},"sent":{},"status":{},"at":{}}}"#, json(&t.file), json(&t.peer), t.sent, json(t.status), t.at))
        .collect();
    let lan = crate::discovery::local_ipv4s().iter().any(|ip| ip.is_private());
    let mut checks = vec![
        ("Wi-Fi", if lan { "Connected to a local network" } else { "Join the same Wi-Fi as your phone" }.to_string(), lan),
        (
            "AirDrop interface",
            if crate::bonjour::awdl_address().is_some() { "awdl0 is up" } else { "Turn Wi-Fi on; AirDrop needs it" }.to_string(),
            crate::bonjour::awdl_address().is_some(),
        ),
        ("Background service", if under_brew() { "Running with brew services" } else { "Running from Terminal" }.to_string(), true),
        ("Phones in reach", format!("{} found", s.phones.len()), !s.phones.is_empty()),
    ];
    if let Some(v) = &s.update {
        checks.push(("Updates", format!("{v} is available"), false));
    }
    let checks: Vec<String> =
        checks.iter().map(|(l, d, ok)| format!(r#"{{"label":{},"detail":{},"ok":{ok}}}"#, json(l), json(d))).collect();
    format!(
        r#"{{"mac":{},"version":{},"brew":{},"autoAccept":{},"folder":{},"update":{},"upgrade":{},"qr":{},"phones":[{}],"recent":[{}],"checks":[{}]}}"#,
        json(mac_name()),
        json(env!("CARGO_PKG_VERSION")),
        under_brew(),
        set.auto_accept,
        json(&folder),
        s.update.as_deref().map_or("null".into(), json),
        json(match s.upgrade {
            _ if !*HOMEBREW => "manual",
            Upgrade::Idle => "idle",
            Upgrade::Running => "running",
            Upgrade::Failed => "failed",
        }),
        json(QR_SVG.get().map_or("", String::as_str)),
        phones.join(","),
        recent.join(","),
        checks.join(","),
    )
}

/// A JSON string literal.
fn json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 || c == '\u{2028}' || c == '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escapes_strings() {
        assert_eq!(json(r#"Pixel "8" \ x"#), r#""Pixel \"8\" \\ x""#);
        assert_eq!(json("a\nb\u{1}\u{2028}"), r#""a\nb\u0001\u2028""#);
        assert_eq!(json("</script>"), r#""</script>""#);
    }

    #[test]
    fn record_keeps_the_newest() {
        for i in 0..RECENT_MAX + 2 {
            record(&[format!("f{i}"), "g".into()], "Pixel", true, "Sent");
        }
        let s = STATE.lock().unwrap();
        assert_eq!(s.recent.len(), RECENT_MAX);
        assert_eq!(s.recent[0].file, format!("f{} and 1 more", RECENT_MAX + 1));
    }
}
