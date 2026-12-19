#!/usr/bin/env bash
# 发布完成后，用客户端真正会访问的地址再验一遍 latest.json 和它指向的每个资产
# （含 SHA-256）。这一步能尽早发现资产命名漂移、上传截断和 notes_url 失效。
#
# 用法：verify-release.sh <tag> <owner/repo> [version]
#
# version 默认从 tag 去 v 推导；Nightly 的 tag 是固定的 `nightly`，
# 需要显式传入清单里的版本号。
#
# 环境变量：
#   IS_LATEST   true 时额外验证 /releases/latest/download/latest.json 这个别名。
#               由 create-release.sh 输出；非最新 tag 上不该验证别名，
#               否则永远对不上（别名指向的是最新的那个版本）。
set -euo pipefail

tag="${1:?usage: verify-release.sh <tag> <owner/repo> [version]}"
repo="${2:?usage: verify-release.sh <tag> <owner/repo> [version]}"
version="${3:-${tag#v}}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

# 先验和这个 tag 严格绑定的地址，它只可能是本次发布的产物。
tag_url="https://github.com/$repo/releases/download/$tag/latest.json"
alias_url="https://github.com/$repo/releases/latest/download/latest.json"

verify() {
    local url="$1" label="$2" attempt

    # Release 资产刚创建时，CDN 上的 latest.json 可能短暂还是旧版本或 404。
    # 等待阶段只拉清单（几 KB），不要把整包下载重试十遍。
    for attempt in $(seq 1 40); do
        if python3 "$root/.github/packaging/verify/verify-manifest.py" \
            --manifest-only --tag "$tag" --repo "$repo" "$url" "$version"; then
            break
        fi
        echo "$label not ready (attempt ${attempt}/40), retrying…" >&2
        if [ "$attempt" -eq 40 ]; then
            return 1
        fi
        sleep 5
    done

    # 清单已就位，再核对资产字节。--clobber 重传同名资产后，CDN 可能还在发旧字节，
    # 所以这里允许少量重试，而不是让一次传播抖动把 60 分钟的构建判红。
    local digest_attempt
    for digest_attempt in 1 2 3; do
        if python3 "$root/.github/packaging/verify/verify-manifest.py" \
            --tag "$tag" --repo "$repo" "$url" "$version"; then
            return 0
        fi
        echo "asset digests not ready (attempt ${digest_attempt}/3), retrying…" >&2
        sleep 10
    done
    echo "::error::asset digests do not match the manifest at $url" >&2
    return 1
}

if ! verify "$tag_url" "manifest for $tag"; then
    echo "::error::$tag_url did not publish a matching manifest" >&2
    exit 1
fi

if [ "${IS_LATEST:-false}" = "true" ]; then
    if ! verify "$alias_url" "latest alias"; then
        echo "::error::/releases/latest/ does not point at $tag" >&2
        exit 1
    fi
else
    echo "skipping /releases/latest/ check: $tag is not the newest release" >&2
fi
