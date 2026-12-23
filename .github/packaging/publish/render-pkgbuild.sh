#!/usr/bin/env bash
# 从已发布的 Release 资产生成 AUR 的 PKGBUILD。
#
# 用法：render-pkgbuild.sh <channel> <tag> <outdir> <owner/repo> [version]
#
#   channel  stable | nightly
#   tag      stable 用 vX.Y.Z；nightly 固定为 nightly
#   version  nightly 版本号（X.Y.Z-nightly.YYYYMMDD.RUN）。可省略，省略时从
#            已发布的 nightly/latest.json 读取；显式传入时会校验与清单一致，
#            避免重跑旧 run 把 AUR 回退到旧版本。
#
# stdout 是给 workflow 写入 $GITHUB_OUTPUT 的数据（pkgname / version /
# commit_message / sha256），日志一律走 stderr。
#
# cam4u-bin / cam4u-nightly-bin 都直接安装 Release 里的预编译归档，所以归档布局
# 是 AUR 包的硬契约，这里逐项校验，避免布局变动后在用户机器上才报 install: cannot stat。
# Nightly 的 source 指向固定滚动 tag `nightly`（资产每天覆盖），PKGBUILD 只能用
# SKIP 校验和；这里仍会把下载到的归档与 latest.json 记录的 SHA-256 对比，确保本次
# 渲染用的是同一份构建。刚发布结束时 CDN 可能短暂返回旧清单或旧归档，所以 Nightly
# 的版本/摘要比对带有限重试。
set -euo pipefail

root="$(cd "$(dirname "$0")/../../.." && pwd)"
# 按仓库根解析相对参数，和其他环节脚本保持一致。
cd "$root"
usage='usage: render-pkgbuild.sh <channel> <tag> <outdir> <owner/repo> [version]'
channel="${1:?$usage}"
tag="${2:?$usage}"
out_dir="${3:?$usage}"
repo="${4:?$usage}"
expected_version="${5:-}"
mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"

log() { echo "$*" >&2; }
die() { echo "::error::$*" >&2; exit 1; }

if [[ ! "$repo" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$ ]]; then
    die "unsupported repository '$repo' (expected owner/repo)"
fi
repo_owner="${repo%%/*}"
repo_name="${repo#*/}"
if [[ "$repo_owner" =~ ^\.+$ || "$repo_name" =~ ^\.+$ ]]; then
    die "unsupported repository '$repo' (owner and repo must not be all dots)"
fi

asset="cam4u-x86_64-unknown-linux-gnu.tar.gz"
base_url="https://github.com/${repo}/releases/download"
curl_opts=(--connect-timeout 15 --max-time 120 --retry 8 --retry-all-errors --retry-delay 5)

