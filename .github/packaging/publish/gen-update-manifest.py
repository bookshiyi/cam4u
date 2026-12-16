#!/usr/bin/env python3
"""Generate the update manifest from the packaged assets.

Build artifacts already use target-triple names, e.g.
`cam4u-x86_64-unknown-linux-gnu`. This script hashes the archives and sorts
them for the manifest; it never renames the assets.
"""

from __future__ import annotations

import hashlib
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TARGETS = ROOT / ".github" / "packaging" / "targets.json"


def expected_targets() -> set[str]:
    """归档必须覆盖 targets.json 里的每一个目标，数量不再手写。"""
    targets = json.loads(TARGETS.read_text(encoding="utf-8"))
    if not isinstance(targets, list) or not targets:
        sys.exit(f"{TARGETS}: expected a non-empty array")
    return {entry["target"] for entry in targets}


def split_archive(name: str) -> str | None:
    if not name.startswith("cam4u-"):
        return None
    if name.endswith(".tar.gz"):
        return name[len("cam4u-") : -len(".tar.gz")]
    if name.endswith(".zip"):
        return name[len("cam4u-") : -len(".zip")]
    return None


def os_kind(target: str) -> str:
    if target.endswith("-unknown-linux-gnu"):
        return "linux"
    if target.endswith("-apple-darwin"):
        return "apple"
    if target.endswith("-pc-windows-msvc"):
        return "windows"
    return "unknown"


def sort_key(target: str) -> tuple[int, int]:
    order = {"linux": 0, "apple": 1, "windows": 2}
    return (order.get(os_kind(target), 9), 0 if target.startswith("x86_64") else 1)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    if len(sys.argv) != 5:
        sys.exit(
            "usage: gen-update-manifest.py <dist-dir> <version> <tag> <owner/repo>"
        )

    dist = Path(sys.argv[1])
    version = sys.argv[2]
    tag = sys.argv[3]
    repo = sys.argv[4]

    archives: list[tuple[str, Path]] = []
    for path in sorted(dist.iterdir()):
        target = split_archive(path.name)
        if target is not None:
            archives.append((target, path))

    found = {target for target, _ in archives}
    expected = expected_targets()
    if found != expected:
        for target in sorted(expected - found):
            print(f"missing archive for: {target}", file=sys.stderr)
        for target in sorted(found - expected):
            print(f"archive for unknown target: {target}", file=sys.stderr)
        sys.exit(f"archives in {dist} do not match targets.json")

    archives.sort(key=lambda item: sort_key(item[0]))

    assets = [
        {
            "name": path.name,
            "url": f"https://github.com/{repo}/releases/download/{tag}/{path.name}",
            "digest": f"sha256:{sha256(path)}",
        }
        for _, path in archives
    ]

    manifest = {
        "schema": 1,
        "releases": [
            {
                "version": version,
                "date": datetime.now(timezone.utc)
                .replace(microsecond=0)
                .isoformat()
                .replace("+00:00", "Z"),
                # 更新说明固定指向该版本的 Release 页面，不单独维护 notes.md。
                "notes_url": f"https://github.com/{repo}/releases/tag/{tag}",
                "assets": assets,
            }
        ],
    }

    output = dist / "latest.json"
    output.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {output} with {len(assets)} assets")


if __name__ == "__main__":
    main()
