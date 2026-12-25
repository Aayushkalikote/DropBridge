//! Remembered device names, keyed by IP. Hidden Quick Share devices don't advertise a
//! name, but they reveal it when they send to us or are briefly visible. An address can move on
//! to another device, so the router's name for it takes over when it differs (see `known`).

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;

pub struct Names {
    path: PathBuf,
    map: HashMap<Ipv4Addr, String>,
}

impl Names {
    /// File format: one `ip<TAB>name` per line.
    pub fn load(path: PathBuf) -> Self {
        let map = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let (ip, name) = l.split_once('\t')?;
                Some((ip.parse().ok()?, name.to_string()))
            })
            .collect();
        Self { path, map }
    }

    pub fn get(&self, ip: &Ipv4Addr) -> Option<&str> {
        self.map.get(ip).map(String::as_str)
    }

    /// Returns true if the name was new or changed.
    pub fn learn(&mut self, ip: Ipv4Addr, name: &str) -> bool {
        let name = name.replace(['\t', '\n'], " ");
        if self.map.get(&ip) == Some(&name) {
            return false;
        }
        self.map.insert(ip, name);
        let body: String = self.map.iter().map(|(ip, n)| format!("{ip}\t{n}\n")).collect();
        if let Err(e) = std::fs::write(&self.path, body) {
            log::warn!("could not save device names: {e}");
        }
        true
    }
}

/// Best name for a hidden device and where it came from. The router knows which device has the
/// address now, while a remembered name may belong to one that had it before, so the router wins
/// when the two clearly disagree. Otherwise the remembered name has the better spelling.
pub fn known<'a>(remembered: Option<&'a str>, router: Option<&'a str>) -> Option<(&'a str, &'static str)> {
    match (remembered, router) {
        (Some(name), Some(host)) if !same_device(name, host) => Some((host, "from the router")),
        (Some(name), _) => Some((name, "remembered")),
        (None, Some(host)) => Some((host, "from the router")),
        (None, None) => None,
    }
}

/// Whether `host` can be `name` as a host name: letters and digits match, whatever their case and
/// what separates them. Letters outside ASCII may be left out or spelled with one or two others.
fn same_device(name: &str, host: &str) -> bool {
    let chars = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect::<Vec<_>>();
    let (name, host) = (chars(name), chars(host));
    // Numbers of `host` characters that the part of `name` read so far can stand for.
    let mut read = std::collections::BTreeSet::from([0]);
    for c in name {
        read = match c.is_ascii() {
            true => read.into_iter().filter(|&i| host.get(i) == Some(&c)).map(|i| i + 1).collect(),
            false => read.into_iter().flat_map(|i| i..=i + 2).filter(|&i| i <= host.len()).collect(),
        };
    }
    read.contains(&host.len())
}

#[cfg(test)]
mod tests {
    use super::known;

    #[test]
    fn router_corrects_a_stale_name() {
        let router = Some(("Galaxy A56", "from the router"));
        assert_eq!(known(Some("Pixel 9"), Some("Galaxy A56")), router);
        assert_eq!(known(None, Some("Galaxy A56")), router);
        // One model is not another whose name starts the same.
        assert_eq!(known(Some("Pixel 9"), Some("Pixel 9 Pro")), Some(("Pixel 9 Pro", "from the router")));
        assert_eq!(known(Some("Pixel 9 Pro"), Some("Pixel 9")), Some(("Pixel 9", "from the router")));
    }

    #[test]
    fn remembered_spelling_stays() {
        for (name, host) in [
            ("Galaxy A56", "galaxy a56"),
            ("Galaxy_A56", "Galaxy-A56"),
            ("Max's Pixel 9", "Max s Pixel 9"),
            ("Jürgen's Pixel", "Jurgen s Pixel"),
            ("Jürgen's Pixel", "J rgen s Pixel"),
            ("Jürgen's Pixel", "Juergen s Pixel"),
        ] {
            assert_eq!(known(Some(name), Some(host)), Some((name, "remembered")), "{host}");
        }
    }

    #[test]
    fn without_a_usable_router_name() {
        // Generic router names never get here; see `discovery::device_name`.
        assert_eq!(known(Some("Pixel 9"), None), Some(("Pixel 9", "remembered")));
        assert_eq!(known(None, None), None);
    }
}
