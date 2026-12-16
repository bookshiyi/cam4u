#!/usr/bin/env bash
# 校验发布 tag 的契约。全部通过时把版本号写到 stdout，日志一律走 stderr，
# 这样调用方可以直接 `version="$(verify-tag.sh v0.2.4)"`。
#
# 用法：verify-tag.sh <tag>
#
# 检查项：
#   1. tag 形态是 vX.Y.Z（它会进下载 URL、文件名和 sed 表达式，必须可预测）
#   2. tag 去掉 v 后与 Cargo.toml 的 version 一致
#   3. tag 指向的提交已经在 main 或 release/* 上（不允许从旁支发版）
set -euo pipefail

tag="${1:?usage: verify-tag.sh <tag>}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

log() { echo "$*" >&2; }

if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    log "::error::unsupported tag '$tag' (expected vX.Y.Z)"
    exit 1
fi
version="${tag#v}"

# 用 sed 的 q 而不是 `| head -n1`：后者在匹配行很大时会让 sed 收到 SIGPIPE，
# 配合 pipefail 会把一次成功的解析判成失败。
cargo_version="$(sed -n '/^version = "/{s/^version = "\(.*\)"/\1/p;q;}' "$root/Cargo.toml")"
if [ "$cargo_version" != "$version" ]; then
    log "::error::Cargo.toml version ($cargo_version) does not match tag ($tag)"
    exit 1
fi

# 来源分支校验依赖完整历史；checkout 必须用 fetch-depth: 0。
sha="$(git -C "$root" rev-parse --verify --quiet "${tag}^{commit}")" || {
    log "::error::tag '$tag' does not resolve to a commit (fetch tags first)"
    exit 1
}
if ! git -C "$root" rev-parse --verify --quiet refs/remotes/origin/main >/dev/null; then
    log "::error::missing origin/main; check out with fetch-depth: 0"
    exit 1
fi

on_protected_branch=0
while IFS= read -r ref; do
    if git -C "$root" merge-base --is-ancestor "$sha" "$ref"; then
        log "tag '$tag' is on ${ref#refs/remotes/origin/}"
        on_protected_branch=1
        break
    fi
done < <(git -C "$root" for-each-ref --format='%(refname)' \
    refs/remotes/origin/main 'refs/remotes/origin/release/*')

if [ "$on_protected_branch" -ne 1 ]; then
    log "::error::tag '$tag' is not on main or release/*; publish a merged commit"
    exit 1
fi

echo "$version"
