#!/usr/bin/env bash
# 安装 nfpm（纯 Go 的跨平台打包工具）。
#
# 用法：install-nfpm.sh <version>      例如 install-nfpm.sh v2.49.2
#
# 校验 checksums.txt 而不是只看 HTTP 200：发布链路里引入的每个二进制
# 都应该是可验证的。
set -euo pipefail

version="${1:?usage: install-nfpm.sh <version>}"

# 归档名写死了 x86_64；在 arm runner 上跑只会得到一个 404，提前说清楚原因。
host_arch="$(uname -m)"
if [ "$host_arch" != "x86_64" ]; then
    echo "::error::nfpm is pinned to x86_64 Linux builds, host is $host_arch" >&2
    exit 1
fi
tool="nfpm_${version#v}_Linux_x86_64.tar.gz"
base="https://github.com/goreleaser/nfpm/releases/download/${version}"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL --retry 5 --retry-all-errors -o "$work/$tool" "$base/$tool"
curl -fsSL --retry 5 --retry-all-errors -o "$work/checksums.txt" "$base/checksums.txt"

line="$(awk -v t="$tool" '$NF == t' "$work/checksums.txt")"
if [ -z "$line" ]; then
    echo "::error::$tool is not listed in checksums.txt" >&2
    exit 1
fi
printf '%s\n' "$line" | (cd "$work" && sha256sum -c -)

sudo tar -xzf "$work/$tool" -C /usr/local/bin nfpm
nfpm --version
