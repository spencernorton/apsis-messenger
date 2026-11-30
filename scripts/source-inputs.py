#!/usr/bin/env python3
"""Fetch, verify, and bundle pinned upstream source inputs (GTK 4.22.4 + TDLib 1.8.71).

Ensures reproducible native builds and LGPL-2.1+ / GPL-3.0+ Corresponding Source
bundles (`upstream-source.tar.gz`) for binary Debian releases.
"""
from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import lzma
import os
import shutil
import subprocess
import sys
import tarfile
from pathlib import Path
from urllib.request import urlopen

REPO_ROOT = Path(__file__).resolve().parent.parent
LOCK_PATH = REPO_ROOT / "build-aux" / "source-inputs.lock.json"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def load_lock() -> dict:
    return json.loads(LOCK_PATH.read_text(encoding="utf-8"))


def fetch_inputs(dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    lock = load_lock()
    for item in lock["inputs"]:
        out = dest / item["filename"]
        expected = item["sha256"]
        if out.is_file() and sha256_file(out) == expected:
            print(f"[ok] {item['filename']} already verified ({expected[:12]})", file=sys.stderr)
            continue
        tmp = dest / f".{item['filename']}.part"
        print(f"[fetch] {item['url']} -> {out}", file=sys.stderr)
        with urlopen(item["url"], timeout=120) as resp, tmp.open("wb") as fh:
            shutil.copyfileobj(resp, fh, length=1 << 20)
        got = sha256_file(tmp)
        if got != expected:
            tmp.unlink(missing_ok=True)
            raise SystemExit(
                f"SHA-256 mismatch for {item['filename']}: expected {expected}, got {got}"
            )
        tmp.replace(out)
        print(f"[ok] verified {item['filename']} ({got[:12]})", file=sys.stderr)


def bundle_upstream_source(cache: Path, out_path: Path) -> None:
    fetch_inputs(cache)
    lock = load_lock()
    out_path.parent.mkdir(parents=True, exist_ok=True)
    mtime = int(os.environ.get("SOURCE_DATE_EPOCH", "1795900800"))

    members: list[tuple[Path, str]] = [
        (LOCK_PATH, "upstream-source/source-inputs.lock.json"),
        (REPO_ROOT / "NOTICE", "upstream-source/NOTICE"),
        (REPO_ROOT / "COPYING", "upstream-source/COPYING"),
    ]
    for item in lock["inputs"]:
        if not item.get("bundle_corresponding_source", True):
            continue
        src_archive = cache / item["filename"]
        bundle_name = item.get("bundle_filename", item["filename"])
        if bundle_name.endswith(".tar.xz") and item["filename"].endswith(".tar.gz"):
            # Deterministically re-compress the SHA-256-verified upstream .tar.gz into
            # .tar.xz (preserving every byte of the inner tar archive verbatim).
            repacked = cache / bundle_name
            if not repacked.is_file():
                tmp_xz = cache / f".{bundle_name}.part"
                print(f"[repack] {item['filename']} -> {bundle_name}", file=sys.stderr)
                with gzip.open(src_archive, "rb") as gz_in, lzma.open(
                    tmp_xz, "wb", format=lzma.FORMAT_XZ, check=lzma.CHECK_CRC64, preset=6
                ) as xz_out:
                    shutil.copyfileobj(gz_in, xz_out, length=1 << 20)
                tmp_xz.replace(repacked)
            src_archive = repacked
        members.append((src_archive, f"upstream-source/{bundle_name}"))
        for patch in item.get("patches", []):
            p = REPO_ROOT / patch
            if not p.is_file():
                raise SystemExit(f"Missing patch declared in lockfile: {patch}")
            members.append((p, f"upstream-source/patches/{p.name}"))

    members.sort(key=lambda pair: pair[1])
    with out_path.open("wb") as raw_fh:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw_fh, mtime=mtime) as gz_fh:
            with tarfile.open(fileobj=gz_fh, mode="w", format=tarfile.GNU_FORMAT) as tf:
                for src, arcname in members:
                    info = tf.gettarinfo(str(src), arcname=arcname)
                    info.uid = 0
                    info.gid = 0
                    info.uname = "root"
                    info.gname = "root"
                    info.mtime = mtime
                    info.mode = 0o644
                    with src.open("rb") as f:
                        tf.addfile(info, f)
    print(f"[ok] wrote {out_path} ({sha256_file(out_path)[:12]})", file=sys.stderr)


def unpack_and_patch(cache: Path, name: str, out_dir: Path) -> None:
    fetch_inputs(cache)
    lock = load_lock()
    item = next((i for i in lock["inputs"] if i["name"] == name), None)
    if item is None:
        raise SystemExit(f"Unknown input name: {name}")
    archive = cache / item["filename"]
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    with tarfile.open(archive, mode="r:*") as tf:
        tf.extractall(out_dir, filter="tar")
    children = [p for p in out_dir.iterdir() if p.is_dir()]
    if len(children) != 1:
        raise SystemExit(f"Expected single root dir in {archive}, got {children}")
    src_dir = children[0]
    for patch in item.get("patches", []):
        patch_path = REPO_ROOT / patch
        subprocess.run(
            ["patch", "-p1", "--batch", "--forward", "-i", str(patch_path)],
            cwd=src_dir,
            stdout=sys.stderr,
            check=True,
        )
    print(src_dir)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_fetch = sub.add_parser("fetch", help="Download and verify pinned upstream tarballs")
    p_fetch.add_argument("--dest", type=Path, required=True)

    p_bundle = sub.add_parser("bundle", help="Build deterministic upstream-source.tar.gz")
    p_bundle.add_argument("--cache", type=Path, required=True)
    p_bundle.add_argument("--out", type=Path, required=True)

    p_unpack = sub.add_parser("unpack", help="Extract and apply patches for one input")
    p_unpack.add_argument("--cache", type=Path, required=True)
    p_unpack.add_argument("--name", required=True, choices=["gtk", "tdlib"])
    p_unpack.add_argument("--out", type=Path, required=True)

    args = parser.parse_args()
    if args.cmd == "fetch":
        fetch_inputs(args.dest)
    elif args.cmd == "bundle":
        bundle_upstream_source(args.cache, args.out)
    elif args.cmd == "unpack":
        unpack_and_patch(args.cache, args.name, args.out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
