#!/usr/bin/env bash
# 把 Windows release 二进制打成交付归档 cam4u-<triple>.zip。
#
# 用法：archive-windows.sh <bindir> <outdir>
#   bindir 里应有两个 cam4u-*-pc-windows-msvc.exe
#
# 在 ubuntu runner 上执行：zip 在 Windows 的 Git Bash 里不可用，而打 zip
# 本身不需要任何 Windows 工具。二进制由 build 环节产出并随 artifact 传递。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，本地从任意目录调用都能得到一致结果。
cd "$root"
bin_dir="${1:?usage: archive-windows.sh <bindir> <outdir>}"
out_dir="${2:?usage: archive-windows.sh <bindir> <outdir>}"
mkdir -p "$out_dir"
# 交给 python 的路径必须是绝对的。
out_dir="$(cd "$out_dir" && pwd)"

shopt -s nullglob
bins=("$bin_dir"/cam4u-*-pc-windows-msvc.exe)
if [ "${#bins[@]}" -lt 1 ]; then
    echo "::error::no Windows binaries found in $bin_dir" >&2
    exit 1
fi

for bin in "${bins[@]}"; do
    name="$(basename "$bin" .exe)"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    cp "$bin" "$tmp/cam4u.exe"
    cp "$root/README.md" "$root/LICENSE" "$tmp/"

    # 用 python 的 zipfile 而不是 `zip` 命令：少一个系统依赖。
    # 条目顺序稳定，但字节不可复现——zipfile 会写入文件的 mtime。
    python3 - "$out_dir/${name}.zip" "$tmp" <<'PY'
import os
import sys
import zipfile

target, source = sys.argv[1], sys.argv[2]
with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as archive:
    for root, _, files in os.walk(source):
        for name in sorted(files):
            path = os.path.join(root, name)
            archive.write(path, os.path.relpath(path, source))

# 写完立刻校验 CRC：坏归档不应该留到发布。
with zipfile.ZipFile(target) as archive:
    if archive.testzip() is not None:
        raise SystemExit(f"corrupt zip entry in {target}")
PY
    echo "archived ${name}.zip" >&2

    rm -rf "$tmp"
    trap - EXIT
done
