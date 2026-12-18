#!/usr/bin/env python3
"""Verify the published update manifest and the bytes of every asset it points at.

Only checking reachability is not enough: a truncated or half-uploaded archive
still answers 200. So each asset is downloaded once and hashed, and the digest
is compared with the one recorded in the manifest.
"""

from __future__ import annotations

import hashlib
import json
import sys
import urllib.request


def sha256_of(url: str) -> str:
    digest = hashlib.sha256()
    request = urllib.request.Request(url, method="GET")
    with urllib.request.urlopen(request, timeout=120) as response:
        for chunk in iter(lambda: response.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    # --manifest-only 只校验清单本身（版本、notes_url），不下载资产。
    # 等待 CDN 传播时反复调用它很便宜；资产哈希只做一次。
    # --tag 覆盖 notes_url 的期望片段：Nightly 的清单指向固定的 `nightly`
    # 预发布页，而不是 `/releases/tag/v<version>`。
    args = sys.argv[1:]
    manifest_only = "--manifest-only" in args
    args = [arg for arg in args if arg != "--manifest-only"]
    tag = None
    if "--tag" in args:
        index = args.index("--tag")
        if index + 1 >= len(args):
            sys.exit("--tag requires a value")
        tag = args[index + 1]
        del args[index : index + 2]
    if len(args) != 2:
        sys.exit(
            "usage: verify-manifest.py [--manifest-only] [--tag TAG] "
            "<manifest-url> <expected-version>"
        )

    manifest_url, expected_version = args[0], args[1]
    try:
        with urllib.request.urlopen(manifest_url, timeout=30) as response:
            manifest = json.load(response)
    except Exception as exc:  # 404/超时/坏 JSON 都走这里，避免重试日志里刷 traceback
        sys.exit(f"cannot read manifest {manifest_url}: {exc}")

    release = manifest["releases"][0]
    if release["version"] != expected_version:
        sys.exit(
            f"manifest version {release['version']} != expected {expected_version}"
        )

    notes_url = release.get("notes_url", "")
    expected_tag = tag if tag is not None else f"v{expected_version}"
    expected_notes = f"/releases/tag/{expected_tag}"
    if expected_notes not in notes_url:
        sys.exit(f"notes_url must contain {expected_notes}, got: {notes_url!r}")

    if manifest_only:
        print(f"manifest ok (not hashing assets): {release['version']}")
        return

    for asset in release["assets"]:
        expected = asset["digest"].split(":", 1)[-1]
        actual = sha256_of(asset["url"])
        if actual != expected:
            sys.exit(f"digest mismatch for {asset['url']}: {actual} != {expected}")

    print(f"manifest ok: {release['version']} ({len(release['assets'])} assets)")


if __name__ == "__main__":
    main()
