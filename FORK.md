# Apsis Messenger — Fork Notes, Patched GTK, and Credential Custody

Apsis Messenger (`com.norvitech.ApsisMessenger`) is an active, GPL-3.0-or-later
continuation forked from [Paper Plane](https://github.com/paper-plane-developers/paper-plane)
at upstream commit `ab48a3e` (June 2024).

## Architecture and Native Dependencies

- **Runtime stack:** Rust, GTK 4.22.4, Libadwaita 1.9+, TDLib `1.8.71`
  (`f10611ee1f03f91ddae8185483a1ccfd3d664668`), WebKitGTK 6.0, GStreamer 1.28+
  (`webrtcbin`, `opus`, `vp8`, `nice`), `libshumate`, and `librlottie`.
- **Target OS:** Ubuntu 26.04 LTS (`resolute`, `amd64`).
- **Private libraries:** Stock Ubuntu GTK4 does not expose `GtkListBase:reversed`,
  which chat history requires, and Ubuntu does not package `libtdjson`. The
  Debian package installs stripped private copies of patched `libgtk-4.so.1.2200.4`
  and `libtdjson.so.1.8.71` in `/usr/lib/x86_64-linux-gnu/apsis-messenger/` and
  sets ELF `RUNPATH` on `/usr/bin/apsis-messenger` so the system GTK4 is never
  touched and child apps (browsers, mail handlers) never inherit private libraries.
- **GTK 4.22.4 patches (`build-aux/`):**
  1. `gtk-reversed-list-4.22.patch` — adds `GtkListBase:reversed` for bottom-up
     chat history scrolling.
  2. `gtk-gstsink-gl-context-leak-4.22.patch` — backports upstream GTK fixes
     releasing GStreamer GL contexts on disposal while marking the Wayland EGL
     display foreign.
  3. `gtk-gstmediafile-play-last-ref-4.22.patch` — keeps `GstPlaySignalAdapter`
     alive until `GstPlay` disposal so closing playing videos never releases the
     last reference on GStreamer's streaming thread.
  4. `gtk-hidden-focus-leak-4.22.patch` — backports the upstream GTK fix for popovers that
     were never freed when they closed with the keyboard focus inside.
  5. `gtk-wayland-input-stale-context-4.22.patch` — fixes a crash on Wayland when a text field
     closes in the app's first moments (the fix proposed in GTK issue 8458, still open upstream).

## Telegram API Credentials

No API credentials are ever committed to source control. Official release builds
may compile in Apsis Messenger's own registered Telegram `api_id`/`api_hash`
through release-only CI build environment variables (`APSIS_BUILD_TG_API_ID` /
`APSIS_BUILD_TG_API_HASH`), while local/source builds compile with zero embedded
credentials and open a guided first-run screen for registering your own free key
at `https://my.telegram.org/apps` (saved mode `0600` to
`~/.config/apsis-messenger/api.env`).

Resolution order:
1. `--client-id` and `--client-secret` CLI flags
2. `TG_API_ID` and `TG_API_HASH` environment variables (stripped from the process environment at startup so child processes never inherit them)
3. `~/.config/apsis-messenger/api.env`
4. `/etc/apsis-messenger/api.env`
5. Optional build-time registered `api_id`/`api_hash`
6. First-run setup prompt

## Building from Source

See `scripts/build-native.sh` and `debian/rules` for the exact build recipe on
Ubuntu 26.04 LTS. Run `apsis-messenger --doctor` to verify GStreamer WebRTC,
hardware video decode, patched GTK, and API credential configuration.
