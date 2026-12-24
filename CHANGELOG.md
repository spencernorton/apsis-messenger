# Changelog

All notable changes to Apsis Messenger are documented here.

## 0.30.2 — 2026-12-24

Repairs the Flatpak. The last two points are for every package.

- **Flatpak: camera.** Video calls and round videos can use the camera. Your desktop asks once whether Apsis Messenger may; if you said no, the app says where to change that: Settings › Privacy & Security › Cameras. The app still has no access to your other devices.
- **Flatpak: round videos** are recorded with the video encoder that the GNOME runtime has.
- **Flatpak: Launch at Login** works. The switch did nothing before, so please turn it on again.
- **Round videos** use the first camera when the one you chose is not connected, as calls already did.
- **Unplugged camera.** A round video whose recording broke off is no longer sent as a file that nobody can play.

## 0.30.1 — 2026-12-23

Repairs the Snap. The last four points are for the other packages too.

- **Snap: sound.** Voice messages, videos, calls and the ringtone can be heard.
- **Snap: notifications.** New messages show up on the desktop, and a click selects the chat. If another window is in front, GNOME then says that Apsis is ready; click that to bring it forward.
- **Snap: recording and calls.** Voice messages and round videos can be recorded, microphones and speakers are listed, and the screen can be shared in a call.
- **Snap: microphone and camera.** Ubuntu keeps both away from a Snap until you allow them. The app now says so when you record or call, and where to turn them on, and so does `apsis-messenger --doctor`.
- **Snap: desktop.** All icons are there, the app shows the language of your desktop, it runs on Wayland, and Launch at Login works.
- **Round videos** no longer need a video encoder that no package installed, the first one after a pause no longer ends at once, and the picture is cut to a square instead of being squeezed into one. This is for the `.deb` and the Snap: the Flatpak has no access to a camera.
- **Icons.** Five icons that only Ubuntu's own icon set has, or none, are replaced by ones that GNOME's set has too: approve and decline in join requests, the check mark on a selected chat, opening a picture or a Mini App elsewhere, and the Trade folder.
- **Sound server.** Recordings and the ringtone ask PulseAudio first and PipeWire second, as calls already did.
- **Crash.** On Wayland the app could crash when a text field closed in the first moments after the start, for example when you quit at once. The mistake is in GTK, and the app's own copy of GTK is repaired.

## 0.30.0 — 2026-12-23

Security and stability fixes from a review of the whole app, area by area.

- **A sticker cannot take the app down.** Animated stickers are files from strangers, and the library that draws them is C++. It now runs in a process of its own. A sticker that crashes it, hangs it or fills the memory stays blank; every other sticker and the app go on. The process starts with the first animated sticker, uses about 12 MB and ends after a minute without work.
- **Crashes.** Signing out or losing an account, transcribing a voice note that was not played yet, scrolling past one while it loads, a live location that runs out, a map marker that changes, and a damaged passcode record or certificate pin in a proxy link no longer close the app.
- **Web traffic stays on the chosen route.** Mini Apps, link previews and GIF sources follow the connection of the account on screen. While Tor or a proxy bridge starts, restarts or has failed, and until the connection of the account on screen is known, they wait instead of going out directly. Map tiles come and go with the connection. Saved connections are not tested directly as soon as an account uses Tor, and Direct Connection on the sign-in page is refused while "Never connect directly" is on.
- **A broken connection repairs itself.** A bridge whose program ended is started again, with growing pauses up to ten minutes. A change of network renews the open connections. Failover also tries connections that could not be measured and leaves another account's bridge alone.
- **App lock.** Locking hides the chat at once and stops a voice or video message that is being recorded and everything that plays. A running call goes on. Messages about a chat do not show over the lock page, and a hidden Mini App is silent.
- **Drafts.** Text you have typed survives quitting, locking, switching accounts and editing a message. A secret chat's text is never stored at Telegram as a draft, and opening one whose draft holds a link no longer asks Telegram for a preview. Sending a location, a contact or a bot's keyboard button leaves your text alone, and a reply chosen while editing brings back what was being written.
- **Sending.** What you attach, paste or make in a dialog (a poll, a round video, your phone number) goes to the chat it was started in, also when a notification opens another chat or account meanwhile; a text is not scheduled once another chat is open. A comment on a channel's post is never posted in the channel itself when the comments did not load. Closing the send window after pressing Send stops it. A message that Telegram refuses is marked as failed, with the reason. The edited photo is what goes out, also "as file"; sending waits for a running edit, and nothing is sent when the edit failed. Phone photos are edited the way they are shown, and every pasted image keeps its own file.
- **Privacy.** A reply to a story goes to the person who posted it and is only offered where that is possible. Adding a contact does not share your phone number. Notifications respect a chat's "no preview", and spoilers stay hidden in pinned messages, paid media, checklists and gifts.
- **Text and addresses from outside.** Names and bot answers in toasts are shown as plain text. A GIF source is one plain address, its key is sent only to the server it was entered for, and your curl settings cannot move the request off the chosen route. A Mini App's page is held to the app's own site before another one loads.
- **Calls.** One call at a time, in one window, whichever account or profile it was started from. Accept Video no longer switches your camera off, and quitting hangs up first. A camera that is missing, busy or unplugged switches the camera button off; the call connects, the sound and the other person's picture go on, and the camera can be switched on again. It is never replaced by a test picture. A screen share that fails is switched off the same way.
- **Group calls and recordings.** Stop Recording, Mute Speaker and the output device reach every speaker. The others see when you mute, a mute by an admin shows on the button, a refused join closes the microphone, and another camera can be chosen during the call. A saved recording is no longer emptied when a camera joins later. The screen share button in group calls, which reached nobody, is hidden.
- **Memory.** The emoji panel, the story viewer and the GIF source window are freed when they close. Before, every opening stayed in memory, and after a few of them animated emoji stopped playing. This includes the upstream GTK fix for popovers that close with the keyboard focus inside, as a fourth GTK patch.
- **The Telegram chat background** is a soft gradient. It and the falling snow used a kind of shader that no GTK renderer runs any more, so the background had been plain and the snow invisible; the snow is gone.
- **Reduced Motion** in GNOME's settings is followed: stickers and GIFs rest, effects do not play, and a jump marks its message with a still ring. A second jump, tap or reaction starts its animation over instead of being cut short.
- **Chats.** Scheduled messages stay out of the chat until they are sent, a topic shows only its own messages, a jump to a deleted message says so, and a photo that arrives late no longer lands on another person's row. An open comment thread follows new and deleted replies, and the menu of a channel's post offers the thread only where there are comments. The messages about saving, copying, exporting and forwarding, which never appeared, are shown.
- **Group tools.** The member list is current after a change. Member Permissions has a switch for each of the 16 permissions and saves only the ones you moved, so it no longer takes away what it did not show or what another admin has just changed. Approve All and Decline All ask first and say how many people are waiting. A contact added by phone number is looked up at Telegram.
- Two settings that did nothing are gone: the notification sound and the size limit for documents.
- Proxy tunnels use the aws-lc-rs cryptography library and prefer the post-quantum X25519MLKEM768 key exchange.

