#!/bin/bash
# qa-offline-probe.sh — real account data, no network (APSIS_QA_ONLY=offline-probe).
#   scripts/qa-offline-probe.sh <snapshot-dir> <out-dir> <apsis-binary> <meson-build-dir>
# <snapshot-dir> holds a copy of ~/.local/share/apsis-messenger taken while Apsis was
# stopped (TDLib's database cannot be copied consistently while it runs). The app runs in
# a fresh network namespace (sudo unshare -n, then back to this user) inside
# a headless GUI sandbox, so TDLib cannot reach Telegram and the copied auth key is never used
# beside the live one (that makes Telegram invalidate the session). The copy gets an
# APSIS_QA_SNAPSHOT marker, which the app requires (it also refuses the live directory).
# The probe opens the most recent chats and records metrics only: row overlaps, photo
# sizes, minimum widths, history requests. APSIS_QA_PROBE=offline-secret-chat runs
# New Secret Chat from the compose menu instead (counts only). APSIS_QA_PROBE=offline-profile
# runs the resource profile (src/qa_profile.rs): CPU time, wake-ups, memory and widget counts
# per scripted phase. APSIS_QA_DISPLAY=shell runs it on a headless GNOME Shell with GTK's
# own GPU renderer instead of the default Xvfb and Cairo, for GPU memory and realistic CPU.
# It refuses to start if any network is reachable, and exits non-zero unless the new report
# says all_passed. RUST_BACKTRACE passes through, for a panic's stack.
set -u
SNAP="$1"; OUT="$2"; BIN="$3"; B="$4"
PROBE="${APSIS_QA_PROBE:-offline-probe}"
case "$PROBE" in
  offline-probe|offline-secret-chat|offline-profile) ;;
  *) echo "APSIS_QA_PROBE must be offline-probe, offline-secret-chat or offline-profile" >&2; exit 2 ;;
esac
DISPLAY_MODE="${APSIS_QA_DISPLAY:-x11}"
case "$DISPLAY_MODE" in
  x11|shell) ;;
  *) echo "APSIS_QA_DISPLAY must be x11 or shell" >&2; exit 2 ;;
esac
SANDBOX="${GUI_SANDBOX_SH:?set GUI_SANDBOX_SH to a headless GUI sandbox launcher}"
API="${APSIS_API_ENV:-$HOME/.config/apsis-messenger/api.env}"
# shellcheck source=/dev/null
. "$API"
mkdir -p "$OUT" && rm -f "$OUT/qa_report.json"
# shellcheck disable=SC2016  # the inner programs expand their own positional arguments
sudo unshare -n -- setpriv --reuid="$(id -u)" --regid="$(id -g)" --init-groups -- \
  env -i HOME="$HOME" USER="$USER" LOGNAME="$USER" PATH="$PATH" LANG="${LANG:-C.UTF-8}" \
  XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" TG_API_ID="$TG_API_ID" TG_API_HASH="$TG_API_HASH" \
  RUST_BACKTRACE="${RUST_BACKTRACE:-}" \
  bash -c '
    ip -brief link | grep -v "^lo" | grep -q . && { echo "network interfaces visible, refusing" >&2; exit 9; }
    curl -m2 -s https://telegram.org >/dev/null && { echo "network reachable, refusing" >&2; exit 9; }
    cd "$(dirname "$2")" || exit 1
    "$5" --"$7" --size 1600x1000 -- sh -c '\''
      SNAP="$1"; OUT="$2"; BIN="$3"; B="$4"; PROBE="$5"; MODE="$6"
      T=$(mktemp -d)
      mkdir -p "$T/snapshot" "$T/cfg" "$T/data" "$T/cache" "$T/schemas"
      cp -r --no-dereference "$SNAP" "$T/snapshot/apsis-messenger" || exit 1
      # Plain files and directories only, checked before anything is written into the copy.
      LINKS=$(find "$T/snapshot" -type l -print 2>&1) || { echo "snapshot unreadable: $LINKS" >&2; exit 1; }
      [ -z "$LINKS" ] || { echo "snapshot contains symbolic links, refusing" >&2; exit 1; }
      chmod -R u+w "$T/snapshot"
      ( set -C; : > "$T/snapshot/apsis-messenger/APSIS_QA_SNAPSHOT" ) || exit 1
      cp "$B/data/com.norvitech.ApsisMessenger.gschema.xml" "$T/schemas/" && glib-compile-schemas "$T/schemas"
      # Xvfb has no GPU path: GTK draws with Cairo there. The Shell sandbox keeps the
      # default GTK GPU renderer.
      if [ "$MODE" = x11 ]; then set -- GDK_BACKEND=x11 GSK_RENDERER=cairo; else set -- GDK_BACKEND=wayland; fi
      env "$@" GSETTINGS_BACKEND=memory GSETTINGS_SCHEMA_DIR="$T/schemas" \
        XDG_CONFIG_HOME="$T/cfg" XDG_DATA_HOME="$T/data" XDG_CACHE_HOME="$T/cache" \
        APSIS_UI_RESOURCES_FILE="$B/src/ui/ui-resources.gresource" \
        APSIS_RESOURCES_FILE="$B/data/resources/resources.gresource" \
        APSIS_QA_ONLY="$PROBE" APSIS_QA_DATA_DIR="$T/snapshot/apsis-messenger" \
        timeout 400 dbus-run-session -- "$BIN" --qa-sandbox "$OUT" >"$OUT/stdout.log" 2>"$OUT/stderr.log"
      RC=$?
      rm -rf "$T"
      exit $RC
    '\'' sh "$1" "$2" "$3" "$4" "$6" "$7"
  ' bash "$SNAP" "$OUT" "$BIN" "$B" "$SANDBOX" "$PROBE" "$DISPLAY_MODE"
RC=$?
python3 -c 'import json,sys; sys.exit(0 if json.load(open(sys.argv[1])).get("all_passed") is True else 1)' "$OUT/qa_report.json" 2>/dev/null || { echo "offline probe failed (rc=$RC): see $OUT/qa_report.json" >&2; exit 1; }
exit $RC
