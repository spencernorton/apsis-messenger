#!/bin/sh
# qa-sandbox.sh — Fully isolated headless interactive, visual & live WebRTC
# loopback QA sandbox for Messenger (apsis-messenger).
#
# Never touches real user GSettings, TDLib sessions, or live messenger.service.
# Uses private Xvfb, private D-Bus session, memory GSettings backend, and
# temp XDG directories cleaned up deterministically on exit.
#
# Usage:
#   scripts/qa-sandbox.sh [--bin PATH] [--ui-resources PATH] [--resources PATH] [--out-dir DIR]
# GTK_PREFIX selects the private patched GTK (default /opt/messenger).
# The binary must be a qa build (meson -Dqa=true or cargo build --features qa): release
# packages leave the sandbox out.
set -eu

BIN="${BIN:-/usr/bin/apsis-messenger}"
UI_RES="${APSIS_UI_RESOURCES_FILE:-}"
APP_RES="${APSIS_RESOURCES_FILE:-}"
OUT_DIR=""

while [ $# -gt 0 ]; do
    case "$1" in
        --bin) BIN="$2"; shift 2 ;;
        --ui-resources) UI_RES="$2"; shift 2 ;;
        --resources) APP_RES="$2"; shift 2 ;;
        --out-dir) OUT_DIR="$2"; shift 2 ;;
        -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

for tool in Xvfb dbus-run-session ffmpeg ffprobe python3; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "missing required sandbox tool: $tool" >&2
        exit 1
    }
done

[ -x "$BIN" ] || { echo "binary not executable: $BIN" >&2; exit 1; }
"$BIN" --help-all 2>/dev/null | grep -q -- --qa-sandbox || {
    echo "$BIN has no --qa-sandbox: build it with meson -Dqa=true or cargo build --features qa" >&2
    exit 1
}

SANDBOX_TMP="$(mktemp -d "${TMPDIR:-/tmp}/messenger-qa-sandbox.XXXXXX")"
if [ -z "$OUT_DIR" ]; then
    OUT_DIR="$SANDBOX_TMP/output"
fi
mkdir -p "$OUT_DIR" "$SANDBOX_TMP/xdg-config" "$SANDBOX_TMP/xdg-data" "$SANDBOX_TMP/xdg-cache"

XVFB_PID=""
cleanup() {
    if [ -n "$XVFB_PID" ] && kill -0 "$XVFB_PID" 2>/dev/null; then
        kill "$XVFB_PID" 2>/dev/null || true
        wait "$XVFB_PID" 2>/dev/null || true
    fi
    rm -rf "$SANDBOX_TMP"
}
trap cleanup EXIT INT TERM

# Pick an unused X display
DISP_NUM=93
while [ -e "/tmp/.X${DISP_NUM}-lock" ]; do
    DISP_NUM=$((DISP_NUM + 1))
done

Xvfb ":${DISP_NUM}" -screen 0 1440x960x24 -nolisten tcp >/dev/null 2>&1 &
XVFB_PID=$!
sleep 1

# The schema of the build under test, so that keys newer than the installed app exist.
BUILD_SCHEMA="$(dirname "$(dirname "${APP_RES:-.}")")/com.norvitech.ApsisMessenger.gschema.xml"
if [ -n "$APP_RES" ] && [ -f "$BUILD_SCHEMA" ] && command -v glib-compile-schemas >/dev/null 2>&1; then
    mkdir -p "$SANDBOX_TMP/schemas"
    cp "$BUILD_SCHEMA" "$SANDBOX_TMP/schemas/"
    glib-compile-schemas "$SANDBOX_TMP/schemas"
    export GSETTINGS_SCHEMA_DIR="$SANDBOX_TMP/schemas"
fi

STDERR_LOG="$OUT_DIR/qa_stderr.log"
STDOUT_LOG="$OUT_DIR/qa_stdout.log"

echo "==> Running isolated Apsis Messenger QA Sandbox on :${DISP_NUM} (bin=$BIN)"
# Media with an audio track plays into GStreamer's fake sink: a muted player would still
# open a stream on the machine's sound device.
set +e
DISPLAY=":${DISP_NUM}" \
GDK_BACKEND=x11 \
GSK_RENDERER=cairo \
GST_PLUGIN_FEATURE_RANK="${GST_PLUGIN_FEATURE_RANK:-fakeaudiosink:MAX}" \
WEBKIT_DISABLE_DMABUF_RENDERER=1 \
GSETTINGS_BACKEND=memory \
XDG_CONFIG_HOME="$SANDBOX_TMP/xdg-config" \
XDG_DATA_HOME="$SANDBOX_TMP/xdg-data" \
XDG_CACHE_HOME="$SANDBOX_TMP/xdg-cache" \
APSIS_UI_RESOURCES_FILE="$UI_RES" \
APSIS_RESOURCES_FILE="$APP_RES" \
LD_LIBRARY_PATH="${GTK_PREFIX:-/usr/lib/x86_64-linux-gnu/apsis-messenger}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
timeout "${QA_SANDBOX_TIMEOUT:-420}" dbus-run-session -- "$BIN" --test-dc --qa-sandbox "$OUT_DIR" \
    >"$STDOUT_LOG" 2>"$STDERR_LOG"
RUN_RC=$?
set -e

echo "==> Sandbox exit code: $RUN_RC"
cat "$STDOUT_LOG"

CRIT_HITS="$(grep -E "Gtk-CRITICAL|GLib-GObject-CRITICAL|Adwaita-CRITICAL|Gdk-CRITICAL|Adwaita-WARNING.*deprecated|panicked at" "$STDERR_LOG" || true)"
if [ -n "$CRIT_HITS" ]; then
    echo "==> CRITICAL GTK/GLib/Adwaita/Rust errors or deprecations detected in stderr:" >&2
    printf '%s\n' "$CRIT_HITS" >&2
fi

if [ ! -f "$OUT_DIR/qa_report.json" ]; then
    echo "==> Missing qa_report.json! Tail of stderr:" >&2
    tail -n 40 "$STDERR_LOG" >&2
    exit 1
fi

python3 - "$OUT_DIR/qa_report.json" <<'PY'
import sys, json
data = json.load(open(sys.argv[1]))
print(json.dumps(data, indent=2))
if not data.get("all_passed", False):
    sys.exit(1)
PY
REPORT_RC=$?

if [ "$RUN_RC" -ne 0 ] || [ "$REPORT_RC" -ne 0 ] || [ -n "$CRIT_HITS" ]; then
    echo "==> QA SANDBOX FAILED (run_rc=$RUN_RC report_rc=$REPORT_RC)" >&2
    exit 1
fi

echo "==> QA SANDBOX PASSED (0 GTK/Adwaita criticals or deprecations, TLS/SPKI/SS Proxy Bridge + WebKit6 Kill-Switch, Degraded netsim WebRTC + AEC3/VA-API, E2EE Secret Chats, Micro-Benchmarks & visual captures verified)"
