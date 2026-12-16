#!/usr/bin/env python3
"""把 release 二进制渲染成一个可用于 winapp pack 的 MSIX 暂存目录。

用法：gen-msix-staging.py <version> <target> <exe> <outdir>

输出目录内容：cam4u.exe 和 Package.appxmanifest。图标资产不在这里生成——
打包时由 `winapp manifest update-assets assets/icon.svg` 从唯一母版图派生
商店要求的全部尺寸变体，仓库里只保留一份 SVG/PNG 母版。

<Rust target triple> 是唯一会写进 ProcessorArchitecture 的地方；winapp 在打包
时还会按 PE 头逐 slice 覆盖一次，所以这里按 triple 推导只为让单目录打包也正确。

配置全部来自环境变量，因为它们是 Partner Center 预留的标识，不该写死在仓库里：
  MSSTORE_IDENTITY_NAME           包标识名（Partner Center → 包标识名）
  MSSTORE_PUBLISHER               发布者，必须形如 CN=<guid>
  MSSTORE_PUBLISHER_DISPLAY_NAME  发布者显示名
  CAM4U_DISPLAY_NAME              可选，默认 cam4u
  CAM4U_DESCRIPTION               可选

在 Linux 上也能跑（只做文本渲染和拷贝），所以 verify-inputs.sh 会用它做冒烟测试。
"""

from __future__ import annotations

import os
import re
import shutil
import sys
from pathlib import Path
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parents[3]
TEMPLATE = (
    ROOT / ".github" / "packaging" / "templates" / "msix" / "Package.appxmanifest"
)
MANIFEST_NAME = "Package.appxmanifest"

# target triple → MSIX ProcessorArchitecture。只在这里维护一次，
# workflow 里不再有"靠前缀猜架构"的映射表。
ARCH_BY_TARGET = {
    "x86_64-pc-windows-msvc": "x64",
    "aarch64-pc-windows-msvc": "arm64",
}

PLACEHOLDER = re.compile(r"@([A-Z_]+)@")
# Partner Center 的包标识名：字母数字开头，允许 . 和 -，3..50 字符。
IDENTITY = re.compile(r"[A-Za-z0-9][A-Za-z0-9.-]{2,49}")
PUBLISHER = re.compile(
    r"CN=[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}"
)


def fail(message: str) -> None:
    sys.exit(f"::error::{message}")


def require_env(name: str) -> str:
    value = os.environ.get(name, "").strip()
    if not value:
        fail(f"{name} is required (configure the MS Store identity variables)")
    return value


def msix_version(version: str) -> str:
    """MSIX 的 Version 必须是四段，每段 0-65535，且不能全零。"""
    match = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", version)
    if not match:
        fail(f"version '{version}' must look like 0.2.4 (no v prefix, no pre-release)")
    parts = [int(group) for group in match.groups()] + [0]
    for part in parts:
        if part > 65535:
            fail(f"version '{version}' exceeds the MSIX limit of 65535 per field")
    if not any(parts):
        # 0.0.0.0 会被 Store/Windows 拒绝，而且 winapp 会把它换成时间戳版本，
        # 于是商店版本和 tag 对不上。
        fail("version 0.0.0 cannot be used as an MSIX version")
    return ".".join(str(part) for part in parts)


def main() -> None:
    if len(sys.argv) != 5:
        sys.exit("usage: gen-msix-staging.py <version> <target> <exe> <outdir>")

    version, target, exe, out_dir = (
        sys.argv[1],
        sys.argv[2],
        Path(sys.argv[3]),
        Path(sys.argv[4]),
    )
    arch = ARCH_BY_TARGET.get(target)
    if arch is None:
        fail(f"unsupported Windows target '{target}' (known: {sorted(ARCH_BY_TARGET)})")
    if not exe.is_file():
        fail(f"binary not found: {exe}")

    identity = require_env("MSSTORE_IDENTITY_NAME")
    # 填成显示名（带空格/中文）会一路通过构建，最后被商店拒绝。
    if not IDENTITY.fullmatch(identity):
        fail(
            "MSSTORE_IDENTITY_NAME must be the Partner Center package identity "
            f"(letters, digits, '.', '-', 3-50 chars), got '{identity}'"
        )
    publisher = require_env("MSSTORE_PUBLISHER")
    # 最常见的填错是把"发布者显示名"填进来；商店的 Publisher 永远是
    # Partner Center 分配的 CN=<GUID>，提前挡住比等 Store 拒绝便宜得多。
    if not PUBLISHER.fullmatch(publisher):
        fail(
            "MSSTORE_PUBLISHER must be the Partner Center publisher id, "
            f"CN=<guid> (got '{publisher}')"
        )
    publisher_display_name = require_env("MSSTORE_PUBLISHER_DISPLAY_NAME")

    values = {
        "IDENTITY_NAME": identity,
        "PUBLISHER": publisher,
        "PUBLISHER_DISPLAY_NAME": publisher_display_name,
        "VERSION": msix_version(version),
        "ARCH": arch,
        "DISPLAY_NAME": os.environ.get("CAM4U_DISPLAY_NAME", "").strip() or "cam4u",
        "DESCRIPTION": os.environ.get("CAM4U_DESCRIPTION", "").strip()
        or "Multi-camera USB camera preview with barcode detection",
    }

    # 单次正则替换，避免 @DISPLAY_NAME@ 命中 @PUBLISHER_DISPLAY_NAME@ 的一部分。
    def substitute(match: re.Match[str]) -> str:
        key = match.group(1)
        if key not in values:
            fail(f"unknown placeholder @{key}@ in {TEMPLATE}")
        # 占位符都落在属性值里，escape() 只处理 & < >，引号必须自己补。
        return escape(values[key], {'"': "&quot;"})

    manifest = PLACEHOLDER.sub(substitute, TEMPLATE.read_text(encoding="utf-8"))

    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / MANIFEST_NAME).write_text(manifest, encoding="utf-8")
    shutil.copyfile(exe, out_dir / "cam4u.exe")

    print(f"staged MSIX {target} ({arch}) {values['VERSION']} in {out_dir}", file=sys.stderr)


if __name__ == "__main__":
    main()
