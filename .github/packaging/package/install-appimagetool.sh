#!/usr/bin/env bash
# 下载 appimagetool 到 $RUNNER_TEMP，并把路径写进 APPIMAGETOOL 环境变量文件。
#
# 用法：install-appimagetool.sh <version> <x86_64|aarch64>
#
# appimagetool 的 release 没有 checksums 文件，只能钉 tag；它构建时还会从
# type2-runtime 的 continuous tag 取 runtime，那一步无法钉。
set -euo pipefail

version="${1:?usage: install-appimagetool.sh <version> <arch>}"
arch="${2:?usage: install-appimagetool.sh <version> <arch>}"
tool="appimagetool-${arch}.AppImage"
url="https://github.com/AppImage/appimagetool/releases/download/${version}/${tool}"

destination="$(mktemp "${RUNNER_TEMP:-/tmp}/appimagetool.XXXXXX")"
curl -fsSL --retry 5 --retry-all-errors --retry-delay 3 -o "$destination" "$url"

# 错误页有时也是 200；断言拿到的是 ELF，否则后面 appimagetool 会以莫名其妙的方式失败。
magic="$(head -c 4 "$destination")"
if [ "$magic" != "$(printf '\177ELF')" ]; then
    echo "::error::$url did not return an AppImage" >&2
    exit 1
fi
chmod +x "$destination"
echo "APPIMAGETOOL=$destination" >> "${GITHUB_ENV:?GITHUB_ENV is required}"
echo "arch: $arch" >&2