## 0.29.4 — 2026-12-15

The Snap is ready for the Snap Store; the `.deb` and Flatpak behave as before.

- **Narrower Snap permissions.** WebKitGTK does not start its own sandbox inside a Snap, so Mini App pages run inside the Snap's confinement, and that confinement no longer includes:
  - `home`: files are opened and saved through the desktop's file chooser portal (the launcher forces GTK to use the portals). Files dragged in from a file manager that uses the file transfer portal, such as GNOME Files, still attach; a file the Snap cannot read gets a message pointing to the attach button instead of a failed upload;
  - `gsettings`, which could change any of your desktop settings: the app's own settings are kept in a keyfile in the Snap's data folder. They start from the defaults in this release, because the Snap can no longer read the desktop's settings database where an earlier Snap revision kept them; if you used the Snap before 0.29.4, set your passcode, proxy and kill switch again;
  - `unity7`.
- The Snap's launcher no longer sets `WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS`. Inside a Snap, WebKit never used its bubblewrap sandbox, so the variable only turned the sandbox off in name.
- The Snap declares `network-bind` for managed Tor and the local proxy ports, which listen on loopback.
- The Snap's description lists only the proxies that work in it: SSH tunnels, Snowflake, VLESS/Reality and Hysteria2 need programs the Snap does not include.
- **`--sandbox-probe`** (hidden) checks, inside whatever confinement the app is installed with, that WebKit runs a page's JavaScript with the Mini App settings, that a loopback port can be listened on and, in a Snap, that nothing in the home folder can be opened. It prints the AppArmor label of WebKit's processes where the confinement allows reading it; `APSIS_SANDBOX_PROBE_HOLD_SECS` keeps the web process running so a check outside the Snap can read it instead. The Snap CI job runs it in the installed Snap as a desktop user and requires the web process to run under the Snap's enforced profile.
- Dropped files that cannot be read are left out with a message, in every package.

## 0.29.1 — 2026-12-12

- **Fewer sticker threads.** rlottie starts one rasterizer thread per CPU core the first time it draws a sticker and has no setting for it; Apsis now answers its CPU count question with at most four on the render thread. On a 32-core machine that is 28 fewer threads; rendering real stickers took the same time per frame with 28% less CPU, 87% fewer context switches and 6 MB less memory.

## 0.29.0 — 2026-12-11

Efficiency release: less memory and GPU memory, and less code in release builds.

- **Hardware video decoding is off by default.** A GPU decoder holds GPU memory for as long as any video, GIF or video sticker plays: about 200 MiB of NVIDIA memory and 40 MB of RAM for one 326 px GIF, against none for software decoding. Chat media is small enough to decode cheaply on the CPU. Turn it on in Preferences › Hardware-Accelerated Video Decoding for long, high-resolution videos; `--doctor` now reports software decoding as OK.
- **Animated stickers use less memory.** Rendered Lottie frames are cached only when at least half the animation fits in the 8 MiB per-sticker budget (a large sticker held the whole budget to skip a few frames per loop), and a sticker that leaves the screen (scrolled away, picker closed, window hidden) drops its cache.
- **Freed memory goes back to the system.** The allocator keeps two arenas instead of up to eight per CPU core, and while the window is hidden the app returns freed memory every five minutes instead of once (a `--background` start that never showed the window did not return it at all).
- **Less work per Telegram update.** Updates are parsed straight into their types, without an intermediate JSON tree.
- **Fewer proxy wake-ups.** A relayed proxy connection checks its idle limits every 10 s instead of every second; stopping the proxy still closes its connections at once.
- **Less code in release builds.** The QA sandbox, showcase screenshots, proxy self-tests and their test hooks build only with the `qa` feature (`meson -Dqa=true` or `cargo build --features qa`), so `--qa-sandbox` and `--showcase-screenshots` are no longer in release packages.

