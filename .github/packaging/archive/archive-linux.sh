#!/usr/bin/env bash
# 把 linux release 二进制打成交付归档 cam4u-<triple>.tar.gz。
#
# 用法：archive-linux.sh <bindir> <outdir>
#   bindir 里应有两个 cam4u-*-unknown-linux-gnu（x86_64 + aarch64）
#
# 归档内容同时是自更新下载的那一份和 AUR cam4u-bin / cam4u-nightly-bin 的安装源，
# 所以布局（./cam4u 可执行、./share/... 桌面文件）是硬契约。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，本地从任意目录调用都能得到一致结果。
cd "$root"
bin_dir="${1:?usage: archive-linux.sh <bindir> <outdir>}"
out_dir="${2:?usage: archive-linux.sh <bindir> <outdir>}"
mkdir -p "$out_dir"

shopt -s nullglob
bins=("$bin_dir"/cam4u-*-unknown-linux-gnu)
# 这里只断言"拿到了二进制"；确切的架构集合由 publish 环节的
# expected-assets.py 按 targets.json 校验，避免两处各写一份数量。
if [ "${#bins[@]}" -lt 1 ]; then
    echo "::error::no linux binaries found in $bin_dir" >&2
    exit 1
fi

for bin in "${bins[@]}"; do
    name="$(basename "$bin")"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT

    # download-artifact 会把权限归一成 644；自更新会按归档里的 mode 覆写安装文件，
    # 所以必须显式恢复可执行位。
    chmod 755 "$tmp"
    install -m755 "$bin" "$tmp/cam4u"
    cp "$root/README.md" "$root/LICENSE" "$tmp/"

    # 桌面入口和图标一起进归档：AUR 的 cam4u-bin / cam4u-nightly-bin 只从
    # Release 资产装包，这样它们不需要再从仓库拉文件。
    mkdir -p "$tmp/share/applications" "$tmp/share/icons/hicolor/scalable/apps" \
        "$tmp/share/icons/hicolor/256x256/apps"
    cp "$root/.github/packaging/templates/cam4u.desktop" "$tmp/share/applications/"
    cp "$root/assets/icon.svg" "$tmp/share/icons/hicolor/scalable/apps/cam4u.svg"
    cp "$root/assets/icon.png" "$tmp/share/icons/hicolor/256x256/apps/cam4u.png"

    tar -czf "$out_dir/${name}.tar.gz" -C "$tmp" .
    # 刚写出来的归档立刻读一遍：截断或 gzip 损坏在这里就失败，
    # 而不是等到用户解压。
    tar -tzf "$out_dir/${name}.tar.gz" >/dev/null
    echo "archived ${name}.tar.gz" >&2

    rm -rf "$tmp"
    trap - EXIT
done
