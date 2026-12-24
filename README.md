<p align="center">
  <img src="data/icons/com.norvitech.ApsisMessenger.svg" alt="Apsis Messenger icon" width="96">
</p>

<h1 align="center">Apsis Messenger</h1>

<p align="center">
  <strong>A native GTK4 Telegram client for the Linux desktop with secret chats, calls, topics, Mini Apps, and built-in privacy routing.</strong><br>
  Built in Rust with GTK4, Libadwaita, TDLib 1.8.71, and WebKitGTK 6 for Ubuntu, GNOME, and Wayland (public beta).
</p>

<p align="center">
  <a href="https://norvitech.com/apsis-messenger/"><img alt="Website" src="https://img.shields.io/badge/norvitech.com-Apsis%20Messenger-FD8024.svg"></a>
  <a href="https://github.com/spencernorton/apsis-messenger/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/spencernorton/apsis-messenger/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/spencernorton/apsis-messenger/tags"><img alt="Latest release" src="https://img.shields.io/github/v/tag/spencernorton/apsis-messenger?label=release&sort=semver"></a>
  <a href="https://snapcraft.io/apsis-messenger"><img alt="Snap Store" src="https://img.shields.io/badge/Snap%20Store-apsis--messenger-82BEA0.svg?logo=snapcraft&logoColor=white"></a>
  <a href="COPYING"><img alt="Licence" src="https://img.shields.io/badge/licence-GPL--3.0--or--later-blue.svg"></a>
  <a href="https://buy.stripe.com/8x26oH2U44f65TRe574wM04"><img alt="Donate" src="https://img.shields.io/badge/donate-Stripe-635bff.svg?logo=stripe&logoColor=white"></a>
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/main-dark.png">
    <img alt="Apsis Messenger Telegram client showing a forum group with a full-height topics column, inline reply thread spine, rich hyperlink previews, and native GTK4 controls." src="docs/screenshots/main-light.png" width="900">
  </picture>
</p>

*Demonstration state rendered in an isolated sandbox with synthetic messages and fixtures — nothing personal.*

**Apsis Messenger** is an unofficial native **Telegram desktop client** for Linux (Ubuntu 26.04 LTS, GNOME, and Wayland), currently in **public beta** as it approaches a full `v1.0` release. It is built around TDLib 1.8.71 with end-to-end encrypted Secret Chats, WebRTC voice and video calls, forum topics, inline expandable reply threads, official channel sponsored messages, in-app WebKitGTK 6 Telegram Mini Apps, and a built-in multi-protocol censorship-circumvention proxy engine. All traffic goes directly to Telegram (or through a proxy/Tor route you configure) with zero third-party telemetry.

## Feature tour

<table>
  <tr>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/secret-chats-dark.png">
        <img alt="End-to-end encrypted Telegram Secret Chat with Layer 46+ key identicon and self-destruct timer" src="docs/screenshots/secret-chats-light.png">
      </picture>
      <br><sub><strong>End-to-end encrypted Secret Chats</strong> — Layer 46+ key identicons and key fingerprints, and self-destruct timers on Linux desktop.</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/privacy-routing-dark.png">
        <img alt="Built-in Tor, bridges, VLESS, MTProto proxies, kill switch, and anti-telemetry controls" src="docs/screenshots/privacy-routing-light.png">
      </picture>
      <br><sub><strong>Built-in Tor &amp; multi-protocol routing</strong> — Managed Tor (obfs4/Snowflake), VLESS/Reality, MTProto, fail-closed kill switch, and anti-telemetry toggles.</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <img alt="Native encrypted Telegram WebRTC voice and video calls with live quality indicators" src="docs/screenshots/calls-dark.png">
      <br><sub><strong>Native WebRTC voice &amp; video calls</strong> — 1:1 and group calls with acoustic echo cancellation, 4-emoji encryption check, relayed routing through your proxy, and local recording of the other side.</sub>
    </td>
    <td width="50%" align="center">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/themes-dark.png">
        <img alt="Live chat bubble themes and appearance customization in dark and light modes" src="docs/screenshots/themes-light.png">
      </picture>
      <br><sub><strong>Live chat bubble themes</strong> — Paired dark and light palettes, custom wallpapers, typography controls, and optional desktop glass chrome.</sub>
    </td>
  </tr>
</table>

## What it does

**Native GTK4 & Libadwaita Telegram ergonomics.** Smooth frame-clock mouse-wheel scrolling, muted inline video autoplay, frameless direct-on-chat emoji and reaction animations, rich article cover link previews (including live composer pre-loading), customisable bubble themes, and optional desktop glass chrome when `norvi-window-glass` is installed.

**End-to-end encrypted Secret Chats & WebRTC calls.** Create and manage TDLib Secret Chats with self-destruct timers and key identicons on Linux desktop, alongside native 1:1 and group WebRTC voice and video calls with acoustic echo cancellation, noise suppression, private `0600` local Opus recording of the other person's audio (your own microphone is not mixed in), Wayland screen sharing in 1:1 calls through the desktop portal, and calls that follow your proxy settings (relayed-only connections, with an explicit prompt if your proxy cannot carry call media).

