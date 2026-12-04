#!/usr/bin/env python3
"""Check that every file carrying the release version agrees.

Cargo.toml is the reference. Also checked: Cargo.lock, meson.build, the newest
debian/changelog entry, the newest <release> in the metainfo, the man page header and a
"## X.Y.Z — YYYY-MM-DD" heading in CHANGELOG.md. With --tag vX.Y.Z the tag must match too.

Usage: scripts/check-version.py [--tag vX.Y.Z]
"""
from __future__ import annotations

import argparse
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = "apsis-messenger"


def read(rel: str) -> str:
    return (ROOT / rel).read_text(encoding="utf-8")


def found(pattern: str, text: str, what: str, flags: int = 0) -> str:
    match = re.search(pattern, text, flags)
    if not match:
        raise SystemExit(f"check-version: no version found in {what}")
    return match.group(1)


def versions() -> dict[str, str]:
    cargo = tomllib.loads(read("Cargo.toml"))["package"]["version"]
    lock = tomllib.loads(read("Cargo.lock"))
    lock_versions = [p["version"] for p in lock.get("package", []) if p.get("name") == PACKAGE]
    if len(lock_versions) != 1:
        raise SystemExit(f"check-version: Cargo.lock lists {PACKAGE} {len(lock_versions)} times")
    metainfo = next((ROOT / "data").glob("*.metainfo.xml.in.in"))
    return {
        "Cargo.toml": cargo,
        "Cargo.lock": lock_versions[0],
        "meson.build": found(r"version:\s*'([^']+)'", read("meson.build"), "meson.build"),
        "debian/changelog": found(
            rf"\A{re.escape(PACKAGE)} \(([^)]+)\)", read("debian/changelog"), "debian/changelog"
        ),
        metainfo.name: found(
            r'<release\s+version="([^"]+)"', metainfo.read_text(encoding="utf-8"), metainfo.name
        ),
        "debian/apsis-messenger.1": found(
            rf'^\.TH .*"{re.escape(PACKAGE)} ([^"]+)"',
            read("debian/apsis-messenger.1"),
            "the man page .TH line",
            re.M,
        ),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--tag", help="release tag that must equal v<version>")
    args = parser.parse_args()

    found_versions = versions()
    reference = found_versions["Cargo.toml"]
    errors = [
        f"{where} has {value}, Cargo.toml has {reference}"
        for where, value in found_versions.items()
        if value != reference
    ]
    if not re.search(rf"^## {re.escape(reference)} — \d{{4}}-\d{{2}}-\d{{2}}$", read("CHANGELOG.md"), re.M):
        errors.append(f"CHANGELOG.md has no '## {reference} — YYYY-MM-DD' heading")
    if args.tag is not None and args.tag != f"v{reference}":
        errors.append(f"tag {args.tag} is not v{reference}")
    for error in errors:
        print(f"check-version: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"check-version: {reference} everywhere")
    return 0


if __name__ == "__main__":
    sys.exit(main())
