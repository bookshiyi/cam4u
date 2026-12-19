#!/usr/bin/env python3
"""从 packaging/targets.json 推导一次发布应有的资产集合。

targets.json 是唯一真源：构建矩阵、安装包矩阵和这里的期望集合都从它来，
新增架构只需要改那一个文件。

用法：
    expected-assets.py list <version>
    expected-assets.py check <version> <dist-dir>
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
TARGETS = ROOT / ".github" / "packaging" / "targets.json"

INSTALLERS = {"deb", "rpm", "appimage"}
PLATFORMS = {"linux", "macos", "windows"}
# runner 决定 PR 里的代码跑在什么机器上。只允许 GitHub 托管的 label，
# 免得一次 PR 就能把 job 导到自托管机器（或是不存在的 label）。
RUNNER_PREFIXES = ("ubuntu-", "windows-", "macos-")

# 同一个架构在三种打包格式里的名字都不一样，映射只在这里维护一次。
DEB_ARCH = {"x86_64": "amd64", "aarch64": "arm64"}
RPM_ARCH = {"x86_64": "x86_64", "aarch64": "aarch64"}


def load_targets() -> list[dict]:
    targets = json.loads(TARGETS.read_text(encoding="utf-8"))
    if not isinstance(targets, list) or not targets:
        sys.exit(f"{TARGETS}: expected a non-empty array")

    seen: set[str] = set()
    for entry in targets:
        for key in ("name", "runner", "target", "platform", "arch"):
            if key not in entry:
                sys.exit(f"{TARGETS}: entry is missing '{key}': {entry}")
        if entry["name"] in seen:
            sys.exit(f"{TARGETS}: duplicate target name '{entry['name']}'")
        seen.add(entry["name"])

        # 拼错 installers（例如 "appimagex"）不会报错，只会安静地少发一个资产，
        # 所以这里必须是白名单而不是"认识几个算几个"。
        if "installers" not in entry:
            # 新平台忘写 installers 会"静默不产任何安装包"，比报错危险得多。
            sys.exit(f"{TARGETS}: entry is missing 'installers': {entry['name']}")
        if not entry["runner"].startswith(RUNNER_PREFIXES):
            sys.exit(f"{TARGETS}: runner '{entry['runner']}' is not a hosted label")
        if entry["platform"] not in PLATFORMS:
            sys.exit(f"{TARGETS}: unknown platform '{entry['platform']}' in {entry['name']}")
        unknown = set(entry.get("installers", [])) - INSTALLERS
        if unknown:
            sys.exit(f"{TARGETS}: unknown installers {sorted(unknown)} in {entry['name']}")
    return targets


def mapped(table: dict[str, str], arch: str, kind: str) -> str:
    try:
        return table[arch]
    except KeyError:
        sys.exit(f"no {kind} architecture name for '{arch}'")


def expected(version: str, *, archives_only: bool = False) -> list[str]:
    names: list[str] = []
    for entry in load_targets():
        suffix = ".zip" if entry["platform"] == "windows" else ".tar.gz"
        names.append(f"cam4u-{entry['target']}{suffix}")
        if archives_only:
            continue

        installers = entry.get("installers", [])
        arch = entry["arch"]
        if "deb" in installers:
            names.append(f"cam4u_{version}_{mapped(DEB_ARCH, arch, 'deb')}.deb")
        if "rpm" in installers:
            names.append(f"cam4u-{version}-1.{mapped(RPM_ARCH, arch, 'rpm')}.rpm")
        if "appimage" in installers:
            names.append(f"cam4u-{version}-{arch}.AppImage")
    return names


def check(version: str, dist: Path, *, archives_only: bool = False) -> None:
    want = sorted(expected(version, archives_only=archives_only))
    # latest.json 是 publish 环节自己生成的，不属于期望集合。
    actual = sorted(
        path.name
        for path in dist.iterdir()
        if path.is_file() and path.name != "latest.json"
    )

    # 0 字节文件会带着正确名字通过"集合正确"的检查，然后被生成进 latest.json，
    # 让清单给坏文件背书。这里必须先挡住。
    empty = sorted(
        path.name
        for path in dist.iterdir()
        if path.is_file() and path.name != "latest.json" and path.stat().st_size == 0
    )
    if empty:
        sys.exit(f"::error::empty assets in {dist}: {', '.join(empty)}")

    if actual != want:
        for name in want:
            if name not in actual:
                print(f"missing: {name}", file=sys.stderr)
        for name in actual:
            if name not in want:
                print(f"unexpected: {name}", file=sys.stderr)
        sys.exit(
            f"::error::{dist} does not match targets.json "
            f"({len(want)} expected, {len(actual)} found)"
        )

    print(f"asset set ok: {len(want)} files")


def main() -> None:
    args = sys.argv[1:]
    archives_only = "--archives-only" in args
    args = [arg for arg in args if arg != "--archives-only"]
    if len(args) < 2:
        sys.exit(
            "usage: expected-assets.py [--archives-only] list <version>\n"
            "       expected-assets.py [--archives-only] check <version> <dist-dir>"
        )

    command, version = args[0], args[1]
    if command == "list" and len(args) == 2:
        for name in expected(version, archives_only=archives_only):
            print(name)
    elif command == "check" and len(args) == 3:
        check(version, Path(args[2]), archives_only=archives_only)
    else:
        sys.exit(f"unknown command: {' '.join(sys.argv[1:])}")


if __name__ == "__main__":
    main()
