#!/usr/bin/env bash
# Build an Ubuntu 26.04 (resolute) .deb for Apsis Messenger plus upstream-source.tar.gz.
#
# Patched GTK 4.22.4 and TDLib 1.8.71 are built from the SHA-256-pinned tarballs in
# build-aux/source-inputs.lock.json into $WORK_DIR, each with a stamp of its inputs (lockfile
# entry, patch contents, build recipe). A cached build is reused only when its stamp matches,
# so an edited patch or a bumped pin always rebuilds. PRIVATE_GTK_DIR / TDLIB_PREFIX from the
# environment are used only when they carry a matching stamp, or for local test packages with
# APSIS_ALLOW_UNSTAMPED_PREFIX=1 (never for a release).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT_DIR="${1:-$REPO_ROOT/dist}"
WORK_DIR="${WORK_DIR:-$HOME/.cache/apsis-deb-work}"
SRC_CACHE="${SRC_CACHE:-$HOME/.cache/apsis-upstream-src}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"
TDLIB_JOBS="${TDLIB_JOBS:-$JOBS}"

mkdir -p "$OUT_DIR/deb" "$WORK_DIR" "$SRC_CACHE"

# Recipe versions: bump when the configure flags or install steps below change.
TDLIB_RECIPE="tdlib-recipe-1"
GTK_RECIPE="gtk-recipe-1"
STAMP_NAME=".apsis-build-inputs"

# The inputs of one upstream build: its lockfile entry, its patches and the recipe version.
inputs_stamp() {
    python3 - "$REPO_ROOT" "$1" "$2" <<'PY'
import hashlib, json, pathlib, sys
root, name, recipe = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3]
lock = json.loads((root / "build-aux" / "source-inputs.lock.json").read_text(encoding="utf-8"))
item = next(i for i in lock["inputs"] if i["name"] == name)
h = hashlib.sha256()
h.update(recipe.encode())
h.update(json.dumps(item, sort_keys=True).encode())
for patch in item.get("patches", []):
    h.update((root / patch).read_bytes())
print(f"{name} {recipe} sha256:{h.hexdigest()}")
PY
}

# Whether the prefix holds a build of exactly these inputs.
stamp_matches() {
    [ -f "$1/$STAMP_NAME" ] && [ "$(cat "$1/$STAMP_NAME")" = "$2" ]
}

# Whether an externally supplied prefix may be used.
prefix_usable() {
    if stamp_matches "$1" "$2"; then
        return 0
    fi
    if [ "${APSIS_ALLOW_UNSTAMPED_PREFIX:-0}" = "1" ]; then
        echo "WARNING: using unstamped prefix $1 (APSIS_ALLOW_UNSTAMPED_PREFIX=1); not for releases" >&2
        return 0
    fi
    echo "==> Ignoring $1: no build stamp for the current inputs" >&2
    return 1
}

TDLIB_STAMP="$(inputs_stamp tdlib "$TDLIB_RECIPE")"
GTK_STAMP="$(inputs_stamp gtk "$GTK_RECIPE")"

# 1. Verify upstream tarballs and emit LGPL/GPL Corresponding Source bundle.
python3 "$REPO_ROOT/scripts/source-inputs.py" bundle \
    --cache "$SRC_CACHE" \
    --out "$OUT_DIR/upstream-source.tar.gz"

# 2. Ensure TDLib 1.8.71 is available (build from verified tarball if needed).
TDLIB_PREFIX="${TDLIB_PREFIX:-}"
if [ -z "$TDLIB_PREFIX" ] || [ ! -f "$TDLIB_PREFIX/lib/libtdjson.so.1.8.71" ] || [ ! -f "$TDLIB_PREFIX/lib/pkgconfig/tdjson.pc" ] \
    || ! prefix_usable "$TDLIB_PREFIX" "$TDLIB_STAMP"; then
    TDLIB_PREFIX="$WORK_DIR/tdlib-prefix"
    if [ ! -f "$TDLIB_PREFIX/lib/libtdjson.so.1.8.71" ] || [ ! -f "$TDLIB_PREFIX/lib/pkgconfig/tdjson.pc" ] \
        || ! stamp_matches "$TDLIB_PREFIX" "$TDLIB_STAMP"; then
        echo "==> Building TDLib 1.8.71 from verified tarball (jobs=$TDLIB_JOBS)"
        rm -rf "$TDLIB_PREFIX" "$WORK_DIR/tdlib-src" "$WORK_DIR/tdlib-build"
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
        printf '%s\n' "$TDLIB_STAMP" > "$TDLIB_PREFIX/$STAMP_NAME"
    fi
fi

# 3. Ensure patched GTK 4.22.4 is available (build from verified tarball + patches if needed).
PRIVATE_GTK_DIR="${PRIVATE_GTK_DIR:-}"
if [ -z "$PRIVATE_GTK_DIR" ] || [ ! -f "$PRIVATE_GTK_DIR/libgtk-4.so.1.2200.4" ] \
    || ! prefix_usable "$PRIVATE_GTK_DIR" "$GTK_STAMP"; then
    GTK_PREFIX="$WORK_DIR/gtk-prefix"
    PRIVATE_GTK_DIR="$GTK_PREFIX/lib/x86_64-linux-gnu"
    if [ ! -f "$PRIVATE_GTK_DIR/libgtk-4.so.1.2200.4" ] || ! stamp_matches "$PRIVATE_GTK_DIR" "$GTK_STAMP"; then
        echo "==> Building patched GTK 4.22.4 from verified tarball (jobs=$JOBS)"
        rm -rf "$GTK_PREFIX" "$WORK_DIR/gtk-src" "$WORK_DIR/gtk-build"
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
        printf '%s\n' "$GTK_STAMP" > "$PRIVATE_GTK_DIR/$STAMP_NAME"
    fi
fi

# 4. Build the Debian binary package cleanly.
echo "==> Building apsis-messenger .deb"
export PRIVATE_GTK_DIR
export TDLIB_PREFIX
DEB_VERSION="$(dpkg-parsechangelog -l "$REPO_ROOT/debian/changelog" -S Version)"
DEB_ARCH="$(dpkg-architecture -qDEB_HOST_ARCH)"
DEB_NAME="apsis-messenger_${DEB_VERSION}_${DEB_ARCH}.deb"
# Exactly one candidate .deb: clear what earlier builds left next to the tree and in the output.
rm -f "$REPO_ROOT"/../apsis-messenger_*.deb "$REPO_ROOT"/../apsis-messenger-dbgsym_*.ddeb \
    "$REPO_ROOT"/../apsis-messenger_*.buildinfo "$REPO_ROOT"/../apsis-messenger_*.changes \
    "$OUT_DIR"/deb/*.deb "$OUT_DIR/deb/SHA256SUMS.txt"
(
    cd "$REPO_ROOT"
    dpkg-buildpackage -b -uc -us --no-check-builddeps
)
mv "$REPO_ROOT/../$DEB_NAME" "$OUT_DIR/deb/"
rm -f "$REPO_ROOT"/../apsis-messenger_*.buildinfo "$REPO_ROOT"/../apsis-messenger_*.changes "$REPO_ROOT"/../apsis-messenger-dbgsym_*.ddeb

(
    cd "$OUT_DIR/deb"
    sha256sum -- *.deb > SHA256SUMS.txt
)
echo "==> Built:"
ls -lh "$OUT_DIR/deb/" "$OUT_DIR/upstream-source.tar.gz"
