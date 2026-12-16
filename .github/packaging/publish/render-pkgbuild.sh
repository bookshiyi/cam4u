#!/usr/bin/env bash
# 从已发布的 Release 资产生成 AUR cam4u-bin 的 PKGBUILD。
#
# 用法：render-pkgbuild.sh <tag> <outdir> <owner/repo>
#
# cam4u-bin 直接安装 Release 里的预编译归档，所以校验和取自最终资产，
# 而不是重新构建。归档布局是 AUR 包的硬契约，这里逐项校验，避免布局变动后
# 在用户机器上才报 install: cannot stat。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，和其他环节脚本保持一致。
cd "$root"
tag="${1:?usage: render-pkgbuild.sh <tag> <outdir> <owner/repo>}"
out_dir="${2:?usage: render-pkgbuild.sh <tag> <outdir> <owner/repo>}"
repo="${3:?usage: render-pkgbuild.sh <tag> <outdir> <owner/repo>}"
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

log() { echo "$*" >&2; }
die() { echo "::error::$*" >&2; exit 1; }

# workflow_dispatch 会绕过 verify 环节，所以 tag 在这里再校验一次：
# 它同时进下载 URL 和 sed 表达式，必须是可预测的 vX.Y.Z。
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    die "unsupported tag '$tag' (expected vX.Y.Z)"
fi
version="${tag#v}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

url="https://github.com/${repo}/releases/download/${tag}/cam4u-x86_64-unknown-linux-gnu.tar.gz"
tarball="$work/cam4u-linux.tar.gz"

# Release 资产刚创建时可能短暂 404/503，和 verify-release.sh 一样重试。
curl -fsSL --retry 8 --retry-all-errors --retry-delay 5 -o "$tarball" "$url"
sum="$(sha256sum "$tarball" | cut -d' ' -f1)"

# 先把清单落到文件再匹配：`tar | grep -q` 会在命中后提前退出，
# tar 收到 SIGPIPE，配合 pipefail 会把"校验通过"判成失败。
tar -tzf "$tarball" > "$work/members.txt"
for member in ./cam4u ./LICENSE \
              ./share/applications/cam4u.desktop \
              ./share/icons/hicolor/scalable/apps/cam4u.svg \
              ./share/icons/hicolor/256x256/apps/cam4u.png; do
    grep -qxF "$member" "$work/members.txt" \
        || die "$member missing from the release tarball"
done

# 归档里的二进制必须可执行：它也是自更新下载的那一份。
tar -tvzf "$tarball" > "$work/members-verbose.txt"
awk '$NF == "./cam4u" && $1 ~ /^-rwx/ { ok = 1 } END { exit ok ? 0 : 1 }' \
    "$work/members-verbose.txt" \
    || die "cam4u in the release tarball is not executable"

sed -e "s/@PKGVER@/${version}/" -e "s/@SHA256@/${sum}/" \
    -e "s|@REPO@|${repo}|g" \
    "$root/.github/packaging/templates/aur/PKGBUILD" > "$out_dir/PKGBUILD"

if grep -qE '@PKGVER@|@SHA256@|@REPO@' "$out_dir/PKGBUILD"; then
    die "PKGBUILD placeholders were not replaced"
fi
# 显式断言替换结果，而不是靠日志输出来"看起来对"。
grep -qxF "pkgver=${version}" "$out_dir/PKGBUILD" \
    || die "pkgver was not set to ${version}"
grep -qxF "sha256sums=('${sum}')" "$out_dir/PKGBUILD" \
    || die "sha256sums was not set to ${sum}"
# PKGBUILD 本身就是 shell 脚本，渲染坏了在这里就该失败。
bash -n "$out_dir/PKGBUILD" || die "rendered PKGBUILD has syntax errors"

log "rendered $out_dir/PKGBUILD for $tag"
