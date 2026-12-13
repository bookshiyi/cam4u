#!/usr/bin/env python3
"""Generate the update manifest and release body from the packaged assets.

Build artifacts already use target-triple names, e.g.
`cam4u-x86_64-unknown-linux-gnu`. This script hashes the archives and derives
platform labels/order for the release body; it never renames the assets.
"""

from __future__ import annotations

import hashlib
import json
import sys
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent
FOOTER_FILE = ROOT / "footer.md"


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


def label_for(target: str) -> str:
    arch = target.split("-", 1)[0]
    match os_kind(target):
        case "linux":
            return f"Linux {arch}"
        case "apple":
            return "macOS Intel" if arch == "x86_64" else "macOS Apple Silicon"
        case "windows":
            return "Windows x86_64" if arch == "x86_64" else "Windows ARM64"
        case _:
            return target


def sort_key(target: str) -> tuple[int, int]:
    order = {"linux": 0, "apple": 1, "windows": 2}
    return (order.get(os_kind(target), 9), 0 if target.startswith("x86_64") else 1)


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as file:
        for chunk in iter(lambda: file.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def write_body(path: Path, targets: list[str]) -> None:
    lines = [
        "### 下载与运行",
        "",
        "应用启动后会自动检查更新；也可以点击左下角的版本号手动检查。",
        "",
        "| 平台 | 下载 |",
        "| --- | --- |",
    ]
    lines.extend(
        f"| {label_for(target)} | `cam4u-{target}{'.zip' if os_kind(target) == 'windows' else '.tar.gz'}` |"
        for target in targets
    )
    lines.extend(["", FOOTER_FILE.read_text().rstrip(), ""])
    path.write_text("\n".join(lines))


def main() -> None:
    if len(sys.argv) not in (5, 6):
        sys.exit(
            "usage: gen_manifest.py <dist-dir> <version> <tag> <owner/repo> [body-path]"
        )

    dist = Path(sys.argv[1])
    version = sys.argv[2]
    tag = sys.argv[3]
    repo = sys.argv[4]
    body_path = Path(sys.argv[5]) if len(sys.argv) == 6 else None

    archives: list[tuple[str, Path]] = []
    for path in sorted(dist.iterdir()):
        target = split_archive(path.name)
        if target is not None:
            archives.append((target, path))

    counts = Counter(os_kind(target) for target, _ in archives)
    if counts != {"linux": 2, "apple": 2, "windows": 2}:
        sys.exit(f"expected 2 assets per platform, got {dict(counts)}")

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

    if body_path is not None:
        write_body(body_path, [target for target, _ in archives])
        print(f"wrote {body_path}")


if __name__ == "__main__":
    main()
