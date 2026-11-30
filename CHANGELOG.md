# Changelog

All notable changes to Apsis Messenger are documented here.

## 0.22.1 — 2026-11-30

App Store packaging and storefront metadata release for **Apsis Messenger** (`com.norvitech.ApsisMessenger`).

### Highlights
- **Ubuntu App Store (Snap) packaging:** Added `snap/snapcraft.yaml` (`core26` + `gnome` extension, strict confinement) bundling private patched GTK 4.22.4, TDLib 1.8.71, GStreamer WebRTC plugins, and managed Tor (`obfs4proxy`).
- **Flathub (Flatpak) packaging:** Added `packaging/flatpak/com.norvitech.ApsisMessenger.yml` (`org.gnome.Platform` 50), offline `cargo-sources.json`, `flathub.json`, and `scripts/flatpak-sources.sh`.
- **Storefront AppStream metainfo & HiDPI feature screenshots:** Upgraded `com.norvitech.ApsisMessenger.metainfo.xml` with light/dark branding colours, OARS 1.1 content ratings, Telegram discovery keywords, and 2x HiDPI screenshots covering forum topics, Secret Chats, WebRTC calls, Tor/proxy privacy routing, and bubble themes.

## 0.22.0 — 2026-11-29

First public beta release of **Apsis Messenger** (`com.norvitech.ApsisMessenger`) for Ubuntu 26.04 LTS (`resolute`).

### Highlights
- **Dedicated app identity and seamless upgrade migration:** Re-identified as `com.norvitech.ApsisMessenger` (`/usr/bin/apsis-messenger`, `/com/norvitech/apsis-messenger/`) for full co-installability with upstream Paper Plane, with automatic non-destructive one-time migration from legacy `paper-plane` / `messenger` directories and GSettings.
- **Zero-liability personal Telegram API setup:** Removed all hardcoded test API credentials and added a guided first-run setup screen that stores your own free personal `api_id` and `api_hash` locally in `0600 ~/.config/apsis-messenger/api.env`.
- **Native Ubuntu 26.04 `.deb` packaging:** Bundles stripped private patched GTK 4.22.4 and TDLib 1.8.71 in `/usr/lib/x86_64-linux-gnu/apsis-messenger/` with ELF `RUNPATH` (no `LD_LIBRARY_PATH` leakage to browsers or external apps) and publishes `upstream-source.tar.gz` alongside `source.tar.gz` for LGPL/GPL compliance.
- **Bespoke Apsis Messenger icon and adaptive glass default:** New GNOME HIG vector application and symbolic icons; desktop glass chrome now enables automatically only when compositor blur (`norvi-window-glass`) is installed, keeping stock Ubuntu crisp and opaque by default.
- **Full desktop feature set carried into beta:** End-to-end encrypted Secret Chats, WebRTC voice & video calls, forum topics with full-height sidebar and right-click management, inline expandable reply thread spine, in-app WebKitGTK 6 Mini Apps, frameless direct-on-chat emoji & reaction animations, rich article cover link previews, smooth mouse-wheel scrolling, muted video autoplay, top-5 lowest-ping proxy/bridge switcher (Tor, VLESS, Shadowsocks, obfs4, SSH, SOCKS5, MTProto), opaque click/right-click profile dialogs, and clean quit / Dock lifecycle.