**Forum topics & inline expandable threads.** Browse Telegram forum groups with a seamless full-height topics column and cursor-anchored right-click management (`New Topic`, `Rename`, `Pin`, `Close`, `Delete`). Expand reply threads inline right inside the chat stream with a vertical spine, stacked replier avatars, and a quick-reply pill.

**In-app Telegram Mini Apps & clean external links.** Run Telegram Web Apps natively inside WebKitGTK 6 with unified proxy routing, theme sync, and `TelegramWebviewProxy` IPC, while opening external hyperlinks in your desktop browser without library path leakage.

**Built-in censorship circumvention & top-5 proxy switcher.** Orchestrate managed Tor (plain, `obfs4`, `snowflake`), VLESS/Reality and Hysteria2 (via optional `sing-box`), Shadowsocks AEAD, SOCKS5-over-TLS, HTTPS CONNECT, SSH dynamic tunnels, and native Telegram SOCKS5/HTTP/MTProto proxies — with a sidebar quick-switcher showing your 5 lowest-ping routes, an opt-in kill switch ("Never connect directly"), and automatic failover. MTProto and web proxies carry only Telegram's own traffic: Mini Apps, GIF search and calls ask before connecting directly while one is your route.

**Telegram API credentials (ready to sign in + local override).** Source builds carry no hardcoded credentials and launch into a guided 60-second setup screen for your own `api_id` and `api_hash` from `my.telegram.org`. Official release builds support Apsis Messenger's own registered Telegram API ID when configured in release CI, while still allowing you to override credentials privately (`0600`) in `~/.config/apsis-messenger/api.env`.

## Install

### Ubuntu 26.04 (`.deb`)

Download the `.deb` package and `SHA256SUMS.txt` from the [latest release](https://github.com/spencernorton/apsis-messenger/releases/latest) into one folder, open a terminal there and run:

```bash
sha256sum --check --ignore-missing SHA256SUMS.txt &&
sudo apt install ./apsis-messenger_*_amd64.deb
```

*The stable channel of the NorviTech APT repository does not have Apsis Messenger yet.*

### Flatpak (Ubuntu 24.04, Fedora, Arch, and other Linux distros)

```bash
flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak remote-add --if-not-exists norvitech https://flatpak.norvitech.com/norvitech.flatpakrepo
flatpak install norvitech com.norvitech.ApsisMessenger
```

*Signed OSTree repository with automatic `flatpak update` support (bundles patched GTK 4.22.4 and TDLib 1.8.71 against GNOME 50 from Flathub). You can also download a standalone `.flatpak` bundle from [norvitech.com/apsis-messenger](https://norvitech.com/apsis-messenger/#install) or build locally from `packaging/flatpak/com.norvitech.ApsisMessenger.yml`.*

*Your desktop asks once whether Apsis Messenger may use the camera, at your first video call or round video. On a desktop that does not share cameras with Flatpak apps, `flatpak override --user --device=all com.norvitech.ApsisMessenger` allows it.*

### Ubuntu App Store (Snap)

```bash
sudo snap install apsis-messenger
```

*Strictly confined `core26` Snap, built and confinement-tested in CI (`snap/snapcraft.yaml`). Mini App pages run inside the Snap's confinement, which has no access to your home folder: files are opened and saved through the desktop's file chooser, and files dragged from GNOME Files arrive through its file transfer portal. SSH tunnels, Snowflake, VLESS/Reality and Hysteria2 are not available in the Snap; use the `.deb` for those.*

*Voice messages, round videos and calls need your permission once: turn on “Record audio” and “Use your camera” in Settings › Apps › Apsis Messenger, or run `sudo snap connect apsis-messenger:audio-record` and `sudo snap connect apsis-messenger:camera`.*

### From source (Ubuntu 26.04)

```bash
scripts/build-native.sh --apt
```

Run `apsis-messenger --doctor` afterwards to verify patched GTK, GStreamer WebRTC plugins, hardware video decoding, and your Telegram API key configuration.

## Documentation

- [Website & overview](https://norvitech.com/apsis-messenger/) — product page, full feature showcase, and install guide.
- [CHANGELOG.md](CHANGELOG.md) — release history and upgrade notes.
- [FORK.md](FORK.md) — fork contract, patched GTK 4.22.4 details, and Telegram API credential custody.
- [docs/message-support.md](docs/message-support.md) — supported Telegram message types and media features.
- [docs/scope.md](docs/scope.md) — project scope and design boundaries.
- [NOTICE](NOTICE) — upstream attribution, TDLib, GTK, and third-party licence notices.

## Where your data lives

| Path | Purpose |
|---|---|
| `~/.local/share/apsis-messenger/` | TDLib account databases, managed Tor data, and private `0600` Opus recordings of the other person's call audio |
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
appstreamcli validate --pedantic data/com.norvitech.ApsisMessenger.metainfo.xml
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
  <a href="https://github.com/spencernorton/apsis-messenger">Apsis Messenger</a> ·
  <a href="https://github.com/spencernorton/mailbox">Mailbox</a> ·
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
  <a href="https://github.com/spencernorton/nighthawk-omada-shim">Nighthawk Omada Shim</a> ·
  <a href="https://github.com/spencernorton/netgear-rs700s-firmware">Netgear RS700S Firmware</a> ·
  <a href="https://norvitech.com">norvitech.com</a>
</p>
