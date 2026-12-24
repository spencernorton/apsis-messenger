#!/bin/sh
# build-native.sh — build Apsis Messenger natively with Meson/Cargo.
# No Flatpak, no Snap. See FORK.md.
#
# Usage:
#   scripts/build-native.sh [--prefix DIR] [--tdlib source]
#                           [--apt] [--configure-only] [--gtk-only] [--clean]
#
# --gtk-only builds and installs the private patched GTK (GTK_PREFIX, default
# /opt/messenger) when its patches are not current, and nothing else.
# --configure-only stops once Meson is configured; a missing TDLib is only
# configured (its tdjson.pc gives Meson the version), not built or installed.
#
# Environment:
#   PREFIX          install prefix (default /usr/local)
#   TG_API_ID       optional build-time Telegram api_id (default: 0 — configured on first launch)
#   TG_API_HASH     optional build-time Telegram api_hash (default: empty — configured on first launch)
#   BUILD_ROOT      out-of-tree build dir (default ~/.cache/messenger-build)
#   JOBS            parallel jobs (default: nproc)
set -eu

PREFIX="${PREFIX:-/usr/local}"
TDLIB_MODE="source"
DO_APT=0
CONFIGURE_ONLY=0
GTK_ONLY=0
DO_CLEAN=0
BUILD_ROOT="${BUILD_ROOT:-$HOME/.cache/messenger-build}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"

# TDLib the vendored bindings (vendor/tdlib-rs) are generated for; meson.build pins it too.
TDJSON_VERSION="1.8.71"
TDLIB_COMMIT="f10611ee1f03f91ddae8185483a1ccfd3d664668"

SRC_DIR=$(cd -- "$(dirname -- "$0")/.." >/dev/null && pwd)

usage() {
    sed -n '2,19p' "$0"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX="$2"; shift 2 ;;
        --tdlib) TDLIB_MODE="$2"; shift 2 ;;
        --apt) DO_APT=1; shift ;;
        --configure-only) CONFIGURE_ONLY=1; shift ;;
        --gtk-only) GTK_ONLY=1; shift ;;
        --clean) DO_CLEAN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

case "$TDLIB_MODE" in
    source) ;;
    # The prebuilt archives (melix99/tdjson-ci) stop at 1.8.19.
    prebuilt) echo "no prebuilt tdjson $TDJSON_VERSION exists; use --tdlib source" >&2; exit 2 ;;
    *) echo "--tdlib must be source" >&2; exit 2 ;;
esac

as_root() { if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi }

log() { printf '%s\n' "==> $*"; }

APT_PACKAGES="build-essential meson ninja-build pkg-config cargo rustc \
clang cmake gperf gettext blueprint-compiler desktop-file-utils git \
libgtk-4-dev libadwaita-1-dev libshumate-dev librlottie-dev libssl-dev \
libsqlite3-dev zlib1g-dev libgstreamer1.0-dev \
libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-nice libwebkitgtk-6.0-dev ffmpeg"

if [ "$DO_APT" -eq 1 ]; then
    # Only what is missing: naming a package that is already installed makes
    # apt upgrade it, and on a machine in use that pulls in unrelated upgrades.
    missing=""
    for pkg in $APT_PACKAGES; do
        dpkg-query -W -f='${Status}' "$pkg" 2>/dev/null | grep -q "ok installed" \
            || missing="$missing $pkg"
    done
    if [ -n "$missing" ]; then
        log "Installing missing build dependencies with apt:$missing"
        # shellcheck disable=SC2086
        as_root apt-get update && as_root apt-get install -y $missing
    else
        log "Build dependencies are already installed"
    fi
fi

need_tools() {
    for tool in "$@"; do
        command -v "$tool" >/dev/null 2>&1 || {
            echo "missing tool: $tool (rerun with --apt)" >&2; exit 1; }
    done
}
# --gtk-only asks for its tools only when the GTK has to be built: a host that
# installs from a bundle and has a current private GTK needs no build tools.
[ "$GTK_ONLY" -eq 1 ] || need_tools meson ninja cargo rustc pkg-config

mkdir -p "$BUILD_ROOT"
if [ "$DO_CLEAN" -eq 1 ]; then
    log "Cleaning $BUILD_ROOT"
    rm -rf "$BUILD_ROOT/deps" "$BUILD_ROOT/build"
fi
mkdir -p "$BUILD_ROOT/deps" "$BUILD_ROOT/build"