case "$channel" in
    stable)
        # workflow_dispatch 会绕过 verify 环节，所以 tag 在这里再校验一次：
        # 它同时进下载 URL 和 sed 表达式，必须是可预测的 vX.Y.Z。
        if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
            die "unsupported stable tag '$tag' (expected vX.Y.Z)"
        fi
        version="${tag#v}"
        if [ -n "$expected_version" ] && [ "$expected_version" != "$version" ]; then
            die "version '$expected_version' does not match tag '$tag'"
        fi
        pkgver="$version"
        pkgname="cam4u-bin"
        template="$root/.github/packaging/templates/aur/PKGBUILD"
        source_url="${base_url}/${tag}/${asset}"
        ;;
    nightly)
        if [ "$tag" != "nightly" ]; then
            die "nightly channel requires tag 'nightly' (got '$tag')"
        fi
        if [ -n "$expected_version" ] &&
            [[ ! "$expected_version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.[0-9]+$ ]]; then
            die "invalid nightly version '$expected_version' (expected X.Y.Z-nightly.YYYYMMDD.RUN)"
        fi
        pkgname="cam4u-nightly-bin"
        template="$root/.github/packaging/templates/aur/PKGBUILD-nightly"
        source_url="${base_url}/nightly/${asset}"
        ;;
    *)
        die "unsupported channel '$channel' (expected stable or nightly)"
        ;;
esac

[ -f "$template" ] || die "missing PKGBUILD template: ${template#"$root"/}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

manifest="$work/latest.json"
tarball="$work/cam4u-linux.tar.gz"
manifest_digest=""
sum=""

if [ "$channel" = "nightly" ]; then
    last_error=""
    ready=0
    for attempt in $(seq 1 12); do
        rm -f "$manifest" "$tarball"
        if ! curl -fsSL "${curl_opts[@]}" \
            -o "$manifest" "${base_url}/nightly/latest.json"; then
            last_error="cannot download nightly/latest.json"
        else
            version="$(python3 -c \
                'import json, sys; print(json.load(open(sys.argv[1]))["releases"][0]["version"])' \
                "$manifest")" || version=""
            if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.[0-9]{8}\.[0-9]+$ ]]; then
                last_error="invalid nightly version '${version:-<missing>}' in latest.json"
            elif [ -n "$expected_version" ] && [ "$version" != "$expected_version" ]; then
                last_error="nightly/latest.json version $version does not match expected $expected_version"
            else
                manifest_digest="$(python3 -c \
                    'import json, sys; m = json.load(open(sys.argv[1])); print(next((a.get("digest", "") for a in m["releases"][0]["assets"] if a.get("name") == sys.argv[2]), ""))' \
                    "$manifest" "$asset")" || manifest_digest=""
                if [[ ! "$manifest_digest" =~ ^sha256:[0-9a-f]{64}$ ]]; then
                    last_error="nightly/latest.json has no valid sha256 digest for $asset"
                elif ! curl -fsSL "${curl_opts[@]}" \
                    -o "$tarball" "$source_url"; then
                    last_error="cannot download $asset"
                else
                    sum="$(sha256sum "$tarball" | cut -d' ' -f1)"
                    if [ "$manifest_digest" != "sha256:${sum}" ]; then
                        last_error="downloaded nightly $asset digest ${sum} does not match latest.json ${manifest_digest}"
                    else
                        ready=1
                    fi
                fi
            fi
        fi

        if [ "$ready" -eq 1 ]; then
            break
        fi
        if [ "$attempt" -lt 12 ]; then
            log "nightly release not ready (attempt $attempt/12: $last_error); retrying in 5s"
            sleep 5
        fi
    done
    if [ "$ready" -ne 1 ]; then
        die "$last_error"
    fi

    # pkgver 不允许连字符；只把预发布分隔符换成点，其余版本信息保持不变。
    pkgver="${version/-nightly./.nightly.}"
    if [[ ! "$pkgver" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.nightly\.[0-9]{8}\.[0-9]+$ ]]; then
        die "cannot derive valid pkgver from nightly version '$version'"
    fi
else
    if ! curl -fsSL "${curl_opts[@]}" -o "$tarball" "$source_url"; then
        die "cannot download $source_url"
    fi
    sum="$(sha256sum "$tarball" | cut -d' ' -f1)"
fi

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

sed -e "s/@PKGVER@/${pkgver}/" -e "s/@SHA256@/${sum}/" \
    -e "s|@REPO@|${repo}|g" \
    "$template" > "$out_dir/PKGBUILD"

if grep -qE '@PKGVER@|@SHA256@|@REPO@' "$out_dir/PKGBUILD"; then
    die "PKGBUILD placeholders were not replaced"
fi
# 显式断言替换结果，而不是靠日志输出来"看起来对"。
grep -qxF "pkgname=${pkgname}" "$out_dir/PKGBUILD" \
    || die "pkgname was not set to ${pkgname}"
grep -qxF "pkgver=${pkgver}" "$out_dir/PKGBUILD" \
    || die "pkgver was not set to ${pkgver}"
if [ "$channel" = "nightly" ]; then
    grep -qxF "sha256sums=('SKIP')" "$out_dir/PKGBUILD" \
        || die "nightly PKGBUILD must use SKIP checksums for the rolling source"
    expected_source='source=("$_pkgname-$pkgver-x86_64.tar.gz::$url/releases/download/nightly/cam4u-x86_64-unknown-linux-gnu.tar.gz")'
else
    grep -qxF "sha256sums=('${sum}')" "$out_dir/PKGBUILD" \
        || die "sha256sums was not set to ${sum}"
    expected_source='source=("$_pkgname-$pkgver-x86_64.tar.gz::$url/releases/download/v$pkgver/cam4u-x86_64-unknown-linux-gnu.tar.gz")'
fi
grep -qxF "$expected_source" "$out_dir/PKGBUILD" \
    || die "source line does not match the $channel archive URL"
# PKGBUILD 本身就是 shell 脚本，渲染坏了在这里就该失败。
bash -n "$out_dir/PKGBUILD" || die "rendered PKGBUILD has syntax errors"

log "rendered $out_dir/PKGBUILD for $channel $version ($pkgname)"

if [ "$channel" = "nightly" ]; then
    commit_message="Update to nightly ${version}"
else
    commit_message="Update to ${tag}"
fi
printf 'pkgname=%s\n' "$pkgname"
printf 'version=%s\n' "$version"
printf 'commit_message=%s\n' "$commit_message"
printf 'sha256=%s\n' "$sum"
