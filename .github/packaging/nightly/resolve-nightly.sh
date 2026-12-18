#!/usr/bin/env bash
# 判定今天是否需要构建 Nightly，并算出本次构建的版本号。
#
# 用法：resolve-nightly.sh <force true|false>
#
# 规则：main 的 HEAD 与上一次成功的 Nightly（记录在 `nightly` Release 的
# body 里）不同才构建。这样既不会每天重复编译同一份代码，也能在失败后
# 的下一次调度自动重试。手动触发时可以把 force 设为 true 强制重编。
#
# 输出写入 GITHUB_OUTPUT：build / version / sha。
set -euo pipefail

force="${1:-false}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

die() { echo "::error::$*" >&2; exit 1; }
log() { echo "$*" >&2; }

# shellcheck source=marker.sh
. "$(dirname "$0")/marker.sh"

# Nightly 只允许从 main 构建：手动 workflow_dispatch 选错分支时直接拒绝，
# 避免把实验分支的代码发布成全体 nightly 用户都能收到的更新。
if [ "${GITHUB_REF:-}" != "refs/heads/main" ]; then
    die "nightly must run from refs/heads/main (got '${GITHUB_REF:-unset}')"
fi

sha="$(git -C "$root" rev-parse HEAD)"
base="$(sed -n '/^version = "/{s/^version = "\(.*\)"/\1/p;q;}' "$root/Cargo.toml")"
if [[ ! "$base" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    die "Cargo.toml version '$base' is not a plain X.Y.Z version"
fi

date="$(date -u +%Y%m%d)"
run="${GITHUB_RUN_ID:?GITHUB_RUN_ID is required}"
# semver 预发布标识：所有段都是数字，可以按数值比较。
# run id 全局递增，不会因为 workflow 改名/重建而从 1 重新计数。
version="${base}-nightly.${date}.${run}"

repo="${GH_REPO:?GH_REPO is required}"
token="${GH_TOKEN:?GH_TOKEN is required}"
last=""
body_file="$(mktemp)"
trap 'rm -f "$body_file"' EXIT

# 区分 404（还没发布过）与其他错误（限流/权限/网络）：后者直接失败，
# 不要静默变成一次全量重建。
if ! code="$(curl -sS --max-time 30 --retry 3 --retry-all-errors \
    -o "$body_file" -w '%{http_code}' \
    -H "Authorization: Bearer $token" \
    -H 'Accept: application/vnd.github+json' \
    "https://api.github.com/repos/$repo/releases/tags/nightly")"; then
    die "network error while querying the nightly release"
fi
case "$code" in
    200)
        body="$(jq -r '.body // ""' "$body_file")" \
            || die "cannot parse the nightly release body"
        # 标记只由 mark-nightly.sh 在清单回验成功后写入；取最后一个，
        # 防止历史 body 里残留多个标记时误判。
        last="$(printf '%s\n' "$body" | nightly_marker_read)"
        ;;
    404)
        log "no previous nightly release found"
        ;;
    *)
        die "cannot query the nightly release (HTTP $code)"
        ;;
esac

build=true
if [ "$force" != "true" ] && [ -n "$last" ] && [ "$last" = "$sha" ]; then
    build=false
fi

{
    echo "build=$build"
    echo "version=$version"
    echo "sha=$sha"
} >> "${GITHUB_OUTPUT:-/dev/stdout}"

log "nightly gate: build=$build version=$version sha=$sha"
if [ -n "$last" ]; then
    log "last successful nightly commit: $last"
else
    log "no previous nightly build found"
fi

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    {
        echo "### Nightly gate"
        echo ""
        echo "- build: \`$build\`"
        echo "- version: \`$version\`"
        echo "- commit: \`$sha\`"
        echo "- last successful commit: \`${last:-none}\`"
    } >> "$GITHUB_STEP_SUMMARY"
fi
