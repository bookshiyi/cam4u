#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"

tag="${GITHUB_REF_NAME:?GITHUB_REF_NAME is required}"
version="${tag#v}"
mkdir -p dist
shopt -s nullglob

# build.yml 的 artifact 名就是最终资产名（target triple），这里只负责打包。
linux_bins=(binaries/cam4u-*-unknown-linux-gnu)
macos_bins=(binaries/cam4u-*-apple-darwin)
windows_bins=(binaries/cam4u-*-pc-windows-msvc.exe)
if [ "${#linux_bins[@]}" -ne 2 ] || [ "${#macos_bins[@]}" -ne 2 ] || [ "${#windows_bins[@]}" -ne 2 ]; then
    echo "::error::expected 2 binaries per platform, got linux=${#linux_bins[@]} macos=${#macos_bins[@]} windows=${#windows_bins[@]}"
    exit 1
fi

for f in "${linux_bins[@]}"; do
    name="$(basename "$f")"
    tmp="$(mktemp -d)"
    # download-artifact 会把权限归一成 644，直接 cp 出来的二进制不可执行；
    # 自更新又会按归档里的 mode 覆写安装文件，所以必须显式修正。
    chmod 755 "$tmp"
    install -m755 "$f" "$tmp/cam4u"
    cp README.md LICENSE "$tmp/"
    # 桌面入口和图标一起放进 tar.gz：AUR 的 cam4u-bin 只从 Release 资产装包，
    # 这样它不需要额外从仓库再拉文件。
    mkdir -p "$tmp/share/applications" "$tmp/share/icons/hicolor/scalable/apps" \
        "$tmp/share/icons/hicolor/256x256/apps"
    cp .github/packaging/linux/cam4u.desktop "$tmp/share/applications/"
    cp assets/icon.svg "$tmp/share/icons/hicolor/scalable/apps/cam4u.svg"
    cp assets/icon.png "$tmp/share/icons/hicolor/256x256/apps/cam4u.png"
    tar -czf "dist/${name}.tar.gz" -C "$tmp" .
    rm -rf "$tmp"
done

for f in "${macos_bins[@]}"; do
    name="$(basename "$f")"
    tmp="$(mktemp -d)"
    app="$tmp/cam4u.app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    chmod 755 "$tmp"
    install -m755 "$f" "$app/Contents/MacOS/cam4u"
    cp .github/packaging/macos/Info.plist "$app/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString ${version}" "$app/Contents/Info.plist"
    /usr/libexec/PlistBuddy -c "Set :CFBundleVersion ${version}" "$app/Contents/Info.plist"
    cp README.md LICENSE "$tmp/"
    codesign --force --deep --sign - "$app"
    tar -czf "dist/${name}.tar.gz" -C "$tmp" .
    rm -rf "$tmp"
done

for f in "${windows_bins[@]}"; do
    name="$(basename "$f" .exe)"
    tmp="$(mktemp -d)"
    cp "$f" "$tmp/cam4u.exe"
    cp README.md LICENSE "$tmp/"
    (cd "$tmp" && zip -q -r "$OLDPWD/dist/${name}.zip" .)
    rm -rf "$tmp"
done

# 发布资产是 README 里写死的固定集合；命名漂移（架构名、扩展名、版本号）
# 在这里就失败，而不是等用户装不上才发现。
expected=(
    "cam4u-x86_64-unknown-linux-gnu.tar.gz"
    "cam4u-aarch64-unknown-linux-gnu.tar.gz"
    "cam4u-x86_64-apple-darwin.tar.gz"
    "cam4u-aarch64-apple-darwin.tar.gz"
    "cam4u-x86_64-pc-windows-msvc.zip"
    "cam4u-aarch64-pc-windows-msvc.zip"
    "cam4u_${version}_amd64.deb"
    "cam4u_${version}_arm64.deb"
    "cam4u-${version}-1.x86_64.rpm"
    "cam4u-${version}-1.aarch64.rpm"
    "cam4u-${version}-x86_64.AppImage"
    "cam4u-${version}-aarch64.AppImage"
)
actual="$(cd dist && ls | grep -vE '^latest\.json$' | sort)"
want="$(printf '%s\n' "${expected[@]}" | sort)"
if [ "$actual" != "$want" ]; then
    echo "::error::dist/ does not match the expected asset set"
    diff <(printf '%s\n' "$want") <(printf '%s\n' "$actual") || true
    exit 1
fi

python3 .github/packaging/release/gen_manifest.py \
    dist "$version" "$tag" "bookshiyi/cam4u"

ls -lh dist
