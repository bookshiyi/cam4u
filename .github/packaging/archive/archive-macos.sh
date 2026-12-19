#!/usr/bin/env bash
# 把 macOS release 二进制组装成 cam4u.app 并归档为 cam4u-<triple>.tar.gz。
# 必须在 macOS 上运行：PlistBuddy 和 codesign 只有这里有。
#
# 用法：archive-macos.sh <bindir> <outdir> <version>
#   bindir 里应有两个 cam4u-*-apple-darwin
#   version 形如 0.2.4（不带 v），写进 Info.plist；
#   Nightly 允许 0.2.6-nightly.20261218.42 这样的预发布后缀。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，本地从任意目录调用都能得到一致结果。
cd "$root"
bin_dir="${1:?usage: archive-macos.sh <bindir> <outdir> <version>}"
out_dir="${2:?usage: archive-macos.sh <bindir> <outdir> <version>}"
version="${3:?usage: archive-macos.sh <bindir> <outdir> <version>}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    echo "::error::version '$version' must look like 0.2.4 or 0.2.4-nightly.20261218.1 (no v prefix)" >&2
    exit 1
fi
# CFBundleShortVersionString 只写 base（Apple 约定 1–3 段数字）；
# nightly 的递增构建号放进 CFBundleVersion（20261218.42），稳定版沿用 base。
base_version="${version%%-*}"
bundle_version="$base_version"
if [[ "$version" == *-nightly.* ]]; then
    bundle_version="${version#*-nightly.}"
    if [[ ! "$bundle_version" =~ ^[0-9]+(\.[0-9]+)?$ ]]; then
        echo "::error::nightly version '$version' has no numeric CFBundleVersion suffix" >&2
        exit 1
    fi
fi
mkdir -p "$out_dir"

shopt -s nullglob
bins=("$bin_dir"/cam4u-*-apple-darwin)
if [ "${#bins[@]}" -lt 1 ]; then
    echo "::error::no macOS binaries found in $bin_dir" >&2
    exit 1
fi

for bin in "${bins[@]}"; do
    name="$(basename "$bin")"
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' EXIT
    app="$tmp/cam4u.app"

    chmod 755 "$tmp"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    install -m755 "$bin" "$app/Contents/MacOS/cam4u"
    # Finder 和 Dock 读的是 bundle 里的 .icns；Info.plist 的 CFBundleIconFile
    # 只负责指路。少了这个文件，安装后就是通用空白图标。
    install -m644 "$root/assets/icon.icns" "$app/Contents/Resources/cam4u.icns"
    cp "$root/.github/packaging/templates/Info.plist" "$app/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString ${base_version}" \
        "$app/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion ${bundle_version}" \
        "$app/Contents/Info.plist"
    cp "$root/README.md" "$root/LICENSE" "$tmp/"

    # 未接入 Developer ID 前的 ad-hoc 签名：保证 Gatekeeper 认为 bundle 完整，
    # 但不提供可信来源，用户首次运行仍需放行。
    codesign --force --deep --sign - "$app"

    tar -czf "$out_dir/${name}.tar.gz" -C "$tmp" .
    # 立刻回读一遍，截断的归档不要留到发布。
    tar -tzf "$out_dir/${name}.tar.gz" >/dev/null
    echo "archived ${name}.tar.gz" >&2

    rm -rf "$tmp"
    trap - EXIT
done
