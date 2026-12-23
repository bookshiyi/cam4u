#!/usr/bin/env bash
# 用 nfpm 把 linux release 二进制打成 .deb / .rpm。
#
# 用法：package-deb-rpm.sh <bindir> <outdir> <version>
#   bindir 里应有两个 cam4u-*-unknown-linux-gnu
#   version 形如 0.2.4（不带 v）
#
# nfpm 是纯 Go 工具，一个 x86_64 runner 就能同时产出 amd64 和 arm64 包，
# 不必每个架构各跑一次。依赖 nfpm 在 PATH 中（package/install-nfpm.sh）。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，本地从任意目录调用都能得到一致结果。
cd "$root"
bin_dir="${1:?usage: package-deb-rpm.sh <bindir> <outdir> <version>}"
out_dir="${2:?usage: package-deb-rpm.sh <bindir> <outdir> <version>}"
version="${3:?usage: package-deb-rpm.sh <bindir> <outdir> <version>}"
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "::error::version '$version' must look like 0.2.4 (no v prefix)" >&2
    exit 1
fi
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

# nfpm 接受 GOARCH 风格的架构名（amd64 / arm64），会自己翻译成
# deb 的 amd64/arm64 和 rpm 的 x86_64/aarch64。
# 文件名的期望集合由 verify/expected-assets.py 统一断言，这边只负责产出。
declare -A arch_of=([x86_64]=amd64 [aarch64]=arm64)

# 中间文件不放进 outdir（那里是要上传的内容），并在退出时清理。
stage_root="$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/cam4u-stage.XXXXXX")"
trap 'rm -rf "$stage_root"' EXIT

# 架构只信二进制本身：文件名和构建矩阵都可能张冠李戴。
# 注意锚定 ", 机器名"：file 输出里的 interpreter 路径也可能带 x86-64。
elf_arch() {
    case "$(file -b "$1")" in
        *", ARM aarch64"*) printf 'arm64' ;;
        *", x86-64"*) printf 'amd64' ;;
        *) return 1 ;;
    esac
}

# 依赖里的 glibc 下限从二进制的动态版本需求里推导，避免在旧发行版上
# "装得上、起不来"（dpkg 会直接拒绝安装，而不是运行时崩）。
# 不用 objdump：宿主 binutils 通常只带本机架构，x86 runner 读 aarch64 ELF
# 会拿不到符号表。直接扫描版本串与架构无关，且偏差方向安全（只会把下限抬高）。
glibc_floor() {
    local floor
    floor="$(grep -aoE 'GLIBC_[0-9]+(\.[0-9]+)+' "$1" \
        | sed 's/^GLIBC_//' \
        | sort -Vu | tail -n1)"
    [ -n "$floor" ] || return 1
    printf '%s' "$floor"
}

shopt -s nullglob
bins=("$bin_dir"/cam4u-*-unknown-linux-gnu)
# 数量由 publish 环节的 expected-assets.py 统一断言，这里只负责"有东西可打"。
if [ "${#bins[@]}" -lt 1 ]; then
    echo "::error::no linux binaries found in $bin_dir" >&2
    exit 1
fi

for bin in "${bins[@]}"; do
    cpu="$(basename "$bin")"
    cpu="${cpu#cam4u-}"
    cpu="${cpu%%-*}"
    arch="${arch_of[$cpu]:?unsupported cpu: $cpu}"

    actual="$(elf_arch "$bin")" \
        || { echo "::error::$bin is not an x86_64/aarch64 ELF" >&2; exit 1; }
    if [ "$actual" != "$arch" ]; then
        echo "::error::$bin contains $actual code, expected $arch" >&2
        exit 1
    fi

    GLIBC_FLOOR="$(glibc_floor "$bin")" \
        || { echo "::error::cannot read GLIBC symbol versions from $bin" >&2; exit 1; }
    export GLIBC_FLOOR

    # nfpm.yaml 用 ${CAM4U_STAGE} 读取静态文件，这里按架构准备独立目录。
    stage="$stage_root/$cpu"
    mkdir -p "$stage"
    export CAM4U_STAGE="$stage"
    install -m755 "$bin" "$stage/cam4u"
    install -m644 "$root/.github/packaging/templates/cam4u.desktop" "$stage/cam4u.desktop"
    install -m644 "$root/assets/icon.svg" "$stage/cam4u.svg"
    install -m644 "$root/assets/icon.png" "$stage/cam4u.png"
    install -m644 "$root/LICENSE" "$stage/LICENSE"

    for packager in deb rpm; do
        if [ "$packager" = deb ]; then
            target="$out_dir/cam4u_${version}_${arch}.deb"
        else
            target="$out_dir/cam4u-${version}-1.${cpu}.rpm"
        fi
        NFPM_ARCH="$arch" CAM4U_PKG_VERSION="$version" \
            nfpm package --config "$root/.github/packaging/templates/nfpm.yaml" \
            --packager "$packager" --target "$target"
    done

    echo "packaged $cpu (glibc >= $GLIBC_FLOOR)" >&2
done
