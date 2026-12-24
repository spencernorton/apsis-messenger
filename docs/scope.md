# Apsis Messenger — Project Scope & Design Boundaries

Apsis Messenger is an unofficial native GTK4 / Libadwaita Telegram client for the Linux desktop, built in Rust on TDLib 1.8.71 and WebKitGTK 6. It is currently in **public beta (`v0.30.1`)** on Ubuntu 26.04 LTS (`resolute`), Flatpak and the Snap Store ahead of a `v1.0` release.

## In Scope

1. **Native GNOME / Wayland daily driver.** Smooth frame-clock scrolling, muted inline video autoplay, frameless direct-on-chat emoji and reaction animations, rich article cover link previews (including live composer pre-loading), drag-and-drop multi-file albums, customisable bubble themes, and optional `norvi-window-glass` translucency when present on the host desktop.
2. **End-to-end encrypted Secret Chats & native WebRTC calls.** TDLib Secret Chats with self-destruct timers and key identicon verification, plus in-process 1:1 and group WebRTC voice/video calls with GStreamer `webrtcbin`, echo cancellation, noise suppression, and private `0600` local Opus recording of the other person's audio.
3. **Forum topics & inline reply threads.** Seamless full-height forum topic lists with cursor-anchored CRUD menus, alongside inline expandable reply threads with a vertical spine, stacked replier avatars, and a quick-reply pill.
4. **In-app Telegram Mini Apps.** Native WebKitGTK 6 Web App host with unified proxy routing, theme synchronisation, and `TelegramWebviewProxy` IPC.
5. **Multi-protocol privacy routing & censorship circumvention.** Managed Tor (`plain`, `obfs4`, `snowflake`), VLESS/Reality and Hysteria2 (via optional `sing-box`), Shadowsocks AEAD, SOCKS5-over-TLS, HTTPS CONNECT, SSH dynamic tunnels, and native Telegram proxies with a top-5 lowest-ping sidebar switcher, opt-in kill switch, and failover. Calls, Mini Apps and HTTP fetches follow the same route; what a route cannot carry is never sent directly without asking.
6. **Telegram API Terms compliance & flexible credential custody.** Official release builds may bundle Apsis Messenger's own registered Telegram `api_id`/`api_hash` via release-only CI secrets so users can sign in directly, while keeping zero credentials in source control, supporting local `0600` `~/.config/apsis-messenger/api.env` overrides, and falling back to the guided `my.telegram.org` first-run flow on unconfigured builds.
7. **Zero third-party telemetry & official Telegram behavior.** No NorviTech relay or analytics endpoint; standard read receipts, typing indicators, story views, and official channel sponsored messages follow Telegram's API Terms of Service, paired with local PBKDF2 passcode lock and inactivity auto-offline.

## Out of Scope

- **Telegram API Terms violations.** Apsis Messenger will not ship Ghost Mode (read-receipt/typing/story-view tampering), channel sponsored-message suppression, or leaked/shared third-party API keys.
- **Proprietary cloud relays or proxy networks.** All proxy and Tor routes are configured or hosted by the user (or use public Tor Project transports).
- **Non-Linux desktop ports.** Development targets Linux (GNOME / Wayland and X11) only; macOS and Windows are out of scope.

## Roadmap to `v1.0`

- Complete public beta soak in `resolute-candidate` and promote to `resolute`.
- Package distribution beyond Ubuntu 26.04 LTS (`amd64`), including Flatpak for Ubuntu 24.04, Fedora, and Arch Linux, plus `arm64` builds.
- Continued TDLib updates, GTK 4.22+ patch maintenance (including upstreaming `GtkListView:reversed` where feasible), and broader call interoperability testing across mobile and desktop peers.
