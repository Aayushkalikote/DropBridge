//! Remembered device names, keyed by IP. Hidden Quick Share devices don't advertise a
//! name, but they reveal it when they send to us or are briefly visible. An address can move on
//! to another device, so each name is saved with what the router called the IP then; once the
//! router calls it something else, the name no longer applies (see `known`).

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;

pub struct Names {
    path: PathBuf,
    map: HashMap<Ipv4Addr, Entry>,
}

struct Entry {
    name: String,
    /// What the router called the IP while this device had it.
    router: Option<String>,
}

impl Names {
    /// File format: one `ip<TAB>name` per line, plus `<TAB>router name` where it is known.
    pub fn load(path: PathBuf) -> Self {
        let map = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut fields = l.split('\t');
                let ip = fields.next()?.parse().ok()?;
                let name = fields.next()?.to_string();
                let router = fields.next().map(str::to_string);
                Some((ip, Entry { name, router }))
            })
            .collect();
        Self { path, map }
    }

    /// Name for a device that sends none, and where it came from. `router` is what the router
    /// calls its IP now. The name the device gave itself wins over that, unless the router's name
    /// has changed since: then another device has the IP.
    pub fn known<'a>(&'a self, ip: &Ipv4Addr, router: Option<&'a str>) -> Option<(&'a str, &'static str)> {
        let remembered = self.map.get(ip).filter(|e| match (&e.router, router) {
            (Some(then), Some(now)) => then.eq_ignore_ascii_case(now),
            _ => true,
        });
        match remembered {
            Some(e) => Some((&e.name, "remembered")),
            None => router.map(|r| (r, "from the router")),
        }
    }

    /// Saves the name a device gave itself, with what the router calls its IP, if anything.
    /// Returns true if either was new or changed.
    pub fn learn(&mut self, ip: Ipv4Addr, name: &str, router: Option<&str>) -> bool {
        let name = clean(name);
        let old = self.map.get(&ip);
        let same_name = old.is_some_and(|e| e.name == name);
        // No answer from the router says nothing about a name we already have.
        let router = router.map(clean).or_else(|| old.filter(|_| same_name).and_then(|e| e.router.clone()));
        if same_name && old.is_some_and(|e| e.router == router) {
            return false;
        }
        self.map.insert(ip, Entry { name, router });
        self.save();
        true
    }

    /// For a name saved without a router name (no answer then, or saved by an older version):
    /// the first answer seen is the one later ones are compared with.
    pub fn note_router(&mut self, ip: Ipv4Addr, router: &str) {
        if let Some(e) = self.map.get_mut(&ip).filter(|e| e.router.is_none()) {
            e.router = Some(clean(router));
            self.save();
        }
    }

    fn save(&self) {
        let body: String = self
            .map
            .iter()
            .map(|(ip, e)| match &e.router {
                Some(router) => format!("{ip}\t{}\t{router}\n", e.name),
                None => format!("{ip}\t{}\n", e.name),
            })
            .collect();
        if let Err(e) = std::fs::write(&self.path, body) {
            log::warn!("could not save device names: {e}");
        }
    }
}

/// Keeps a name from breaking the file's columns and lines.
fn clean(name: &str) -> String {
    name.replace(['\t', '\n'], " ")
}

#[cfg(test)]
mod tests {
    use super::Names;
    use std::net::Ipv4Addr;
    use std::path::PathBuf;

    const IP: Ipv4Addr = Ipv4Addr::new(192, 168, 0, 20);

    fn file(test: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("dropbridge-{}-{test}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn own_name_wins_over_the_routers() {
        let path = file("own");
        let mut names = Names::load(path.clone());
        assert!(names.learn(IP, "Max's Pixel 9", Some("Pixel 9")));
        for router in [Some("Pixel 9"), Some("pixel 9"), None] {
            assert_eq!(names.known(&IP, router), Some(("Max's Pixel 9", "remembered")), "{router:?}");
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn another_router_name_means_another_device() {
        let path = file("moved");
        let mut names = Names::load(path.clone());
        names.learn(IP, "Max's Pixel 9", Some("Pixel 9"));
        assert_eq!(names.known(&IP, Some("Galaxy A56")), Some(("Galaxy A56", "from the router")));
        // The first device getting its address back has its name again.
        assert_eq!(names.known(&IP, Some("Pixel 9")), Some(("Max's Pixel 9", "remembered")));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn router_name_is_saved() {
        let path = file("saved");
        let mut names = Names::load(path.clone());
        assert!(names.learn(IP, "Max's Pixel 9", Some("Pixel 9")));
        assert!(!names.learn(IP, "Max's Pixel 9", Some("Pixel 9")));
        assert!(!names.learn(IP, "Max's Pixel 9", None)); // no answer: keep what we had
        assert!(names.learn(IP, "Max's Pixel 9", Some("Max s Pixel"))); // the router's name moved on
        assert!(names.learn(IP, "Max's Pixel 9", Some("Pixel 9")));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "192.168.0.20\tMax's Pixel 9\tPixel 9\n");
        let names = Names::load(path.clone());
        assert_eq!(names.known(&IP, Some("Galaxy A56")), Some(("Galaxy A56", "from the router")));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn names_saved_without_a_router_name() {
        let path = file("old");
        std::fs::write(&path, "192.168.0.20\tMax's Pixel 9\n").unwrap();
        let mut names = Names::load(path.clone());
        assert_eq!(names.known(&IP, Some("Pixel 9")), Some(("Max's Pixel 9", "remembered")));
        names.note_router(IP, "Pixel 9");
        names.note_router(IP, "Galaxy A56"); // only the first answer counts
        assert_eq!(names.known(&IP, Some("Galaxy A56")), Some(("Galaxy A56", "from the router")));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unknown_address() {
        let names = Names::load(file("unknown"));
        assert_eq!(names.known(&IP, Some("Galaxy A56")), Some(("Galaxy A56", "from the router")));
        assert_eq!(names.known(&IP, None), None);
    }
}
