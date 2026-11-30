#!/usr/bin/env bash
# Generate packaging/flatpak/cargo-sources.json from Cargo.lock so Flathub and
# local Flatpak builds run completely offline without network access.
#
# Usage:
#   scripts/flatpak-sources.sh            # update packaging/flatpak/cargo-sources.json
#   scripts/flatpak-sources.sh --check    # exit 1 if cargo-sources.json is stale
set -euo pipefail

cd "$(dirname "$0")/.."
flatpak_dir="packaging/flatpak"
tools_commit="41c20aa10819cdb2a4f3ca171758a96d1955c018"
mode="${1:-}"

cache="${XDG_CACHE_HOME:-$HOME/.cache}/apsis-messenger/flatpak-cargo-generator"
generator="$cache/flatpak-cargo-generator-$tools_commit.py"
if [ ! -e "$generator" ]; then
    mkdir -p "$cache"
    python3 -m venv "$cache/venv"
    "$cache/venv/bin/pip" install --quiet 'aiohttp>=3.9.5,<4' 'tomlkit>=0.13.3,<1'
    curl -fsSL -o "$generator.part" \
        "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$tools_commit/cargo/flatpak-cargo-generator.py"
    mv "$generator.part" "$generator"
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
"$cache/venv/bin/python" "$generator" Cargo.lock -o "$work/cargo-sources.json"

case "$mode" in
    --check)
        if diff -q "$flatpak_dir/cargo-sources.json" "$work/cargo-sources.json" >/dev/null; then
            echo "$flatpak_dir/cargo-sources.json matches Cargo.lock."
            exit 0
        fi
        echo "$flatpak_dir/cargo-sources.json is stale; run scripts/flatpak-sources.sh" >&2
        exit 1
        ;;
    "")
        mkdir -p "$flatpak_dir"
        mv "$work/cargo-sources.json" "$flatpak_dir/cargo-sources.json"
        echo "Wrote $flatpak_dir/cargo-sources.json."
        ;;
    *)
        echo "usage: scripts/flatpak-sources.sh [--check]" >&2
        exit 2
        ;;
esac