## 0.28.2 — 2026-12-07

Official release builds now include registered Apsis Messenger Telegram API credentials:

- **Out-of-the-box sign-in on official release packages:** Release builds (`.deb`, Flatpak, and Snap) now compile in Apsis Messenger's dedicated registered Telegram API credentials through release CI so new installs can sign in immediately without manual `my.telegram.org` setup. Source checkouts remain free of hardcoded credentials, and user overrides (`~/.config/apsis-messenger/api.env`, `/etc/apsis-messenger/api.env`, `TG_API_ID`/`TG_API_HASH`, or `--client-id`/`--client-secret`) continue to take precedence.
- **Diagnostics:** `apsis-messenger --doctor` now reports `registered app credentials (built into this binary)` distinctly from user-supplied `api.env`/environment overrides.

## 0.28.0 — 2026-12-06

Telegram API Terms of Service alignment, build-time app credential wiring, and call teardown hardening:

- **Telegram API Terms compliance (§§1.4, 3.3):**
  - Removed Ghost Mode (read-receipt, typing, story-view, and online-status suppression), its headerbar button, Preferences switch, `Ctrl+Shift+G` shortcut, and GSettings key.
  - Removed channel sponsored-message blocking (`block-sponsored-messages`). Official Telegram channel sponsored messages now render in channels with `sponsored`/`recommended` labels, caption formatting for media ads, and a clickable action button routed through Apsis's link confirmation checks.
- **Registered API credential support (zero secrets in source):**
  - `api_credentials` now reads optional compile-time `APSIS_BUILD_TG_API_ID` and `APSIS_BUILD_TG_API_HASH` build environment variables when `-Dtg_api_id=0`, letting official release builds sign in out of the box once release CI secrets are configured while keeping zero credentials in source control or build logs.
  - Priority remains CLI flags > runtime env > `~/.config/apsis-messenger/api.env` > `/etc/apsis-messenger/api.env` > built-in > guided first-run `my.telegram.org` prompt.
- **WebRTC call teardown hardening:**
  - Serialized `set_camera_enabled` and `set_screen_share_enabled` via dedicated per-sender mutexes, cleared `camera_encoder` before teardown, rolled back partially added branches on link failure, and locked element states before transitioning to `NULL` and awaiting completion in `teardown_elements` so the live `PLAYING` pipeline cannot re-promote tearing-down elements.
- **Install documentation:** updated README install instructions to lead with APT / `.deb` and the signed `flatpak.norvitech.com` repository, and marked Ubuntu Snap Store availability accurately as pending Canonical review.

## 0.27.0 — 2026-12-05

Security release from a review of the whole app, area by area. Each finding was checked against the code before it was fixed.

