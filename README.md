<p align="center"><img src="assets/icon.png" width="128" alt="DropBridge logo: a white bridge with a drop under it on a blue tile"></p>

# DropBridge

**AirDrop ↔ Quick Share for Mac and Android.** Your phone shows up in Finder's AirDrop, and your Mac shows up in Android's Quick Share. There's no app on the phone and nothing to pair.

[![Release](https://img.shields.io/github/v/release/Aayushkalikote/DropBridge?include_prereleases)](https://github.com/Aayushkalikote/DropBridge/releases)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue)](LICENSE)
![macOS](https://img.shields.io/badge/macOS-26%2B-black?logo=apple)
[![GitHub stars](https://img.shields.io/github/stars/Aayushkalikote/DropBridge)](https://github.com/Aayushkalikote/DropBridge/stargazers)

https://github.com/user-attachments/assets/9e5c04db-2abf-4916-bfa1-65eecae10b17

## Why DropBridge?

Files go straight from the Mac to the phone over your Wi-Fi. Nothing uploads to a cloud and there's no size cap, so large videos move at your Wi-Fi's speed. You use the AirDrop and Quick Share screens you already know.

| | DropBridge | Google's AirDrop support | NearDrop | LocalSend | KDE Connect | Send Anywhere |
| --- | :---: | :---: | :---: | :---: | :---: | :---: |
| Nothing to install on the phone | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ |
| Phone shows up in Finder's AirDrop | ✅ | ✅ | ❌ | ❌ | ❌ | ❌ |
| Mac shows up in Android's Quick Share | ✅ | ✅ | ✅ | ❌ | ❌ | ❌ |
| Works with any Android phone | ✅ | 🟡 | ✅ | ✅ | ✅ | ✅ |
| Files stay on your network | ✅ | ✅ | ✅ | ✅ | ✅ | 🟡 |
| Free | ✅ | ✅ | ✅ | ✅ | ✅ | 🟡 |
| Open source | ✅ | ❌ | ✅ | ✅ | ✅ | ❌ |

🟡 Google's AirDrop support works only on some Pixel and Galaxy models. Send Anywhere relays files through its servers when a direct connection fails, and its free tier has ads and limits. NearDrop sends from the Finder **Share** menu, not the AirDrop window. Comparison as of October 2026.

## Install

```sh
brew install aayushkalikote/tap/dropbridge
brew services start dropbridge
```

If macOS asks about **local network** access, click **Allow**.

> [!IMPORTANT]
> Install DropBridge with Homebrew only. The files on the [Releases](https://github.com/Aayushkalikote/DropBridge/releases) page are for Homebrew to download. macOS blocks the `dropbridge` binary if you download it in a browser, because Apple has not signed it yet. If you already downloaded it, unblock it with `xattr -d com.apple.quarantine dropbridge`.

## Set up the phone (once)

1. Use the **same Wi-Fi** as the Mac.
2. In **Quick Share**, set *Who can share with you* to **Everyone**.

## Use

| From → To | How |
| --- | --- |
| **Mac → Android** | Finder → **AirDrop** → drop files on the phone → accept on the phone. Folders arrive as one `.zip` each; links (Share → AirDrop) arrive as a small text file. |
| **Android → Mac** | Share → **Quick Share** → pick the Mac → **Accept** on the Mac (files go to `~/Downloads`). **Accept & Show** also shows the file in Finder. Links, text and Wi-Fi passwords are copied to the clipboard; **Accept & Open** also opens a web link. |

Keep the phone **unlocked**: Android hides Quick Share while the screen is off.

The 🌉 icon in the menu bar shows the phones in AirDrop and recent transfers. It also has the QR code, quick checks, and settings: accept without asking, and the download folder.

To get DropBridge in Spotlight, Launchpad and Finder, run `dropbridge install-app` once. Opening the DropBridge app then shows the menu, also after **Hide icon**, and starts DropBridge if it isn't running.

## Update

DropBridge shows a macOS notification when a new release is out. To update:

```sh
brew update
brew upgrade dropbridge
brew services restart dropbridge
```

`brew upgrade` lists what changed in the new version.

## Uninstall

```sh
brew services stop dropbridge
brew uninstall dropbridge
rm -rf ~/Applications/DropBridge.app  # if you ran dropbridge install-app
rm -rf ~/Library/Application\ Support/dropbridge ~/Library/Caches/dropbridge  # optional: certificate, settings and remembered phone names
```

---

<details>
<summary><b>🩺 Phone not showing up?</b></summary>

Run:

```sh
dropbridge doctor
```

It checks Wi-Fi, AirDrop and the background service, and lists the phones it can see. Common fixes:

- **The phone is asleep.** Unlock it, and it reappears within seconds.
- **Different networks.** Guest Wi-Fi and networks with "client isolation" block it.
- **Local network blocked.** Allow `dropbridge` in System Settings → Privacy & Security → Local Network.
- **Shows as "Android 165" (or another number).** The phone hides its name and your router doesn't know it either, so DropBridge adds the last number of the phone's IP instead. Send one file from the phone to the Mac, or scan the QR code below, and DropBridge remembers the name.
- **Still missing.** Run `dropbridge qr <file>...` and scan the code with the phone's camera app. The files go to the phone as soon as it has scanned the code. Plain `dropbridge qr` only makes the phone show up in AirDrop, with its real name, for a couple of minutes; the phone shows "Connecting" until you drop a file on it.

</details>

<details>
<summary><b>⚙️ Options</b></summary>

```
dropbridge [--auto-accept] [--download-dir <path>] [--test-peer]
dropbridge doctor
dropbridge qr [<file>...]
dropbridge menu
dropbridge install-app
```

| Option | Effect |
| --- | --- |
| `--auto-accept` | Accept incoming files without asking. Anyone on your Wi-Fi could then send you files. |
| `--download-dir <path>` | Where incoming files go (default `~/Downloads`). |
| `--test-peer` | Adds a "dropbridge test" device to AirDrop. It checks the Mac side without a phone. |
| `qr [<file>...]` | Prints a QR code. The files go to the phone that scans it. Without files, the phone shows up in AirDrop. |
| `menu` | Shows the menu bar icon and opens the menu, also after **Hide icon**. Starts DropBridge if it isn't running. |
| `install-app` | Adds DropBridge.app to `~/Applications`. Opening it does the same as `dropbridge menu`. |

The menu bar icon changes **Accept files without asking** and the download folder for the background service; they are saved in `~/Library/Application Support/dropbridge/settings`. Options given on the command line win for that run.

</details>

<details>
<summary><b>⚠️ Limits</b></summary>

- **Same Wi-Fi only.** macOS doesn't let apps use Quick Share's Bluetooth or Wi-Fi Direct modes.
- **Mac ↔ Android only.** iOS doesn't let apps add devices to an iPhone's AirDrop list.
- **Folders arrive as zips.** Quick Share has no folders, so each folder goes as one `.zip`. Folders over 4 GB arrive as separate files.
- **Unofficial.** Neither Apple nor Google supports it, so an OS update can break it.

</details>

<details>
<summary><b>🔧 How it works</b></summary>

For each Quick Share device on your network, DropBridge advertises a matching AirDrop receiver on the Mac's AWDL interface. macOS lists it in Finder like any nearby device. When you drop a file, Finder uploads it to DropBridge over HTTPS. DropBridge unpacks the upload and sends it to the phone over Quick Share. It answers Finder only after the phone has accepted or declined. The Quick Share side uses [rqs_lib](https://github.com/Martichou/rquickshare).

</details>

<details>
<summary><b>🛠️ Development</b></summary>

Want to contribute? Read [CONTRIBUTING.md](CONTRIBUTING.md).

```sh
cargo test
cargo run --release -- --test-peer        # Mac side without a phone
RUST_LOG=dropbridge=debug cargo run --release
```

**Releasing:** add a changelog section below, set `version` in `Cargo.toml`, then push a tag such as `v0.2.0` or `v0.2.0-alpha.1`. Tags with a `-` suffix become pre-releases. Start every changelog entry with `Breaking:`, `Feature:`, `Enhancement:`, `Fix:`, `Security:` or `Docs:`. The release notes list entries in that order, and an untyped entry stops the release.

</details>

## 💛 Support DropBridge

DropBridge is free and open source. If it saves you time, you can help keep it going:

- ⭐ [Star the repo](https://github.com/Aayushkalikote/DropBridge): it's free and helps other people find DropBridge.
- 🍵 [Buy me a chiya](https://www.patreon.com/cw/AayushKalikote): Nepali milk tea, from $3 a month on Patreon.

## Changelog

<details>
<summary><b>v1.0.0</b></summary>

### v1.0.0

- Feature: A menu bar icon shows the phones in AirDrop, recent transfers and new versions. It has a refresh button, the QR code, quick checks and settings: accept files without asking, and the download folder. The background service keeps these settings, so options no longer need a manual start.
- Feature: **Hide icon** and **Stop** in the menu. `dropbridge menu` brings the icon back.
- Feature: `dropbridge install-app` adds a DropBridge app to `~/Applications`, so it shows up in Spotlight and Launchpad. Opening it shows the menu and starts DropBridge if needed.
- Fix: A phone that gets a new IP address no longer stays in AirDrop a second time under the old one until DropBridge restarts.
- Fix: A phone whose Wi-Fi is switched off or out of range leaves AirDrop within seconds while you are looking at it, instead of up to 75 minutes, and comes back when it reconnects. Sending to it fails within half a minute instead of showing "Sending" for 10 minutes.
- Fix: Starting a second DropBridge while one runs stops with a message, instead of showing every phone twice in AirDrop.
- Enhancement: A phone that hides its name shows under the name your Wi-Fi router knows it by, when there is one. It keeps that name when its IP changes, for example with a randomized MAC address. A name the phone has told DropBridge itself still comes first, until the router gives that IP another name. When two phones have the same name, the second one also shows the last number of its IP while both are listed.

</details>

<details>
<summary><b>v0.2.1</b></summary>

### v0.2.1

- Fix: Names stay readable in Finder's share panel. The 🌉 in front of a name could take up the first of its two lines, so "Android phone 165" was cut to "And…165". Phones now show as "<phone name> 📱", and a phone whose name is not known yet as "Android 165 📱".
- Enhancement: Updated the sha2, hkdf, p256 and qrcode libraries to their latest versions.
- Docs: The README has a Support section with a Patreon link, and explains the license in plain words. The repository has a Sponsor button.

</details>

<details>
<summary><b>v0.2.0</b></summary>

### v0.2.0

- Security: Incoming Quick Share files whose names could leave the download folder (such as "../file" or "/Users/you/.zshrc") are declined, also with `--auto-accept`.
- Feature: Links, text and Wi-Fi networks shared from Android are copied to the clipboard instead of being lost with "Received 0 file(s)". A Wi-Fi share copies just the password. **Accept & Open** also opens a web link (http and https only).
- Feature: Links shared to a phone over AirDrop (for example Safari → Share → AirDrop) reach it as a small text file named after the site, instead of showing "Sent" while nothing arrived. Trailing encoded line breaks, which WhatsApp leaves on links, are removed.
- Feature: Folders AirDropped to a phone arrive as one zip each (for example "Trip.zip"), with their structure kept, instead of as loose files. Loose files still arrive one by one, so photos land in the gallery.
- Feature: The Quick Share dialog has an **Accept & Show** button that shows the received file in Finder.
- Enhancement: The "received" notification names the file, for example "Received photo.jpg and 2 more from Pixel 8".
- Enhancement: The Quick Share dialog keeps long file lists and text short.

</details>

<details>
<summary><b>v0.1.2</b></summary>

### v0.1.2

- Fix: Phones show up in Finder's AirDrop as "🌉 <phone name>" instead of "DropBridge - <phone name>". The long prefix made Finder cut the phone name off ("DropBridge - Andro…ne 58"); typical phone names now fit in full.

</details>

<details>
<summary><b>v0.1.1</b> — 2026-10-28 </summary>

### v0.1.1

- Fix: Two Macs running DropBridge near the same phone no longer share one AirDrop entry. Each Mac now shows its own entry for the phone.
- Security: DropBridge only accepts AirDrop from the Mac it runs on. Before, nearby Macs saw its phones in their AirDrop list too, and files sent that way passed through this Mac.
- Fix: Names of Macs that send over Quick Share are no longer remembered, so a phone that later gets the same IP no longer shows a Mac's name.
- Feature: DropBridge checks GitHub once a day for a newer release and shows a macOS notification, once per version. `dropbridge doctor` shows it too.
- Feature: `dropbridge qr <file>...` prints a Quick Share QR code and sends the files to the phone that scans it, even when the phone hides its name or is not found on its own. Without files, the phone shows up in AirDrop under its real name.
- Enhancement: A phone whose name is not known yet shows as "Android phone" plus the last number of its IP (for example "Android phone 165"), so several such phones can be told apart.
- Enhancement: `brew install` and `brew upgrade` list what changed in the new version.

</details>

<details>
<summary><b>v0.1.0</b> — 2026-10-16</summary>

### v0.1.0

- Feature: Android phones on the same Wi-Fi show up in Finder's AirDrop window. Dropped files go to the phone over Quick Share.
- Feature: The Mac shows up in Android's Quick Share sheet. Incoming files ask Accept/Decline with a PIN and land in `~/Downloads`.
- Feature: `dropbridge doctor` checks Wi-Fi, AirDrop and the background service, and lists the phones in reach.
- Feature: Homebrew formula with a `brew services` background service.
- Enhancement: Phones that keep their Quick Share name hidden still work. DropBridge learns a phone's name from its first share and remembers it.

</details>

## License

DropBridge is licensed under the [GNU General Public License v3.0](LICENSE) (GPL-3.0-only). In short:

- You can use, study, change and share it for free, also at work.
- If you share a changed version, share its source code under the same license.
- It comes without any warranty.

The [LICENSE](LICENSE) file has the full terms.

AirDrop is a trademark of Apple Inc. Quick Share is a trademark of Google LLC and Samsung Electronics. DropBridge isn't affiliated with any of them.
