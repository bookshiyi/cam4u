#!/usr/bin/env bash
# 用 appimagetool 把 release 二进制打成 AppImage。
#
# 用法：build-appimage.sh <binary>
# 环境变量：
#   VERSION / GITHUB_REF_NAME  必填其一，决定输出文件名
#   APPIMAGETOOL               appimagetool 路径（默认从 PATH 查找）
#   ARCH                       appimagetool 的架构名（x86_64 / aarch64），
#                              不设置时由 appimagetool 从 ELF 头自动识别
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
bin="${1:?usage: build-appimage.sh <binary>}"

version="${VERSION:-${GITHUB_REF_NAME:?VERSION or GITHUB_REF_NAME is required}}"
version="${version#v}"
appimagetool="${APPIMAGETOOL:-appimagetool}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
appdir="$work/Cam4u.AppDir"

# 标准 AppDir 布局：程序、桌面文件、图标各就各位。
install -Dm755 "$bin" "$appdir/usr/bin/cam4u"
install -Dm644 "$root/.github/packaging/linux/cam4u.desktop" \
    "$appdir/usr/share/applications/cam4u.desktop"
install -Dm644 "$root/assets/icon.svg" \
    "$appdir/usr/share/icons/hicolor/scalable/apps/cam4u.svg"
install -Dm644 "$root/assets/icon.png" \
    "$appdir/usr/share/icons/hicolor/256x256/apps/cam4u.png"
install -Dm644 "$root/LICENSE" "$appdir/usr/share/licenses/cam4u/LICENSE"

# AppImage 规范要求 AppDir 根目录有 .desktop、与 Icon= 同名的图标和 AppRun。
# .DirIcon 只能从 PNG 生成，所以根目录放 PNG，SVG 保留给桌面环境。
cp "$appdir/usr/share/applications/cam4u.desktop" "$appdir/cam4u.desktop"
cp "$appdir/usr/share/icons/hicolor/scalable/apps/cam4u.svg" "$appdir/cam4u.svg"
cp "$appdir/usr/share/icons/hicolor/256x256/apps/cam4u.png" "$appdir/cam4u.png"
ln -s usr/bin/cam4u "$appdir/AppRun"

mkdir -p "$root/dist"
# appimagetool 自己也是 AppImage；没有 FUSE 的 runner 用 extract-and-run 模式。
APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool" --no-appstream "$appdir" \
    "$root/dist/cam4u-${version}-${ARCH:-$(uname -m)}.AppImage"
ls -lh "$root/dist"
