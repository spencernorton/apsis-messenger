#!/usr/bin/env bash
# Build an Ubuntu 26.04 (resolute) .deb for Apsis Messenger plus upstream-source.tar.gz.
#
# When PRIVATE_GTK_DIR and TDLIB_PREFIX already contain verified patched GTK 4.22.4
# and TDLib 1.8.71, they are reused directly; otherwise both are built from the
# SHA-256-pinned tarballs in build-aux/source-inputs.lock.json.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="${1:-$REPO_ROOT/dist}"
WORK_DIR="${WORK_DIR:-$HOME/.cache/apsis-deb-work}"
SRC_CACHE="${SRC_CACHE:-$HOME/.cache/apsis-upstream-src}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"
TDLIB_JOBS="${TDLIB_JOBS:-$JOBS}"

mkdir -p "$OUT_DIR/deb" "$WORK_DIR" "$SRC_CACHE"

# 1. Verify upstream tarballs and emit LGPL/GPL Corresponding Source bundle.
python3 "$REPO_ROOT/scripts/source-inputs.py" bundle \
    --cache "$SRC_CACHE" \
    --out "$OUT_DIR/upstream-source.tar.gz"

# 2. Ensure TDLib 1.8.71 is available (build from verified tarball if needed).
TDLIB_PREFIX="${TDLIB_PREFIX:-}"
if [ -z "$TDLIB_PREFIX" ] || [ ! -f "$TDLIB_PREFIX/lib/libtdjson.so.1.8.71" ] || [ ! -f "$TDLIB_PREFIX/lib/pkgconfig/tdjson.pc" ]; then
    TDLIB_PREFIX="$WORK_DIR/tdlib-prefix"
    if [ ! -f "$TDLIB_PREFIX/lib/libtdjson.so.1.8.71" ] || [ ! -f "$TDLIB_PREFIX/lib/pkgconfig/tdjson.pc" ]; then
        echo "==> Building TDLib 1.8.71 from verified tarball (jobs=$TDLIB_JOBS)"
        td_src="$(python3 "$REPO_ROOT/scripts/source-inputs.py" unpack --cache "$SRC_CACHE" --name tdlib --out "$WORK_DIR/tdlib-src")"
        cmake -S "$td_src" -B "$WORK_DIR/tdlib-build" \
            -DCMAKE_BUILD_TYPE=Release \
            -DCMAKE_INSTALL_PREFIX="$TDLIB_PREFIX" \
            -DCMAKE_C_FLAGS="-ffile-prefix-map=$WORK_DIR=/build/apsis-upstream -ffile-prefix-map=$HOME=/build/home" \
            -DCMAKE_CXX_FLAGS="-ffile-prefix-map=$WORK_DIR=/build/apsis-upstream -ffile-prefix-map=$HOME=/build/home" \
            -DTD_ENABLE_LTO=OFF
        cmake --build "$WORK_DIR/tdlib-build" --target tdjson -j "$TDLIB_JOBS"
        install -d "$TDLIB_PREFIX/lib/pkgconfig" "$TDLIB_PREFIX/include/td/telegram"
        install -m 0644 "$WORK_DIR/tdlib-build/libtdjson.so.1.8.71" "$TDLIB_PREFIX/lib/libtdjson.so.1.8.71"
        ln -sf libtdjson.so.1.8.71 "$TDLIB_PREFIX/lib/libtdjson.so"
        install -m 0644 "$WORK_DIR/tdlib-build/pkgconfig/tdjson.pc" "$TDLIB_PREFIX/lib/pkgconfig/tdjson.pc"
        for hdr in "$td_src/td/telegram/td_json_client.h" "$td_src/td/telegram/td_log.h" "$WORK_DIR/tdlib-build/td/telegram/tdjson_export.h"; do
            [ -f "$hdr" ] && install -m 0644 "$hdr" "$TDLIB_PREFIX/include/td/telegram/"
        done
        rm -rf "$WORK_DIR/tdlib-src" "$WORK_DIR/tdlib-build"
    fi
fi

# 3. Ensure patched GTK 4.22.4 is available (build from verified tarball + patches if needed).
PRIVATE_GTK_DIR="${PRIVATE_GTK_DIR:-}"
if [ -z "$PRIVATE_GTK_DIR" ] || [ ! -f "$PRIVATE_GTK_DIR/libgtk-4.so.1.2200.4" ]; then
    GTK_PREFIX="$WORK_DIR/gtk-prefix"
    PRIVATE_GTK_DIR="$GTK_PREFIX/lib/x86_64-linux-gnu"
    if [ ! -f "$PRIVATE_GTK_DIR/libgtk-4.so.1.2200.4" ]; then
        echo "==> Building patched GTK 4.22.4 from verified tarball (jobs=$JOBS)"
        gtk_src="$(python3 "$REPO_ROOT/scripts/source-inputs.py" unpack --cache "$SRC_CACHE" --name gtk --out "$WORK_DIR/gtk-src")"
        meson setup "$WORK_DIR/gtk-build" "$gtk_src" \
            --prefix="$GTK_PREFIX" --buildtype=release \
            "-Dc_args=-ffile-prefix-map=$WORK_DIR=/build/apsis-upstream,-ffile-prefix-map=$HOME=/build/home" \
            -Dvulkan=disabled -Dintrospection=disabled -Ddocumentation=false \
            -Dscreenshots=false -Dman-pages=false -Dbuild-demos=false \
            -Dbuild-testsuite=false -Dbuild-examples=false -Dbuild-tests=false \
            -Dmedia-gstreamer=enabled -Dprint-cpdb=disabled \
            -Dprint-cups=disabled -Dbroadway-backend=false \
            -Dcloudproviders=disabled -Dtracker=disabled -Dcolord=disabled \
            -Dsysprof=disabled
        ninja -C "$WORK_DIR/gtk-build" -j "$JOBS"
        ninja -C "$WORK_DIR/gtk-build" install
        rm -rf "$WORK_DIR/gtk-src" "$WORK_DIR/gtk-build"
    fi
fi

# 4. Build the Debian binary package cleanly.
echo "==> Building apsis-messenger .deb"
export PRIVATE_GTK_DIR
export TDLIB_PREFIX
(
    cd "$REPO_ROOT"
    dpkg-buildpackage -b -uc -us --no-check-builddeps
)
mv "$REPO_ROOT"/../apsis-messenger_*.deb "$OUT_DIR/deb/"
rm -f "$REPO_ROOT"/../apsis-messenger_*.buildinfo "$REPO_ROOT"/../apsis-messenger_*.changes "$REPO_ROOT"/../apsis-messenger-dbgsym_*.ddeb

(
    cd "$OUT_DIR/deb"
    sha256sum -- *.deb > SHA256SUMS.txt
)
echo "==> Built:"
ls -lh "$OUT_DIR/deb/" "$OUT_DIR/upstream-source.tar.gz"
