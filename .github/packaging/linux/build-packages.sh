#!/usr/bin/env bash
# 用 nfpm 把 release 二进制打成 .deb / .rpm。
#
# 输入：binaries/cam4u-<triple>-unknown-linux-gnu（build.yml 的 artifact）
# 输出：dist/cam4u_<version>_<debarch>.deb、dist/cam4u-<version>-1.<rpmarch>.rpm
#
# 依赖 nfpm 在 PATH 中；它是纯 Go 工具，可以在 x86_64 runner 上同时产出
# amd64 和 arm64 包，不需要各自的 runner。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"

version="${CAM4U_PKG_VERSION:-${GITHUB_REF_NAME:?CAM4U_PKG_VERSION or GITHUB_REF_NAME is required}}"
version="${version#v}"
mkdir -p dist

# nfpm 接受 GOARCH 风格的架构名（amd64 / arm64），会自己翻译成
# deb 的 amd64/arm64 和 rpm 的 x86_64/aarch64。
declare -A arch_of=([x86_64]=amd64 [aarch64]=arm64)

# 中间文件不放进 dist/（那里是要上传的内容），并在退出时清理。
stage="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/cam4u-stage"
rm -rf "$stage"
trap 'rm -rf "$stage"' EXIT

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

found=0
for bin in binaries/cam4u-*-unknown-linux-gnu; do
    if [ ! -f "$bin" ]; then
        continue
    fi
    found=$((found + 1))

    cpu="$(basename "$bin")"
    cpu="${cpu#cam4u-}"
    cpu="${cpu%%-*}"
    arch="${arch_of[$cpu]:?unsupported cpu: $cpu}"

    actual="$(elf_arch "$bin")" \
        || { echo "::error::$bin is not an x86_64/aarch64 ELF"; exit 1; }
    if [ "$actual" != "$arch" ]; then
        echo "::error::$bin contains $actual code, expected $arch"
        exit 1
    fi

    GLIBC_FLOOR="$(glibc_floor "$bin")" \
        || { echo "::error::cannot read GLIBC symbol versions from $bin"; exit 1; }
    export GLIBC_FLOOR

    # nfpm.yaml 用 ${CAM4U_STAGE} 读取静态文件，这里按架构重铺一次。
    rm -rf "$stage"
    mkdir -p "$stage"
    export CAM4U_STAGE="$stage"
    install -m755 "$bin" "$stage/cam4u"
    install -m644 .github/packaging/linux/cam4u.desktop "$stage/cam4u.desktop"
    install -m644 assets/icon.svg "$stage/cam4u.svg"
    install -m644 assets/icon.png "$stage/cam4u.png"
    install -m644 LICENSE "$stage/LICENSE"

    for packager in deb rpm; do
        if [ "$packager" = deb ]; then
            target="dist/cam4u_${version}_${arch}.deb"
        else
            target="dist/cam4u-${version}-1.${cpu}.rpm"
        fi
        NFPM_ARCH="$arch" CAM4U_PKG_VERSION="$version" \
            nfpm package --config .github/packaging/linux/nfpm.yaml \
            --packager "$packager" --target "$target"
    done

    echo "packaged $cpu (glibc >= $GLIBC_FLOOR)"
done

# 少一个架构就少发一组包，必须在打包阶段炸，而不是等到汇总时才报错。
if [ "$found" -ne 2 ]; then
    echo "::error::expected 2 linux binaries (x86_64 + aarch64), got $found"
    exit 1
fi

ls -lh dist
