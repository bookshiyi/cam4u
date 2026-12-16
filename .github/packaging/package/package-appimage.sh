#!/usr/bin/env bash
# 用 appimagetool 把一个 linux release 二进制打成 AppImage。
# 必须在目标架构上运行：appimagetool 本身也是 AppImage。
#
# 用法：package-appimage.sh <binary> <outdir> <version> [expected-arch]
#   binary         单个 cam4u-<triple>-unknown-linux-gnu
#   version        形如 0.2.4（不带 v）
#   expected-arch  可选断言：二进制必须匹配 x86_64 / aarch64
#
# 环境变量：
#   APPIMAGETOOL   appimagetool 路径（默认从 PATH 查找）
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，本地从任意目录调用都能得到一致结果。
cd "$root"
bin="${1:?usage: package-appimage.sh <binary> <outdir> <version> [arch]}"
out_dir="${2:?usage: package-appimage.sh <binary> <outdir> <version> [arch]}"
version="${3:?usage: package-appimage.sh <binary> <outdir> <version> [arch]}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "::error::version '$version' must look like 0.2.4 (no v prefix)" >&2
    exit 1
fi
expected_arch="${4:-}"
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

case "$bin" in
    /*) ;;
    *) bin="$root/$bin" ;;
esac
appimagetool="${APPIMAGETOOL:-appimagetool}"

# 架构以 ELF 为准；输出文件名也用这里的结果，避免矩阵和实际内容错位。
# 注意锚定 ", 机器名"：file 输出里的 interpreter 路径也可能带 x86-64。
case "$(file -b "$bin")" in
    *", ARM aarch64"*) elf=aarch64 ;;
    *", x86-64"*) elf=x86_64 ;;
    *) echo "::error::$bin is not an x86_64/aarch64 ELF" >&2; exit 1 ;;
esac
if [ -n "$expected_arch" ] && [ "$expected_arch" != "$elf" ]; then
    echo "::error::$bin contains $elf code, expected $expected_arch" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
appdir="$work/Cam4u.AppDir"

# 标准 AppDir 布局：程序、桌面文件、图标各就各位。
install -Dm755 "$bin" "$appdir/usr/bin/cam4u"
install -Dm644 "$root/.github/packaging/templates/cam4u.desktop" \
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
output="$out_dir/cam4u-${version}-${elf}.AppImage"
for attempt in 1 2 3; do
    if APPIMAGE_EXTRACT_AND_RUN=1 "$appimagetool" ${tool_args[@]+"${tool_args[@]}"} "$appdir" "$output"; then
        break
    fi
    rm -f "$output"
    if [ "$attempt" -eq 3 ]; then
        echo "::error::appimagetool failed after ${attempt} attempts" >&2
        exit 1
    fi
    echo "appimagetool failed (attempt ${attempt}/3), retrying…" >&2
    sleep 5
done

echo "packaged $(basename "$output")" >&2
