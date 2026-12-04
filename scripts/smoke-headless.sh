#!/bin/sh
# smoke-headless.sh — run headless GTK4 + TDLib smoke test for Apsis Messenger.
#
# Launches apsis-messenger inside an isolated D-Bus session and Xvfb display with
# temporary XDG directories, instantiates composite GTK/Blueprint templates
# (including ApsisChatHistory's GtkListBase:reversed list view), and verifies TDLib
# reaches its post-parameters authorization state without panicking.
#
# Usage:
#   scripts/smoke-headless.sh [--build-dir DIR] [--binary PATH] [--use-runpath]
#
# --use-runpath: set no LD_LIBRARY_PATH, so an installed package must find its private
# libraries through the binary's ELF RUNPATH (LD_LIBRARY_PATH would take precedence).
set -eu

PREFIX="${PREFIX:-/usr}"
GTK_PREFIX="${GTK_PREFIX:-/usr/lib/x86_64-linux-gnu/apsis-messenger}"
BUILD_DIR=""
BIN=""
USE_RUNPATH=0

usage() {
    sed -n '2,13p' "$0"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --build-dir)
            [ $# -ge 2 ] || { echo "--build-dir requires an argument" >&2; exit 2; }
            BUILD_DIR="$2"; shift 2 ;;
        --binary)
            [ $# -ge 2 ] || { echo "--binary requires an argument" >&2; exit 2; }
            BIN="$2"; shift 2 ;;
        --use-runpath)
            USE_RUNPATH=1; shift ;;
        -h|--help)
            usage; exit 0 ;;
        *)
            echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

for tool in dbus-run-session xvfb-run glib-compile-schemas; do
    command -v "$tool" >/dev/null 2>&1 || {
        echo "missing required tool: $tool" >&2
        exit 1
    }
done

if [ -n "$BUILD_DIR" ]; then
    BUILD_DIR=$(cd -- "$BUILD_DIR" >/dev/null && pwd)
    if [ -z "$BIN" ]; then
        BIN="$BUILD_DIR/src/apsis-messenger"
    fi
elif [ -z "$BIN" ]; then
    BIN="$PREFIX/bin/apsis-messenger"
fi

if [ ! -x "$BIN" ]; then
    echo "missing executable binary: $BIN" >&2
    exit 1
fi

TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/messenger-smoke.XXXXXX")
cleanup() {
    fusermount -u -z "$TMP_DIR/runtime/doc" 2>/dev/null || true
    fusermount -u -z "$TMP_DIR/runtime/gvfs" 2>/dev/null || true
    rm -rf "$TMP_DIR" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

mkdir -p \
    "$TMP_DIR/home" \
    "$TMP_DIR/data" \
    "$TMP_DIR/cache" \
    "$TMP_DIR/config" \
    "$TMP_DIR/runtime"
chmod 700 "$TMP_DIR/runtime"

if [ "$USE_RUNPATH" -eq 1 ]; then
    unset LD_LIBRARY_PATH
    if ! readelf -d "$BIN" | grep -Eq '(RUNPATH|RPATH).*apsis-messenger'; then
        echo "ERROR: $BIN has no RUNPATH to its private library directory" >&2
        readelf -d "$BIN" | grep -E 'RUNPATH|RPATH' >&2 || true
        exit 1
    fi
    echo "==> Library resolution (RUNPATH only):"
    ldd "$BIN" | grep -E 'libgtk-4|libtdjson'
    if ldd "$BIN" | grep -E 'libgtk-4|libtdjson' | grep -vq '/apsis-messenger/'; then
        echo "ERROR: GTK or TDLib does not resolve to the private library directory" >&2
        exit 1
    fi
else
    for libdir in \
        "$PREFIX/lib" \
        "$PREFIX/lib/aarch64-linux-gnu" \
        "$PREFIX/lib/x86_64-linux-gnu" \
        "$GTK_PREFIX/lib" \
        "$GTK_PREFIX/lib/aarch64-linux-gnu" \
        "$GTK_PREFIX/lib/x86_64-linux-gnu"
    do
        if [ -d "$libdir" ]; then
            LD_LIBRARY_PATH="${libdir}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
        fi
    done
    export LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}"
fi

if [ -n "$BUILD_DIR" ]; then
    RES_FILE="$BUILD_DIR/data/resources/resources.gresource"
    UI_RES_FILE="$BUILD_DIR/src/ui/ui-resources.gresource"
    SCHEMA_XML="$BUILD_DIR/data/com.norvitech.ApsisMessenger.gschema.xml"
    for req in "$RES_FILE" "$UI_RES_FILE" "$SCHEMA_XML"; do
        if [ ! -f "$req" ]; then
            echo "missing build artifact: $req" >&2
            exit 1
        fi
    done
    mkdir -p "$TMP_DIR/schemas"
    cp "$SCHEMA_XML" "$TMP_DIR/schemas/"
    glib-compile-schemas "$TMP_DIR/schemas"
    export GSETTINGS_SCHEMA_DIR="$TMP_DIR/schemas"
    export APSIS_RESOURCES_FILE="$RES_FILE"
    export APSIS_UI_RESOURCES_FILE="$UI_RES_FILE"
fi

export HOME="$TMP_DIR/home"
export XDG_DATA_HOME="$TMP_DIR/data"
export XDG_CACHE_HOME="$TMP_DIR/cache"
export XDG_CONFIG_HOME="$TMP_DIR/config"
export XDG_RUNTIME_DIR="$TMP_DIR/runtime"
export XDG_DATA_DIRS="$PREFIX/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export GSETTINGS_BACKEND="memory"
export GIO_USE_VFS="local"
export GTK_USE_PORTAL="0"
export GSK_RENDERER="cairo"
export LIBGL_ALWAYS_SOFTWARE="1"
export NO_AT_BRIDGE="1"

echo "==> Checking binary version: $BIN"
"$BIN" --version

echo "==> Running headless GTK + TDLib smoke test"
LOG_FILE="$TMP_DIR/smoke.log"
set +e
dbus-run-session -- xvfb-run -a -s "-screen 0 1280x800x24" \
    "$BIN" --test-dc --smoke-test >"$LOG_FILE" 2>&1
rc=$?
set -e

cat "$LOG_FILE"

if [ "$rc" -ne 0 ]; then
    echo "ERROR: headless smoke run exited with status $rc" >&2
    exit "$rc"
fi

if ! grep -Fq "SMOKE_OK: templates instantiated and TDLib auth state reached" "$LOG_FILE"; then
    echo "ERROR: SMOKE_OK marker not found in output" >&2
    exit 1
fi

if grep -Eq "panicked at|Invalid property|failed to build template|CRITICAL" "$LOG_FILE"; then
    echo "ERROR: unexpected panic or GTK template error in smoke output" >&2
    exit 1
fi

echo "==> Headless smoke test passed."
