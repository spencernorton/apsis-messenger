<p align="center">
  <img src="data/icons/com.norvitech.ApsisMessenger.svg" alt="Apsis Messenger icon" width="96">
</p>

<h1 align="center">Apsis Messenger</h1>

<p align="center">
  <strong>A native GTK4 Telegram client for the Linux desktop with secret chats, calls, topics, Mini Apps, and built-in privacy routing.</strong><br>
  Built in Rust with GTK4, Libadwaita, TDLib 1.8.71, and WebKitGTK 6 for Ubuntu 26.04 LTS (public beta).
</p>

<p align="center">
  <a href="https://norvitech.com"><img alt="NorviTech Suite" src="https://img.shields.io/badge/NorviTech-Suite-FD8024.svg"></a>
  <a href="https://github.com/spencernorton/apsis-messenger/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spencernorton/apsis-messenger/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/spencernorton/apsis-messenger/tags"><img alt="Latest release" src="https://img.shields.io/github/v/tag/spencernorton/apsis-messenger?label=release&sort=semver"></a>
  <a href="https://norvitech.com/#install"><img alt="APT repository" src="https://img.shields.io/badge/apt-Ubuntu%2026.04-e95420.svg?logo=ubuntu&logoColor=white"></a>
  <a href="COPYING"><img alt="Licence" src="https://img.shields.io/badge/licence-GPL--3.0--or--later-blue.svg"></a>
  <a href="https://buy.stripe.com/8x26oH2U44f65TRe574wM04"><img alt="Donate" src="https://img.shields.io/badge/donate-Stripe-635bff.svg?logo=stripe&logoColor=white"></a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/hero-dark.png">
    <img alt="Apsis Messenger showing a forum group with a full-height topics column, inline reply thread spine, rich hyperlink previews, and native GTK4 controls." src="docs/screenshots/hero-light.png" width="900">
  </picture>
</p>

*Demonstration state rendered in an isolated sandbox with synthetic messages and fixtures — nothing personal.*