export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig:$PREFIX/lib/x86_64-linux-gnu/pkgconfig:${PKG_CONFIG_PATH:-}"
export LD_LIBRARY_PATH="$PREFIX/lib:$PREFIX/lib/x86_64-linux-gnu:${LD_LIBRARY_PATH:-}"

# --- TDLib (tdjson == 1.8.71, required by meson.build) -------------------
have_tdjson() {
    pkg-config --exact-version="$TDJSON_VERSION" tdjson 2>/dev/null
}

install_tdjson_source() {
    td_src="$BUILD_ROOT/deps/tdlib"
    if [ ! -d "$td_src/.git" ]; then
        log "Cloning TDLib (build from source; this is slow)"
        git clone https://github.com/tdlib/td.git "$td_src"
    fi
    git -C "$td_src" fetch --depth 1 origin "$TDLIB_COMMIT" || true
    git -C "$td_src" checkout "$TDLIB_COMMIT"
    cmake -S "$td_src" -B "$BUILD_ROOT/deps/tdlib-build" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$PREFIX" \
        -DTD_ENABLE_LTO=OFF
    if [ "$CONFIGURE_ONLY" -eq 1 ]; then
        # Meson needs only the version, which CMake's configure writes to tdjson.pc:
        # skip the build (minutes, gigabytes of memory per job) and the root install.
        export PKG_CONFIG_PATH="$BUILD_ROOT/deps/tdlib-build/pkgconfig:$PKG_CONFIG_PATH"
        return
    fi
    cmake --build "$BUILD_ROOT/deps/tdlib-build" -j "$JOBS"
    log "Installing TDLib into $PREFIX (as root)"
    as_root cmake --install "$BUILD_ROOT/deps/tdlib-build"
    as_root ldconfig
}

if [ "$GTK_ONLY" -eq 1 ]; then
    log "GTK only: skipping TDLib"
elif have_tdjson; then
    log "tdjson $TDJSON_VERSION already available, skipping TDLib step"
else
    install_tdjson_source
fi
[ "$GTK_ONLY" -eq 1 ] || have_tdjson || { echo "tdjson $TDJSON_VERSION still not found via pkg-config" >&2; exit 1; }

# --- GTK reversed-property check (known limitation, see FORK.md) ----------
if grep -rq "reversed" /usr/include/gtk-4.0/gtk/gtklistbase.h 2>/dev/null \
    || strings "$(pkg-config --variable=libdir gtk4)/libgtk-4.so.1" 2>/dev/null \
        | grep -qx "reversed"; then
    log "GTK provides the reversed property"
else
    echo "WARNING: stock GTK lacks the 'reversed' GtkListBase property" >&2
    echo "         (build-aux/gtk-reversed-list-4.22.patch). Build continues;" >&2
    echo "         check chat-history ordering after install. See FORK.md." >&2
fi

# --- Private patched GTK (reversed property; see FORK.md) ------------------
# Stock GTK lacks GtkListBase:reversed and the chat-history template
# panics without it. Build the matching GTK release with the
# ported patch into a private prefix; the system GTK is never touched.
# The second patch backports GTK's fix for a GL context leaked per media file;
# the third (ours, not upstream) closes a crash when a playing media file is closed;
# the fourth backports GTK's fix for menus that stay in memory after they close;
# the fifth (ours, reported upstream) closes a crash on Wayland right after the start.
GTK_VERSION="4.22.4"
GTK_PREFIX="${GTK_PREFIX:-/opt/messenger}"
GTK_PATCHES="gtk-reversed-list-4.22.patch gtk-gstsink-gl-context-leak-4.22.patch gtk-gstmediafile-play-last-ref-4.22.patch gtk-hidden-focus-leak-4.22.patch gtk-wayland-input-stale-context-4.22.patch"

