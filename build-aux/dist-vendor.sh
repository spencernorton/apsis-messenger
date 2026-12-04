#!/bin/bash
# meson dist script: vendor the crates.io/git dependencies into the dist tree so the
# tarball builds offline. vendor/ in the source tree holds the tracked tdlib-rs crates and
# must not be touched, so the vendored registry goes to cargo-vendor/ in the dist tree.
set -euo pipefail
DIST="$1"
SOURCE_ROOT="$2"

mkdir -p "$DIST/.cargo"
cargo vendor --locked --manifest-path "$SOURCE_ROOT/Cargo.toml" "$DIST/cargo-vendor" \
    | sed 's|^directory = ".*"|directory = "cargo-vendor"|' > "$DIST/.cargo/config.toml"