Apsis Messenger is an unofficial native Telegram desktop client for Ubuntu 26.04 LTS (`resolute`) and GNOME Wayland, currently in **public beta** as it approaches a full `v1.0` release. It is a heavily evolved continuation of [Paper Plane](https://github.com/paper-plane-developers/paper-plane) (forked from upstream commit `ab48a3e`), rebuilt around TDLib 1.8.71 with end-to-end encrypted Secret Chats, WebRTC calls, forum topics, inline reply threads, in-app WebKitGTK 6 Mini Apps, and a multi-protocol censorship-circumvention proxy engine. All traffic goes directly to Telegram (or through a proxy/Tor route you configure) with zero telemetry and zero embedded shared API keys.

## What it does

**Native GTK4 & Libadwaita chat ergonomics.** Smooth frame-clock mouse-wheel scrolling, muted inline video autoplay, frameless direct-on-chat emoji and reaction animations, rich article cover link previews (including live composer pre-loading), customisable bubble themes, and optional desktop glass chrome when `norvi-window-glass` is installed.

**End-to-end encrypted Secret Chats & WebRTC calls.** Create and manage TDLib Secret Chats with self-destruct timers and key identicons on Linux desktop, alongside native 1:1 and group WebRTC voice and video calls with acoustic echo cancellation, noise suppression, and private `0600` local Opus call recording.

**Forum topics & inline expandable threads.** Browse forum groups with a seamless full-height topics column and cursor-anchored right-click management (`New Topic`, `Rename`, `Pin`, `Close`, `Delete`). Expand reply threads inline right inside the chat stream with a vertical spine, stacked replier avatars, and a quick-reply pill.

**In-app Telegram Mini Apps & clean external links.** Run Telegram Web Apps natively inside WebKitGTK 6 with unified proxy routing, theme sync, and `TelegramWebviewProxy` IPC, while opening external hyperlinks in your desktop browser without library path leakage.

**Built-in censorship circumvention & top-5 proxy switcher.** Orchestrate managed Tor (plain, `obfs4`, `snowflake`), VLESS/Reality and Hysteria2 (via optional `sing-box`), Shadowsocks AEAD, SOCKS5-over-TLS, HTTPS CONNECT, SSH dynamic tunnels, and native Telegram SOCKS5/HTTP/MTProto proxies — with a sidebar quick-switcher showing your 5 lowest-ping routes, kill switch, and automatic failover.

**Personal Telegram API key onboarding (zero shared ban risk).** Apsis Messenger ships with zero embedded API keys. On first launch, a guided 60-second setup screen walks you through registering your own free personal `api_id` and `api_hash` at `my.telegram.org` and saves them privately (`0600`) on your machine only.

## Install

### Ubuntu 26.04 — from the APT repository

```bash
curl -fsSL https://apt.norvitech.com/setup.sh | sudo sh
sudo apt install apsis-messenger
```

*During the public beta soak, new releases land in the opt-in `resolute-candidate` channel first before promoting to `resolute`. You can also download the `.deb` (with `SHA256SUMS.txt`) directly from [GitHub Releases](https://github.com/spencernorton/apsis-messenger/releases).*

### Other platforms — from source

Ubuntu 26.04 LTS (`resolute`, `amd64`) is currently the only packaged distribution target; Flatpak packages for Ubuntu 24.04, Fedora, and Arch are planned for `v1.0`. To build natively on Ubuntu 26.04:

```bash
scripts/build-native.sh --apt
```

Run `apsis-messenger --doctor` afterwards to verify patched GTK, GStreamer WebRTC plugins, hardware video decoding, and your Telegram API key configuration.

## Documentation

- [CHANGELOG.md](CHANGELOG.md) — release history and upgrade notes.
- [FORK.md](FORK.md) — fork contract, patched GTK 4.22.4 details, and Telegram API credential custody.
- [docs/message-support.md](docs/message-support.md) — supported Telegram message types and media features.
- [docs/scope.md](docs/scope.md) — project scope and design boundaries.
- [NOTICE](NOTICE) — upstream Paper Plane, TDLib, GTK, and third-party licence notices.

## Where your data lives

| Path | Purpose |
|---|---|
| `~/.local/share/apsis-messenger/` | TDLib account databases, managed Tor data, and private `0600` Opus call recordings |
| `~/.config/apsis-messenger/api.env` | Your personal Telegram `TG_API_ID` and `TG_API_HASH` (mode `0600`) |
| `~/.config/apsis-messenger/` | Proxy bridge profiles (`0600`), custom GIF repositories, quick snippets, per-chat wallpapers, auto-translate settings |
| `~/.cache/apsis-messenger/` | Cached GIF thumbnails and temporary media previews |
| `$XDG_RUNTIME_DIR/apsis-messenger/` | Ephemeral `0600` sidecar runtime configuration (removed on exit) |

Nothing leaves your machine except direct connections to Telegram (and any external link, Mini App, map tile server, or proxy/Tor bridge you explicitly invoke); there is no NorviTech relay or telemetry endpoint.

## Contributing and support

- Bugs and feature requests: [open an issue](https://github.com/spencernorton/apsis-messenger/issues/new/choose). Questions: [Discussions](https://github.com/spencernorton/apsis-messenger/discussions).
- Security reports: [private vulnerability reporting](https://github.com/spencernorton/apsis-messenger/security/advisories/new) — see [SECURITY.md](SECURITY.md). There is no e-mail address; that is deliberate.
- Pull requests are welcome; read [CONTRIBUTING.md](CONTRIBUTING.md) first (pull requests are reviewed and squash-merged here).
- If Apsis Messenger saves you time, you can [support its development](https://buy.stripe.com/8x26oH2U44f65TRe574wM04).

## Development

```bash
cargo test                                                        # unit tests (no display required)
meson test -C build validate-desktop validate-gschema             # desktop & GSettings schema checks
lintian --fail-on error,warning dist/deb/*.deb                    # Debian package lint
```

## Licence

[GPL-3.0-or-later](COPYING) © Spencer Norton

Apsis Messenger is a fork of [Paper Plane](https://github.com/paper-plane-developers/paper-plane) (baseline commit `ab48a3e`), inheriting its GPL-3.0-or-later licence. Full upstream attribution and third-party notices (TDLib 1.8.71 BSL-1.0, patched GTK 4.22.4 LGPL-2.1-or-later, OpenStreetMap ODbL) live in [NOTICE](NOTICE).

---

<p align="center">
  <a href="https://norvitech.com"><img alt="Part of the NorviTech Suite — open-source apps for the Linux desktop and the self-hosted stack" src="https://norvitech.com/assets/banner.svg" width="640"></a>
</p>

<p align="center">
  <a href="https://github.com/spencernorton/helios">Helios</a> ·
  <a href="https://github.com/spencernorton/DH-Waypoint">DH-Waypoint</a> ·
  <a href="https://github.com/spencernorton/armiger">Armiger</a> ·
  <a href="https://github.com/spencernorton/arrmes">Arrmes</a> ·
  <a href="https://github.com/spencernorton/endexis">Endexis</a> ·
  <a href="https://github.com/spencernorton/xnote">XNote</a> ·
  <a href="https://github.com/spencernorton/xnote-placement">XNote Placement</a> ·
  <a href="https://github.com/spencernorton/snipsnap">SnipSnap</a> ·
  <a href="https://github.com/spencernorton/conductor">Conductor</a> ·
  <a href="https://github.com/spencernorton/norvi-os">NorviOS</a> ·
  <a href="https://github.com/spencernorton/indigo">Indigo</a> ·
  <a href="https://github.com/spencernorton/roadtrack">Road Track</a> ·
  <a href="https://norvitech.com">norvitech.com</a>
</p>
