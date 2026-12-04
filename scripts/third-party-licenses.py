#!/usr/bin/env python3
"""Write the licence notices of every Rust crate linked into apsis-messenger.

The binary statically links its crates, so a binary distribution carries their copyright
and licence notices. This reads `cargo metadata` (the crates resolved for the build, with
dev-only dependencies left out), collects each crate's licence and notice files, and writes
one text file with the notices; identical licence texts are printed once.

Usage: scripts/third-party-licenses.py --out FILE [--manifest-path Cargo.toml] [--offline]
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENCE_FILE = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense)([-._].*)?$", re.I)
TARGET = "x86_64-unknown-linux-gnu"

# For crates that ship no licence file: the standard text of the licences they declare.
MIT_TEXT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this
software and associated documentation files (the "Software"), to deal in the Software
without restriction, including without limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons
to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR
PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE
FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE."""
COMMON_LICENCES = Path("/usr/share/common-licenses")


def metadata(manifest: Path, offline: bool) -> dict:
    cmd = [
        "cargo", "metadata", "--format-version", "1", "--locked",
        "--manifest-path", str(manifest), "--filter-platform", TARGET,
    ]
    if offline:
        cmd.append("--offline")
    return json.loads(subprocess.run(cmd, check=True, capture_output=True, text=True).stdout)


def linked_packages(meta: dict) -> list[dict]:
    """The root's normal and build dependencies, transitively (never dev-only ones)."""
    nodes = {node["id"]: node for node in meta["resolve"]["nodes"]}
    packages = {pkg["id"]: pkg for pkg in meta["packages"]}
    root = meta["resolve"]["root"]
    seen: set[str] = set()
    stack = [root]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            kinds = {kind.get("kind") for kind in dep["dep_kinds"]}
            if kinds - {"dev"}:
                stack.append(dep["pkg"])
    seen.discard(root)
    return sorted((packages[pid] for pid in seen), key=lambda p: (p["name"], p["version"]))


def licence_texts(pkg: dict) -> list[tuple[str, str]]:
    crate_dir = Path(pkg["manifest_path"]).parent
    files = []
    if pkg.get("license_file"):
        files.append(crate_dir / pkg["license_file"])
    files += sorted(p for p in crate_dir.iterdir() if p.is_file() and LICENCE_FILE.match(p.name))
    texts = []
    seen: set[Path] = set()
    for path in files:
        path = path.resolve()
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        texts.append((path.name, path.read_text(encoding="utf-8", errors="replace").strip()))
    return texts


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--manifest-path", type=Path, default=ROOT / "Cargo.toml")
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args()

    pkgs = linked_packages(metadata(args.manifest_path, args.offline))
    by_text: dict[str, tuple[str, list[str]]] = {}
    lines = [
        "Apsis Messenger — third-party Rust crates",
        "",
        "The apsis-messenger binary statically links the crates below. Each is listed with its",
        "declared licence; their licence and notice texts follow, each identical text once.",
        "",
    ]
    missing = []
    for pkg in pkgs:
        label = f"{pkg['name']} {pkg['version']}"
        authors = ", ".join(a.split(" <")[0] for a in pkg.get("authors") or [])
        lines.append(f"- {label}: {pkg.get('license') or 'see licence file'}"
                     + (f", by {authors}" if authors else "")
                     + (f" ({pkg['repository']})" if pkg.get("repository") else ""))
        texts = licence_texts(pkg)
        if not texts:
            missing.append(label)
        for name, text in texts:
            digest = hashlib.sha256(text.encode()).hexdigest()
            entry = by_text.setdefault(digest, (text, []))
            entry[1].append(f"{label} ({name})")
    if missing:
        lines += ["", "Crates that ship no licence file (copyright: their authors above; licence:",
                  "their SPDX expression, whose standard texts follow):"]
        lines += [f"- {label}" for label in missing]
        lines += ["", "=" * 78, "Standard text: MIT", "=" * 78, "", MIT_TEXT]
        for spdx in ("Apache-2.0", "LGPL-2.1", "GPL-3"):
            if (COMMON_LICENCES / spdx).is_file():
                lines += ["", "=" * 78, f"Standard text: {spdx}: see {COMMON_LICENCES / spdx}", "=" * 78]
    for text, users in by_text.values():
        lines += ["", "=" * 78, "Used by: " + ", ".join(users), "=" * 78, "", text]
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text("\n".join(lines) + "\n", encoding="utf-8")
    print(f"third-party-licenses: {len(pkgs)} crates, {len(by_text)} distinct texts -> {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
