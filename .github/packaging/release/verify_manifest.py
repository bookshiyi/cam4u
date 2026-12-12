#!/usr/bin/env python3
"""Verify the published update manifest and every asset URL it points at."""

from __future__ import annotations

import json
import sys
import urllib.request


def head_ok(url: str) -> bool:
    request = urllib.request.Request(url, method="HEAD")
    with urllib.request.urlopen(request, timeout=30) as response:
        return response.status == 200


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit("usage: verify_manifest.py <manifest-url> <expected-version>")

    manifest_url, expected_version = sys.argv[1], sys.argv[2]
    with urllib.request.urlopen(manifest_url, timeout=30) as response:
        manifest = json.load(response)

    release = manifest["releases"][0]
    if release["version"] != expected_version:
        sys.exit(
            f"manifest version {release['version']} != expected {expected_version}"
        )

    notes_url = release.get("notes_url", "")
    if "/releases/tag/" not in notes_url:
        sys.exit(f"notes_url must point at a version page, got: {notes_url!r}")

    for asset in release["assets"]:
        if not head_ok(asset["url"]):
            sys.exit(f"asset is not reachable: {asset['url']}")

    print(f"manifest ok: {release['version']} ({len(release['assets'])} assets)")


if __name__ == "__main__":
    main()
