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

version="${VERSION:-${GITHUB_REF_NAME:?VERSION or GITHUB_REF_NAME is required}}"
version="${version#v}"
mkdir -p dist

# nfpm 接受 GOARCH 风格的架构名（amd64 / arm64），会自己翻译成
# deb 的 amd64/arm64 和 rpm 的 x86_64/aarch64。
declare -A arch_of=([x86_64]=amd64 [aarch64]=arm64)

stage="$root/dist/.stage"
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
        NFPM_ARCH="$arch" NFPM_VERSION="$version" \
            nfpm package --config .github/packaging/linux/nfpm.yaml \
            --packager "$packager" --target "$target"
    done
done

rm -rf "$stage"

if [ "$found" -eq 0 ]; then
    echo "::error::no linux binaries found in binaries/"
    exit 1
fi

ls -lh dist
