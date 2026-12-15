#!/usr/bin/env bash
# 用 appimagetool 把 release 二进制打成 AppImage。
#
# 用法：build-appimage.sh <binary>（相对仓库根目录或绝对路径）
# 环境变量：
#   CAM4U_PKG_VERSION / GITHUB_REF_NAME  必填其一，决定输出文件名
#   APPIMAGETOOL                         appimagetool 路径（默认从 PATH 查找）
#   ARCH                                 可选断言：二进制必须匹配这个架构
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
bin="${1:?usage: build-appimage.sh <binary>}"
case "$bin" in
    /*) ;;
    *) bin="$root/$bin" ;;
esac

version="${CAM4U_PKG_VERSION:-${GITHUB_REF_NAME:?CAM4U_PKG_VERSION or GITHUB_REF_NAME is required}}"
version="${version#v}"
appimagetool="${APPIMAGETOOL:-appimagetool}"

# 架构以 ELF 为准；输出文件名也用这里的结果，避免矩阵和实际内容错位。
# 注意锚定 ", 机器名"：file 输出里的 interpreter 路径也可能带 x86-64。
case "$(file -b "$bin")" in
    *", ARM aarch64"*) elf=aarch64 ;;
    *", x86-64"*) elf=x86_64 ;;
    *) echo "::error::$bin is not an x86_64/aarch64 ELF"; exit 1 ;;
esac
if [ -n "${ARCH:-}" ] && [ "$ARCH" != "$elf" ]; then
    echo "::error::$bin contains $elf code, expected $ARCH"
    exit 1
fi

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
# --no-appstream 在旧版（1.9.x）和新版（continuous）都支持，但仍做一次探测，
# 避免将来版本移除该参数时整个发布卡在最后一步。
tool_args=()
help_text="$(APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool" --help 2>&1 || true)"
# 用 case 而不是 `printf | grep -q`：后者命中即退出，可能让 printf 收到 SIGPIPE。
case "$help_text" in
    *--no-appstream*) tool_args+=(--no-appstream) ;;
esac

# appimagetool 会自己去 type2-runtime 的 continuous tag 下载 runtime，
# 那一步没有重试；网络抖动时整条发布都会卡在这里。
output="$root/dist/cam4u-${version}-${elf}.AppImage"
for attempt in 1 2 3; do
    if APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool" "${tool_args[@]}" "$appdir" "$output"; then
        break
    fi
    rm -f "$output"
    if [ "$attempt" -eq 3 ]; then
        echo "::error::appimagetool failed after ${attempt} attempts"
        exit 1
    fi
    echo "appimagetool failed (attempt ${attempt}/3), retrying…"
    sleep 5
done
ls -lh "$root/dist"
