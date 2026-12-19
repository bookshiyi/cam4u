#!/usr/bin/env python3
"""Verify the published update manifest and the bytes of every asset it points at.

Only checking reachability is not enough: a truncated or half-uploaded archive
still answers 200. So each asset is downloaded once and hashed, and the digest
is compared with the one recorded in the manifest.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import re
import sys
import urllib.request
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent


def expected_archives(version: str) -> set[str]:
    """用 targets.json 的单一真源推导本次发布应包含的全部归档。"""
    spec = importlib.util.spec_from_file_location(
        "expected_assets", HERE / "expected-assets.py"
    )
    if spec is None or spec.loader is None:
        sys.exit("cannot load expected-assets.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return set(module.expected(version, archives_only=True))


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

    def take_option(flag: str) -> str | None:
        if flag not in args:
            return None
        index = args.index(flag)
        if index + 1 >= len(args):
            sys.exit(f"{flag} requires a value")
        value = args[index + 1]
        del args[index : index + 2]
        return value

    tag = take_option("--tag")
    repo = take_option("--repo")
    if len(args) != 2 or repo is None:
        sys.exit(
            "usage: verify-manifest.py [--manifest-only] [--tag TAG] "
            "--repo OWNER/REPO <manifest-url> <expected-version>"
        )
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repo):
        sys.exit(f"invalid --repo value: {repo!r}")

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

    notes_url = release.get("notes_url")
    expected_tag = tag if tag is not None else f"v{expected_version}"
    expected_notes = f"https://github.com/{repo}/releases/tag/{expected_tag}"
    if not isinstance(notes_url, str) or notes_url != expected_notes:
        sys.exit(f"notes_url must equal {expected_notes}, got: {notes_url!r}")

    assets = release.get("assets")
    if not isinstance(assets, list) or not assets:
        sys.exit("manifest has no assets")

    names: set[str] = set()
    for asset in assets:
        if not isinstance(asset, dict):
            sys.exit(f"invalid asset entry in manifest: {asset!r}")
        name = asset.get("name")
        digest = asset.get("digest")
        url = asset.get("url")
        if not isinstance(name, str) or not name or name in names:
            sys.exit(f"invalid or duplicate asset name in manifest: {name!r}")
        if "/" in name or "\\" in name:
            sys.exit(f"asset name must be a file name, got {name!r}")
        names.add(name)
        if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
            sys.exit(f"asset {name} must carry a sha256 hex digest, got {digest!r}")
        expected_url = f"https://github.com/{repo}/releases/download/{expected_tag}/{name}"
        if url != expected_url:
            sys.exit(
                f"asset {name} URL must equal {expected_url}, got: {url!r}"
            )

    expected_names = expected_archives(expected_version)
    missing = sorted(expected_names - names)
    extra = sorted(names - expected_names)
    if missing or extra:
        sys.exit(
            f"manifest asset set drifted from targets.json: "
            f"missing={missing} extra={extra}"
        )

    if manifest_only:
        print(f"manifest ok (not hashing assets): {release['version']}")
        return

    for asset in assets:
        expected = asset["digest"].split(":", 1)[1]
        actual = sha256_of(asset["url"])
        if actual != expected:
            sys.exit(f"digest mismatch for {asset['url']}: {actual} != {expected}")

    print(f"manifest ok: {release['version']} ({len(assets)} assets)")


if __name__ == "__main__":
    main()
