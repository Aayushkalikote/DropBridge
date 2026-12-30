# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

DropBridge is a single macOS-only Rust binary (macOS 26+). It makes Android phones show up in Finder's AirDrop and makes the Mac show up in Android's Quick Share, over the same Wi-Fi.

## Commands

`protoc` is required to build: `rqs_lib` generates its protocol code with it (`brew install protobuf`).

```sh
cargo test --locked                          # what CI runs, plus cargo build --release --locked
cargo test archive::tests::<name>            # one test; unit tests live only in airdrop.rs, app.rs, archive.rs, discovery.rs, inbound.rs, main.rs, menu.rs, names.rs, qr.rs, settings.rs and update.rs
cargo run --release -- --test-peer           # adds a "dropbridge test" AirDrop device; checks the Mac half without a phone
RUST_LOG=dropbridge=debug cargo run --release
cargo run --release -- doctor                # setup checks + lists Quick Share devices in reach
```

Changes that touch AirDrop or Quick Share behaviour need a real Mac and Android phone on the same Wi-Fi; the PR should say what was tested on.

## Architecture

`main.rs` owns the event loop and wires two independent directions together.

**Mac → Android (AirDrop side, written here):**
1. `discovery.rs` browses mDNS for Quick Share (`_FC9F5ED42C8A._tcp`). Devices are keyed by **IPv4**, because the Quick Share endpoint id rotates every few minutes. Removal waits `LOST_GRACE` so the Finder entry does not flicker. `Seen` keeps one address per service, because a phone that changes IP leaves the old one in mdns-sd's cache. A phone that drops off the Wi-Fi sends no goodbye, so `reach` checks listed phones every second while the menu or Finder's AirDrop is open (`watched`), else every 5 s. Gone means `EHOSTDOWN` (no ARP answer, but macOS takes about 2 minutes to notice) or `SILENT_MAX` checks without an answer from a phone that has answered before. The menu's refresh button (`discovery::refresh`) checks at once and searches again. Phones in Everyone mode usually advertise the *hidden* form, so `Event::Found.name` is often `None`, unless the phone scanned the `dropbridge qr` code: `qr.rs` derives keys from `qr.key` and decrypts the name from the endpoint info's QR TLV record (`Event::Found.qr` = the phone scanned our code). `dropbridge qr <file>...` runs its own invisible `RQS` and sends to that phone itself, because the phone waits for the sender to connect.
2. `main::on_discovery` maps each device to a `Peer`. Same IP and name: update the shared `addr` in place. Name changed: re-advertise. Missing names fall back to `names.rs` (`~/Library/Application Support/dropbridge/names.tsv`), learned from inbound transfers, and `Event::Found.router_name` (reverse DNS: Android sends its device name with DHCP). `Names::known` picks: the remembered name wins, unless the router now calls the IP something other than it did when the name was saved, because then another device has the IP. Without either, the name is "Android <last IP byte>". `distinct_name` adds the last IP byte when another peer already has the name, and `drop_spare_numbers` removes it once no other peer does.
3. `advertise_peer` gives each peer its own TLS listener on AWDL (`airdrop::bind` sets `SO_RECV_ANYIF`). It also registers `_airdrop._tcp` through the dns_sd FFI in `bonjour.rs`. Each peer gets its **own hostname** (AAAA record → this Mac's `awdl0` address), because sharingd ignores peers announced under the Mac's own hostname. The service tag is a hash of (ip, name, this Mac's hostname), so Finder keeps one entry across restarts and two Macs bridging one phone do not claim the same hostname.
4. `airdrop.rs` is a fake AirDrop receiver speaking sharingd's HTTPS protocol: `POST /Discover`, `/Ask`, `/Upload`. It drops connections that don't come from this Mac (its `awdl0` address or loopback), so nearby Macs never list or send through its peers. `archive.rs` streams the upload (dvzip frames → zlib → odc cpio) into the spool dir (`~/Library/Caches/dropbridge/<tag>`). It rejects unsafe paths. Quick Share has no folders, so `archive::zip_folders` turns each top-level folder into a stored `<folder>.zip` (CRC up front, no data descriptor: Android's `java.util.zip` can't read stored entries with one; Zip64-sized folders stay loose files). A shared link comes as an `/Ask` with URL strings in `Items` and no `/Upload`, as long as `AIRDROP_FLAGS` has SUPPORTS_URL (0x01); without it the sender announces a `.webloc` it never uploads. `forward_links` sends the links as `Link - <host>.txt` (stock rqs_lib only sends files) and answers the Ask after the phone decides (403 = declined).
5. The peer's `Forward` closure calls `send_files`, which sends via `rqs_lib` and waits on its broadcast channel for Finished/Rejected/etc. Finder gets its HTTP response only after the phone accepts or declines (`SEND_TIMEOUT`).

**Android → Mac (Quick Share side, via `rqs_lib`):** `RQS` runs the receiver. `inbound.rs` watches the channel and asks through an `osascript` dialog (unless auto-accept is on: `--auto-accept` or the menu setting). It declines unsafe file names first, also with `--auto-accept`, because rqs_lib joins them onto the download folder unchecked (`/x` replaces it, `../x` escapes it). At consent rqs_lib only gives text's title (`text_description`); whether it is a link, text or Wi-Fi comes at `Finished` (`text_type`, `text_payload`; `TextPayloadType` isn't exported, so it is matched by its Debug name). On finish it notifies, copies text/links/Wi-Fi passwords with `pbcopy`, and opens http(s) links or reveals files only if the user picked Accept & Open / Accept & Show. Sender names flow back to `names.rs` via the `learn` channel.

**Menu bar (`menu.rs`, `menu.html`, `settings.rs`):** AppKit owns the main thread (`menu::run` never returns); the service runs in `serve` on a tokio runtime in a second thread. The popover is a `WKWebView` showing `menu.html`; the page posts string commands to the `dropbridge` script message handler and Rust answers with `update(<json>)`. Escape everything from the network in the page (`esc`): phone names are untrusted. The state arrives every second, so `render` redraws only when the markup changed; otherwise animations restart. The service publishes phones, transfers and updates into `menu`'s global snapshot. `settings.rs` keeps `settings` (`key=value`) in Application Support; command-line options override it for the run (`set_for_run`). A new download folder takes a restart: `serve` returns `Ok(true)` and `main` execs itself. **Stop** runs `brew services stop` when launchd's `XPC_SERVICE_NAME` is the brew label (`sh.brew.dropbridge` or `homebrew.mxcl.dropbridge`), else quits.

`app.rs`: one DropBridge per user, by `flock` on `dropbridge.pid` in Application Support (a second one bails). `dropbridge menu` sends the running one SIGUSR1 (`menu::show` hops to the main thread with `dispatch2`), or starts it (`brew services start` for a Homebrew install). A Homebrew-installed DropBridge writes `/Applications/DropBridge.app` at every start (`app::ensure`; a formula may not write there, and Finder does not show `~/Applications`), and `dropbridge install-app` does it for other builds. It is a launcher whose executable is a shell script running `<brew prefix>/bin/dropbridge menu`, so it survives `brew upgrade`; the icon is `assets/DropBridge.icns`, made from `icon-full.png`.

`update.rs` checks the GitHub `releases/latest` redirect with `/usr/bin/curl` a minute after start, then hourly and when the menu opens (at most every 5 minutes), and asks once per version with an `osascript` Update/Later dialog (remembered in `update-notified`; not when the menu triggered the check, since it shows the update itself; a notification for non-Homebrew builds). Both Update buttons run `update::upgrade` (`brew update`, `brew upgrade dropbridge`, then checks that the installed version is newer) and restarts by exec; only for Homebrew installs. It only works for releases whose tag matches `version` and has no `-suffix`.

`tls.rs` creates a self-signed RSA cert in `~/Library/Application Support/dropbridge` with `/usr/bin/openssl`. `-addext` is required: without it LibreSSL makes an X.509 v1 cert, which rustls rejects.

## Dependency pins

- `rqs_lib` is pinned to a git rev of Martichou/rquickshare with `default-features = false`.
- `mdns-sd` must stay on the same Martichou fork/branch that `rqs_lib` uses, so only one copy builds. Bump both together.

## Release and packaging

- Every change adds a changelog entry in README.md's **Changelog** section, under `### vX.Y.Z`. Each entry starts with `Breaking:`, `Feature:`, `Enhancement:`, `Fix:`, `Security:` or `Docs:`. `.github/release-notes.sh` turns them into release notes and fails the release on an untyped entry.
- To release: set `version` in `Cargo.toml`, then push tag `vX.Y.Z`. The tag must match the version. A `-suffix` tag becomes a pre-release. `release.yml` builds a universal (arm64 + x86_64) binary.
- `packaging/dropbridge.rb` is the source of truth for the formula in the separate `Aayushkalikote/homebrew-tap` repo. It installs the prebuilt universal binary from the release. For each non-pre-release tag, `release.yml` fills in `url`/`sha256` from `checksums.txt` and pushes it to the tap; this needs the `HOMEBREW_TAP_TOKEN` secret (fine-grained token, Contents read/write on the tap only). Edit the formula here, never in the tap. Homebrew is the only supported install path; the binary is unsigned.