- **Calls are bound to their end-to-end encryption.** GStreamer's DTLS accepts whatever certificate the other side presents, and `webrtcbin` only checks that a fingerprint was announced. A relay or anyone else on the media path could therefore have completed the handshake in the peer's place and listened in, despite the encrypted signalling and the emoji check. Apsis now compares every certificate the other side presents with the fingerprints in its end-to-end encrypted signalling (or the group call's join answer). Until they match, nothing is sent: the send gates stay shut. On a mismatch the call ends with an explanation. A new QA lab call with a tampered fingerprint verifies the refusal.
- **Calls:** remote candidates that name this computer in other spellings (`::ffff:127.0.0.1`, `0.0.0.0/8`, the reserved class E range) are dropped. A handshake without a fingerprint is refused. A relay-only call fails instead of quietly using direct candidates, and one call accepts at most 256 remote candidates.
- **Nothing bypasses the proxy, Tor or "Never connect directly":**
  - Location and venue maps load OpenStreetMap tiles only on a direct route. Otherwise they show the pin without tiles.
  - Proxy and proxy-link tests, which dial the proxy from this computer, are refused in those modes, and the import dialog says so.
  - A proxy link from a chat that points at this computer or its link-local network is refused.
  - A link a Mini App asks to open needs a click or key press in the page just before it. While a proxy or Tor is in use it is always confirmed, because the browser connects on its own.
  - Mini Apps have WebRTC, camera/microphone streams, script-opened windows, modal dialogs and the inspector switched off explicitly.
- **Chats that restrict saving content, and self-destructing messages:**
  - Their text can no longer be copied, selected for copying, batch-copied, exported or transcribed, as in Telegram's own apps. The flag is tracked as it changes, and a transcript export re-checks it with TDLib before writing.
  - Desktop notifications no longer carry secret-chat or self-destructing text.
  - Spoilers are masked in notifications, the chat list and reply quotes.
  - A reply to spoiler or view-once media no longer shows or downloads a clear thumbnail.
- **Links:**
  - Only web, mail, phone and Telegram targets become clickable in rich text. Story captions and poll explanations now go through the app's link checks instead of GTK's default handler, which would open any scheme.
  - Addresses containing bidi overrides or zero-width characters are refused.
  - Hidden mail links and web links behind bot buttons, including a bot's callback answer, are shown and confirmed before they open.
  - Joining a chat from a link is no longer the dialog's default answer.
- **Passcode lock:**
  - The back-off after wrong passcodes survives quitting and restarting.
  - A window opened while locked, such as an incoming call, appears only after unlocking. Before, it flashed the caller's name and then stayed hidden.
  - A file chooser left open when the lock engages can no longer write, send or import anything.
  - D-Bus requests to switch chats or add an account do nothing while locked.
- **Files:**
  - Exports replace the destination with a fresh `0600` file, never rewriting an existing file in place.
  - Markdown transcripts escape message text, so a message can no longer forge entries or carry HTML.
  - Many more launchable types (Flatpak refs, `.jnlp`, `.lnk`, `.url`, macro-enabled Office documents, more scripts) are confirmed before opening, and so is a file whose type cannot be read.
  - Sender file names lose bidi and invisible characters, both where they are shown and where they are offered as save names.
  - Image headers are checked against the size limits before GTK decodes them, including GIF repository previews, now capped at 16 megapixels. The document thumbnail no longer falls back to GTK's unlimited loader.
- **Local proxy bridge, Tor and GIF repositories:**
  - Bridge clients must finish the SOCKS handshake within 5 seconds, so slow local connections cannot hold its slots.
  - Tor runs under the parent-death supervisor.
  - Tor's log is parsed only from its own notices.
  - `ssh` tunnels ignore agent and X11 forwarding from `~/.ssh/config`.
  - GIF repository items are trusted only on the repository's own origin.
  - Downloaded GIF clips may use only the mp4/WebM/GIF demuxers in ffmpeg.
- **Secret chats:** the 4-emoji fingerprint is removed. It was non-standard (no other app shows it) and too short to rely on. The identicon and hex key that Telegram's apps show remain, and an unreadable key hash shows nothing instead of a made-up fingerprint.
- Sticker models are cached under a SHA-256 key, and the logout heading escapes the account name.

Known limits, documented rather than changed in this release:
- The passcode locks the interface but does not encrypt TDLib's database at rest. Use full-disk encryption.
- Another local user on the same computer could use an active `ssh -D` tunnel's or Tor's SOCKS port.
- The Snap's WebKit sandbox and plugs need work before it is published.
- A Mini App page can still send blind requests to services on this computer, as any web page in a browser can.
- A proxy link's host name is checked when it is tested; TDLib looks the name up again whenever it connects, as for any proxy added by name.

## 0.26.0 — 2026-12-05

Apsis uses less memory and does less work for the same result; nothing looks or behaves differently. Measured with the new resource profile on a copy of a real account, offline, with GTK's GL renderer:

- **Starting in the background:** a `--background` start no longer loads the GL driver and GStreamer until the window first shows or a media file opens: 101 MiB less resident memory (270 → 169 MiB) while it waits.
- **Chat history:** the reply-thread strip under a message (about 25 widgets, including a text entry) is built only for messages that have a thread. A scrolled chat keeps 31% fewer widgets (6,400 → 4,445), scrolling takes about 12% less CPU, and memory is 11 MiB lower.
- **Pictures:** profile photos, stickers, photos and thumbnails shown in several places at once (a sender's photo beside each of their messages, a sticker sent many times) are decoded and uploaded to the GPU once and shared while any of them is on screen. A file that changes is decoded again.
- **Background chats:** chats whose history is not on screen keep up to 200 incoming messages cached (2,000 before; your own messages stay, for editing the last one) and no longer ask what may be done with each new message until the chat opens. 1,200 messages arriving in the background take half the CPU and a quarter of the wake-ups.
- **Hidden window:** memory freed while the window was open is returned to the system once it has stayed hidden for 30 seconds (20 MiB in the profile).
- **Smaller savings:** pointer motion no longer re-checks the lock and presence settings on every event; the settings read per scroll step or per row reuse one settings object; a chat that keeps its place in the list (a new message in the top chat) keeps its row instead of having it rebuilt; the chat header's "last seen" refresh pauses while the window is hidden; animated sticker frames reach GTK without a copy; the launcher badge is sent only when the unread count changes; screen sharing scales the picture down before converting its colours (on a 4K screen, a ninth of the conversion work); the call route check builds its ICE probe once.
- **QA:** `APSIS_QA_PROBE=offline-profile scripts/qa-offline-probe.sh` records CPU time, wake-ups, memory, widget counts and cached messages per scripted phase on a copy of an account, offline; `APSIS_QA_DISPLAY=shell` runs it with GTK's GPU renderer.

## 0.25.4 — 2026-12-05

The first public release with the 0.25.3 changes: the GTK, GStreamer and WebKit Rust bindings move to the `glib` 0.20 generation, fixing RUSTSEC-2024-0429 (see 0.25.3 below). Nothing changes in the app.

- **Tests:** the ordering test that runs a real TDLib client now waits for TDLib to report the client closed before it stops its receive thread. Before, the test binary could abort at exit after every test had passed.

## 0.25.3 — 2026-12-05

- **Dependencies:** the GTK, Libadwaita, GStreamer, WebKit, libshumate and libsoup Rust bindings move to their next generation: `glib`/`gio` 0.20, `gtk4` 0.9, `libadwaita` 0.7, `gstreamer` 0.23, `webkit6` 0.4 and `libshumate` 0.6. This fixes RUSTSEC-2024-0429, an unsound iterator over string-array variants in `glib` 0.19 that Apsis never used. The closure-capture macros use the new syntax. Nothing changes in the app.

## 0.25.2 — 2026-12-04

- **Dependencies:** `serde_with` 3.24.0 for GHSA-7gcf-g7xr-8hxj, a panic when serializing with `KeyValueMap` on an empty sequence or map. Apsis does not use `KeyValueMap`, so this is a precaution. `serde_json` moves to 1.0.154 with it. The Flatpak cargo sources follow the new lock file.

## 0.25.1 — 2026-12-04

The first public release since 0.22.1. It contains every change listed below for 0.22.2 through 0.25.0; 0.25.0 is the security and reliability release (see its section in [CHANGELOG.md](https://github.com/spencernorton/apsis-messenger/blob/v0.25.1/CHANGELOG.md)). Against 0.25.0 itself only a test changed; the application is the same.

- **Tests:** the QA snapshot guard test no longer assumes it runs without root privileges, as container builds run the tests as root.

## 0.25.0 — 2026-12-04

A security and reliability release: a review of the whole application, with every finding fixed, plus the features that were left half-done.

### Security and privacy
- **Calls follow your connection route.** When a proxy or Tor carries Telegram, or Telegram's peer-to-peer setting forbids direct connections, calls use relayed connections only and never offer your local or public addresses; through a SOCKS5/HTTP proxy or the built-in bridge the relay connections go through it. If the proxy cannot carry call media (MTProto and web proxies), Apsis asks before calling directly, and with "Never connect directly" on it refuses.
- **Mini Apps** stay on the app's own HTTPS origin (other links open in your browser); camera, microphone, location and notification requests are denied and downloads are blocked; the page bridge answers only the app's own top frame; an open Mini App re-applies its route or closes when your connection changes. "Open in Browser" and "Copy URL" no longer include the signed launch data, and a URL with a backslash or user info can no longer make Apsis treat a remote host as local and skip the proxy.
- **Local speech-to-text and GIF repositories:** a "local" endpoint must be `localhost` or a private IP address (names such as `127.0.0.1.example.com` no longer pass), and the checked address is the one connected to. Responses are size-capped, redirects are limited to public HTTPS hosts, and a malformed reply no longer crashes the app.
- **Passcode lock:** locking hides every other window (media viewer, chat info, stories, calls, Preferences) and withdraws notifications already shown; incoming-call notifications are redacted while locked; wrong passcodes back off; new passcodes use 600 000 PBKDF2 rounds; a notification's Mark as Read does nothing while locked; the lock engages after first-run setup and counts time asleep.
- **Spoiler, view-once and timed media** are no longer downloaded or shown in the clear in the chat: they appear blurred with "tap to reveal" / "tap to view". Media in protected chats and self-destructing media can no longer be saved or opened in other apps.
- **Downloaded files:** executable and script types (.desktop, .sh, .AppImage, .jar, .py, .exe, .html …) ask before opening and offer to show the folder instead; every external app starts with a clean environment.
- **Links:** a link whose text shows a different site than it opens asks first and shows the real host; `tel:` links and `tg://msg_url` clipboard writes ask first; `mailto:` links can no longer attach files.
- **Proxies:** proxy links from chats are added disabled, tested, and used only if they answer; a pasted link with a multibyte character no longer crashes the app; SSH jump hosts are validated hop by hop; Tor and SSH SOCKS listeners accept only the app's own connections; a corrupt bridge-profile file is kept as a backup instead of being overwritten; the kill switch fails closed while the route is unknown.
- **Call signaling** validates every peer-supplied field (no SDP injection), caps remote video size and candidates, and wipes call keys from memory when a call ends.
- **Dependencies:** `time` 0.3.55 (RUSTSEC-2026-0009), `gettext-rs` 0.8 (locale set before any thread starts), `anyhow`, `event-listener`, and the image decoders (`image` 0.25.10, `png` 0.18, `zune-jpeg` 0.5).

### Fixes
- **Calls:** hanging up, a declined or a failed call closes the call window, stops the ringtone and releases the camera and microphone; a second incoming call is declined as busy instead of taking over the first; a call whose media cannot start is ended; recordings never overwrite each other, contain only the call, and keep their last seconds when recording stops or the call ends.
- **Chat history:** reactions, edits and pins show on messages loaded by scrolling; no repeated history requests at the top of a chat; reading far back no longer jumps when a message arrives; switching chats quickly no longer mixes their loading; opening a chat marks only the messages you actually see as read; Jump to First Unread goes to the first unread message; batch delete offers "for everyone" only when every message allows it.
- **Composer:** a message or edit that fails to send is kept instead of cleared; editing no longer saves the edited text as the chat's draft; a GIF goes to the chat it was picked in; quiz answers map to the right option; mute and unmute follow each chat's own notification scope.
- **Settings:** privacy changes keep your per-user exceptions; chat folders no longer lose their chats when saved before they loaded; "Restrict" clears every send permission.
- **Login:** Telegram's email address and email code steps are supported instead of closing the app; unsupported steps show a page with Log Out.
- Chat folders deleted elsewhere no longer close the app; chats with equal order no longer vanish from the list; logging out one of several accounts keeps the account switcher in order; closing the window without background mode shuts down cleanly.
- **Reply threads:** opening the replies under a message (or View Thread) inside a forum topic or another message's thread listed everything posted there before it; it now shows only the replies to that message.
- A document downloaded once no longer offers the download again after switching chats.
- **Media:** recycled rows show the right photo; recorders stop with the app and never fall back to the shared `/tmp`; ffmpeg and ffprobe get deadlines; large images decode off the main thread with size limits.

### Features
- Wayland screen sharing through the desktop portal; the call window shows when the other side mutes or turns off the camera; the ringtone plays on your chosen call output.
- Bot buttons: website login (`LoginUrl`) with a confirmation, and Copy Text. `startgroup` / `startchannel` bot links add the bot to a group or channel you pick.
- Hashtags and cashtags open search; bot commands go into the message bar; card numbers copy; media timestamps seek voice and audio messages.
- Chat info: member lists page and search past the first 40; banned and restricted lists with unban; restriction duration; an admin rights editor; shared media, files and links load more.
- Chat folders: choose included, excluded and pinned chats.
- Preferences: Terminate All Other Sessions, Remove Profile Photo, username availability check.
- Mini Apps: popups, close confirmation, and an answer for every request.
- Transcript export pages through the whole chat, with progress and Cancel.
- Per-chat wallpapers: solid colour and Telegram theme backgrounds; dim and blur are set where they apply.

### Packaging and project
- The upstream project's names are gone from the code, settings, environment variables and translations; its credit stays in NOTICE, `debian/copyright` and About.
- Removed the one-time import from pre-0.22 installs.
- The Lottie sticker player and the download progress ring are Apsis's own code, replacing two unlicensed git dependencies; animated stickers are size-checked and rendered off the main thread.
- The package ships the licence notices of every bundled Rust crate (`/usr/share/doc/apsis-messenger/third-party-crates.txt`).
- CI checks version consistency, validates the AppStream metadata and smoke-tests the installed package through its RUNPATH; release builds reuse GTK/TDLib only when their inputs match; integer settings have ranges; development builds keep separate settings.
- Translations follow the current strings.

## 0.24.4 — 2026-12-04

### Features
- **Reaction Profile Pictures:** message reaction pills now show up to 3 overlapping circular profile pictures of the people who added each reaction (resolving TDLib's `recent_sender_ids`, async-fetching uncached senders safely, and inferring 1:1 private/secret chat participants when omitted). For 1–3 known reactors the redundant count is hidden; for 4+ reactors the up-to-3 avatars appear beside the total count (`5`, `1.2K`), with reactor names shown on hover. Anonymous channel reactions continue showing the formatted count cleanly.

## 0.24.3 — 2026-12-04

### Features
- **12 Chat Bubble Styles:** added 8 new selectable bubble styles alongside Sculpted, Grouped Pills, Frosted Glass, and Crisp Card — **Ribbon Accent**, **Liquid Droplet**, **Outline Ink**, **Machined Chamfer**, **Tactile Cushion**, **Liquid Prism**, **Top-Notch Classic**, and **Open Stream** — with custom Cairo geometry (`chamfer`, `droplet`, `prism`, `top-notch`), wallpaper-aware translucency, and live message row layout sync (top cluster avatars for Top-Notch & Open Stream, left-aligned outgoing transcript rows for Open Stream).
- **Studio Split-Pane Appearance Settings:** redesigned **Preferences → Appearance** into a pinned side-by-side workspace with a full-height Live Chat Preview on the left and categorized sub-tabs (**Bubbles (12)**, **Colors**, **Typography**, **Wallpaper**, **Profiles**) on the right. All 12 bubble styles, corner radius, animations, theme palettes, accents, fonts, and wallpapers update the pinned preview live with zero scroll-back, deduplicating redundant dropdowns and automatically folding vertically on narrow windows (< 900 sp).

## 0.24.2 — 2026-12-03

### Fixes
- **New Secret Chat closed the app:** the contact picker (New Secret Chat, New Message, Contacts) asks Telegram's library (TDLib) for your contacts. TDLib first describes each contact it has not described yet, then answers with their ids, but Apsis could handle the answer before those descriptions, look up a contact it did not know yet and abort. Updates and answers now go through one queue in TDLib's order, so an answer reaches the code waiting for it only after every update sent before it. Search results, group member lists and older history pages name users the same way and are covered too.

### QA
- `APSIS_QA_PROBE=offline-secret-chat scripts/qa-offline-probe.sh …` runs New Secret Chat on a copy of the real account without network: the picker loads the contacts, a secret chat starts (TDLib creates it locally) and stays open. `RUST_BACKTRACE` passes through to the app.
- A unit test starts a real TDLib client and checks that its first answer is handed over only after the updates TDLib sent before it.

## 0.24.1 — 2026-12-02

### Fixes
- **History requests (rate limiting):** opening a chat filled the view with an unbounded loop of 2-message `getChatHistory` pages while the scroll position stayed at the top. In a view with no size yet (a chat opened while the window was hidden) that never ended: a user's journal showed Telegram delaying `messages.getHistory` (FLOOD_WAIT) every ~30 s for 40 minutes. The fill now loads whole pages (30, then 40) for at most 6 requests and stops once the view is full; a view that is not shown loads one page and tops itself up when it appears or grows.
- **Narrow windows with real chats:** your title bar buttons (minimize, maximize, close), a bot's Mini App and Commands buttons and photo albums (a fixed 420 px) still made some chats wider than a phone-narrow window. Below 460 px the chat is compact: search, call, video chat and topics buttons move into the ⋮ menu (Voice Call, Video Call, Start or Join Video Chat), the round-video button hides and the message field can shrink further. Albums follow the bubble width, and bubbles in a phone-narrow chat use most of the row.
- The New Message item showed its shortcut twice.
- The send arrow / microphone swap now animates when you start typing or clear the field (in 0.24.0 typing took a separate path that skipped it).

### QA
- `scripts/qa-live-input.sh` (inside a sandboxed headless GNOME Shell session) plays real input through Mutter's RemoteDesktop (touchpad swipe and scroll, right-click, click) against the chat fixture.
- `scripts/qa-offline-probe.sh` opens a copied account in a sandbox without network, so TDLib can never use the copied key online, and measures row overlaps, photo sizes, minimum widths and history requests on real chats.

## 0.24.0 — 2026-12-02

### Features
- **Delete, clear and leave chats:** the chat list's right-click menu (and the chat's ⋮ menu) has **Clear History…**, **Delete Chat…** for one-to-one, secret and Saved Messages chats, and **Leave Group…** / **Leave Channel…**. The dialogs offer what Telegram allows for that chat: "Also delete for <name>" in one-to-one chats, and **Delete for Everyone** for owners of a group or channel. Deleting a secret chat closes it first; leaving a basic group also removes it from the list.
- **Compose button:** a ✎ button at the top of the chat list (and Ctrl+N) starts a **New Message**, a **New Secret Chat** (pick a contact; the end-to-end encrypted chat opens) or a **New Group / Channel**.
- **Bigger profile photos:** sender photos beside group messages are 42 px (were 32), the chat list's are 54 px (were 48), and contacts, search results and the forward picker use 40 px.
- **3D bubbles:** the default sculpted bubbles are lit from above — a lighter top and darker bottom, a bright top rim and shaded bottom rim, and a contact shadow plus a soft lift shadow. The tail matches the bubble's bottom colour and has its own shadow.
- **Motion like Telegram:**
  - A new message's row opens on a spring, so older messages glide up instead of jumping, while the bubble rises from under the message bar, fades in and grows from its corner (the Bubble animation preference picks Snappy, Spring, Calm or Off).
  - **Swipe to reply:** a sideways two-finger swipe on a message pulls it aside with a reply badge; let go past the badge's threshold to reply. The message springs back.
  - The reply/edit bar rises above the message bar, and the message you reply to glows briefly.
  - Opening a chat slides its messages in; a chat that newly appears in the list (one you just started or joined) slides in; an unread badge pops when its count goes up; the send arrow and microphone swap with a spin.

### Fixes
- **Resizing:** the chat no longer clips at the right edge between 560 and about 810 px wide, or below about 490 px. The chat's minimum width fell from 492 to 300 px (icon buttons in the selection bar; smaller floors for the thread reply field and the message field), and the chat list folds away below 600 px instead of 560 px, so the list and the chat always fit side by side.
- **Message clusters:** when a message arrives from the same sender, the previous message hands over the sender's photo and the bubble tail. Before, both kept them until the chat was reopened.
- **Sending:** when Telegram confirms a sent message, it is swapped in place instead of removed and added again, so its entrance no longer replays and the list updates once.
- **Leave from the chat menu:** leaving a group from the chat's ⋮ menu aborted the app (it looked for the chat list above the chat view).

## 0.23.3 — 2026-12-02

### Fixes
- **Icon:** the app icon looked small on the dock because its rounded square filled only 87.5% of the icon canvas, while neighbouring apps fill about 97–100%. The artwork (and the Devel icon) is rescaled so it fills 97%.

## 0.23.2 — 2026-12-01

### Diagnostics
- **Video chats** log joining (camera, microphone), Telegram's answer, media starts and restarts (for example, to add the camera), rejoin requests, failures and leaving. Before, a failed media start or join only showed a toast.
- **Media health:** every 15 s a running call logs how many frames your camera and the others' video delivered and the microphone and speaker peaks. It warns when no media or no audio chain runs, so a call that "connects" but carries nothing shows in the journal.

## 0.23.1 — 2026-12-01

### Fixes
- **Calls — your camera while it rings:** a video call showed your camera only once the other side had answered and the call's media was running, so while ringing (or if nobody answered) you never saw yourself. The camera now shows in the corner as soon as you start a video call, or when you switch it on before the call connects. It is handed to the call when it connects. An incoming call does not turn your camera on before you answer.
- **Calls — camera list:** only devices that capture video are offered (a camera's metadata nodes gave no picture); two capture nodes of one camera show their path.
- **Calls — diagnostics:** call states, Telegram's call errors and end reasons, the protocol and server kinds offered, the signaling message types sent and received, the camera used and connection changes are logged at info by default, with no addresses, keys or fingerprints. Signaling dropped because it arrived before the call's media or key is now a warning.
- The call card says "Video call" for a video call.

## 0.23.0 — 2026-12-01

### Features
- **@mentions in the message bar:** typing `@` in a group or supergroup lists the members it matches (TDLib `searchChatMembers`) above the message bar. Up/Down move, Enter or Tab inserts, Escape closes, and typing carries on in the entry. Members with a username are inserted as `@username`. Members without one are inserted by name (bold, underlined) and sent as a `[Name](tg://user?id=…)` mention, so they are notified.

## 0.22.2 — 2026-12-01

### Fixes
- **Forum topics layout:** beside the side topic list, the message bar, in-chat search and pinned-message banner now sit in the conversation column only; the topic list runs from the title bar to the bottom edge. The hidden voice-recording timer no longer widens the composer, so the side list still fits the default window.
- **Forum topic list loading:** a failed `getForumTopics` is logged and retried (2 s, 5 s, 15 s) while the chat stays open, instead of leaving an empty list over the whole group's mixed history.
- **Shared Telegram session after migration:** the one-time migration copies a legacy pre-0.22 Messenger account, auth key included. Apsis now asks such a legacy instance to quit while both would use the same session (Telegram answers concurrent use with `406 AUTH_KEY_DUPLICATED`), and moves its start-at-login entry to Apsis.

## 0.22.1 — 2026-11-30

App Store packaging and storefront metadata release for **Apsis Messenger** (`com.norvitech.ApsisMessenger`).

### Highlights
- **Ubuntu App Store (Snap) packaging:** Added `snap/snapcraft.yaml` (`core26` + `gnome` extension, strict confinement) bundling private patched GTK 4.22.4, TDLib 1.8.71, GStreamer WebRTC plugins, and managed Tor (`obfs4proxy`).
- **Flathub (Flatpak) packaging:** Added `packaging/flatpak/com.norvitech.ApsisMessenger.yml` (`org.gnome.Platform` 50), offline `cargo-sources.json`, `flathub.json`, and `scripts/flatpak-sources.sh`.
- **Storefront AppStream metainfo & HiDPI feature screenshots:** Upgraded `com.norvitech.ApsisMessenger.metainfo.xml` with light/dark branding colours, OARS 1.1 content ratings, Telegram discovery keywords, and 2x HiDPI screenshots covering forum topics, Secret Chats, WebRTC calls, Tor/proxy privacy routing, and bubble themes.
## 0.22.0 — 2026-11-29

First public beta release of **Apsis Messenger** (`com.norvitech.ApsisMessenger`) for Ubuntu 26.04 LTS (`resolute`).

### Highlights
- **Dedicated app identity and seamless upgrade migration:** Re-identified as `com.norvitech.ApsisMessenger` (`/usr/bin/apsis-messenger`, `/com/norvitech/apsis-messenger/`) for full co-installability with the upstream app, with automatic non-destructive one-time migration from the legacy pre-0.22 directories and GSettings.
- **Zero-liability personal Telegram API setup:** Removed all hardcoded test API credentials and added a guided first-run setup screen that stores your own free personal `api_id` and `api_hash` locally in `0600 ~/.config/apsis-messenger/api.env`.
- **Native Ubuntu 26.04 `.deb` packaging:** Bundles stripped private patched GTK 4.22.4 and TDLib 1.8.71 in `/usr/lib/x86_64-linux-gnu/apsis-messenger/` with ELF `RUNPATH` (no `LD_LIBRARY_PATH` leakage to browsers or external apps) and publishes `upstream-source.tar.gz` alongside `source.tar.gz` for LGPL/GPL compliance.
- **Bespoke Apsis Messenger icon and adaptive glass default:** New GNOME HIG vector application and symbolic icons; desktop glass chrome now enables automatically only when compositor blur (`norvi-window-glass`) is installed, keeping stock Ubuntu crisp and opaque by default.
- **Full desktop feature set carried into beta:** End-to-end encrypted Secret Chats, WebRTC voice & video calls, forum topics with full-height sidebar and right-click management, inline expandable reply thread spine, in-app WebKitGTK 6 Mini Apps, frameless direct-on-chat emoji & reaction animations, rich article cover link previews, smooth mouse-wheel scrolling, muted video autoplay, top-5 lowest-ping proxy/bridge switcher (Tor, VLESS, Shadowsocks, obfs4, SSH, SOCKS5, MTProto), opaque click/right-click profile dialogs, and clean quit / Dock lifecycle.