build_patched_gtk() {
    lib="$GTK_PREFIX/lib/x86_64-linux-gnu/libgtk-4.so.1"
    gst_mod="$GTK_PREFIX/lib/x86_64-linux-gnu/gtk-4.0/4.0.0/media/libmedia-gstreamer.so"
    # Version, patch names, patch contents and library hash of the install, written after it.
    # An install without it (made before the list existed), from other patches or with another
    # library (one restored from a backup) is built again.
    stamp="$GTK_PREFIX/share/messenger-gtk-patches"
    want="$GTK_VERSION $GTK_PATCHES sha256:$(for patch in $GTK_PATCHES; do
        cat "$SRC_DIR/build-aux/$patch"; done | sha256sum | cut -d' ' -f1)"
    if [ -f "$lib" ] \
        && strings "$lib" 2>/dev/null | grep -qx "reversed" \
        && { [ -f "$gst_mod" ] || strings "$lib" 2>/dev/null | grep -q "gtk_gst_media_file"; } \
        && [ "$(cat "$stamp" 2>/dev/null)" = "$want lib:$(sha256sum < "$lib" | cut -d' ' -f1)" ]; then
        log "Patched GTK $GTK_VERSION ($GTK_PATCHES) already installed in $GTK_PREFIX"
        return
    fi
    need_tools meson ninja pkg-config patch python3
    # The release tarball pinned by SHA-256 in build-aux/source-inputs.lock.json (the same
    # input the .deb and the published corresponding source use), unpacked fresh with the
    # lockfile's patches applied: a moved git tag or a stale tree cannot reach the build.
    log "Unpacking verified GTK $GTK_VERSION and applying its patches"
    rm -rf "$BUILD_ROOT/deps/gtk-src"
    gtk_src="$(python3 "$SRC_DIR/scripts/source-inputs.py" unpack \
        --cache "${SRC_CACHE:-$BUILD_ROOT/deps/upstream-src}" --name gtk \
        --out "$BUILD_ROOT/deps/gtk-src")"
    # A fresh source tree: configure a fresh build directory too.
    rm -rf "$BUILD_ROOT/deps/gtk-build"
    meson setup "$BUILD_ROOT/deps/gtk-build" "$gtk_src" \
        --prefix="$GTK_PREFIX" --buildtype=release \
        -Dvulkan=disabled -Dintrospection=disabled -Ddocumentation=false \
        -Dscreenshots=false -Dman-pages=false -Dbuild-demos=false \
        -Dbuild-testsuite=false -Dbuild-examples=false -Dbuild-tests=false \
        -Dmedia-gstreamer=enabled -Dprint-cpdb=disabled \
        -Dprint-cups=disabled -Dbroadway-backend=false \
        -Dcloudproviders=disabled -Dtracker=disabled -Dcolord=disabled \
        -Dsysprof=disabled
    ninja -C "$BUILD_ROOT/deps/gtk-build" -j "$JOBS"
    # A prefix the caller can write (a lab or QA prefix) needs no root.
    mkdir -p "$GTK_PREFIX" 2>/dev/null || true
    gtk_root=as_root
    [ ! -w "$GTK_PREFIX" ] || gtk_root="env"
    log "Installing patched GTK into $GTK_PREFIX"
    "$gtk_root" ninja -C "$BUILD_ROOT/deps/gtk-build" install
    printf '%s lib:%s\n' "$want" "$(sha256sum < "$lib" | cut -d' ' -f1)" \
        | "$gtk_root" tee "$stamp" >/dev/null
}

if [ "$GTK_ONLY" -eq 1 ]; then
    build_patched_gtk
    exit 0
fi

# --- Apsis Messenger --------------------------------------------------------
TG_API_ID="${TG_API_ID:-0}"
TG_API_HASH="${TG_API_HASH:-}"

# src/config.rs is generated by Meson into the source tree (gitignored).
log "Configuring Meson build (prefix $PREFIX)"
if [ -f "$BUILD_ROOT/build/build.ninja" ]; then
    meson setup --reconfigure "$BUILD_ROOT/build" "$SRC_DIR" \
        --prefix="$PREFIX" --buildtype=release \
        -Dtg_api_id="$TG_API_ID" -Dtg_api_hash="$TG_API_HASH" \
        -Dprivate_libdir="$GTK_PREFIX/lib/x86_64-linux-gnu"
else
    meson setup "$BUILD_ROOT/build" "$SRC_DIR" \
        --prefix="$PREFIX" --buildtype=release \
        -Dtg_api_id="$TG_API_ID" -Dtg_api_hash="$TG_API_HASH" \
        -Dprivate_libdir="$GTK_PREFIX/lib/x86_64-linux-gnu"
fi

if [ "$CONFIGURE_ONLY" -eq 1 ]; then
    log "Configure-only run complete: $BUILD_ROOT/build"
    exit 0
fi

log "Building (Cargo release; cold builds take tens of minutes)"
ninja -C "$BUILD_ROOT/build" -j "$JOBS"

build_patched_gtk

log "Installing into $PREFIX (as root)"
as_root ninja -C "$BUILD_ROOT/build" install
as_root ldconfig 2>/dev/null || true
log "Installed: $PREFIX/bin/apsis-messenger"
"$PREFIX/bin/apsis-messenger" --version 2>/dev/null || true
