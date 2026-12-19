#!/usr/bin/env bash
# 判定目标 tag 当前的发布状态，结果写到 stdout（日志走 stderr）：
#
#   new       Release 还不存在，正常发布
#   repair    Release 存在但缺资产、内容/摘要不符、latest.json 不对或仍是 draft，走修复路径
#   complete  Release 存在、资产齐全、latest.json 与线上字节一致，整套发布可以跳过
#
# 用法：verify-release-state.sh <tag> <version> <owner/repo>
#
# 需要 GH_TOKEN。
#
# 注意：这个环节用只读 token，看不到 draft（GitHub 只对有 push 权限的身份返回
# draft）。所以残留 draft 在这里通常会被判成 new，会重建一次；真正的自愈由
# create-release.sh 在写权限下完成（它在 404 分支里会去列表找 draft 并发布它）。
set -euo pipefail

tag="${1:?usage: verify-release-state.sh <tag> <version> <owner/repo>}"
version="${2:?usage: verify-release-state.sh <tag> <version> <owner/repo>}"
repo="${3:?usage: verify-release-state.sh <tag> <version> <owner/repo>}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

# gh 的所有调用都指向同一个仓库，和第 3 个参数保持一致。
export GH_REPO="$repo"

log() { echo "$*" >&2; }
die() { echo "::error::$*" >&2; exit 1; }

api="https://api.github.com/repos/$repo"
token="${GH_TOKEN:?GH_TOKEN is required}"

# 用 HTTP 状态码判断"不存在"，而不是匹配 gh 的错误文本：
# 404 才是真的没有；401/403/5xx 是查询失败，必须报错，
# 否则会白跑一遍六平台构建，最后在创建 Release 时才炸。
if ! code="$(curl -sS --max-time 30 --retry 3 --retry-all-errors -o /dev/null \
    -w '%{http_code}' \
    -H "Authorization: Bearer $token" \
    -H 'Accept: application/vnd.github+json' \
    "$api/releases/tags/$tag")"; then
    die "network error while querying release $tag"
fi

case "$code" in
    200) ;;
    404)
        # 按 tag 查不到 draft，得去列表里找：停在 draft 的 Release 公开地址永远 404。
        # 查询失败必须报错，不能当成"没有 draft"——否则 create-release 会撞上
        # already_exists，这个 tag 就永久发不出去了。
        draft="$(gh release list --limit 1000 --json tagName,isDraft \
            --jq "[.[] | select(.tagName == \"$tag\")] | first | .isDraft // empty")" \
            || die "cannot list releases while looking for a draft of $tag"
        if [ "$draft" = "true" ]; then
            log "release $tag exists but is still a draft"
            echo repair
        else
            log "release $tag does not exist yet"
            echo new
        fi
        exit 0
        ;;
    *)
        die "cannot query release $tag (HTTP $code)"
        ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

assets_json="$work/assets.json"
gh release view "$tag" --json assets > "$assets_json" 2>/dev/null \
    || die "cannot list assets of release $tag"

# latest.json 由 publish 环节生成，不在 targets.json 的期望集合里，
# 但它必须存在、而且内容要和这次 tag 对得上。
if ! jq -e '.assets[] | select(.name == "latest.json")' "$assets_json" >/dev/null; then
    log "release $tag has no latest.json yet"
    echo repair
    exit 0
fi

gh release download "$tag" -p latest.json -D "$work" >/dev/null 2>&1 \
    || { log "cannot download latest.json from $tag"; echo repair; exit 0; }

python3 "$root/.github/packaging/verify/expected-assets.py" \
    --archives-only list "$version" > "$work/expected-archives.txt"

# 校验清单内容、期望归档集合，并在 API 提供摘要时比对线上资产的 sha256。
# 退出码 2 = 这个 API/gh 版本没返回 digest，退回只比名字。
manifest_rc=0
python3 - "$work/latest.json" "$assets_json" "$work/expected-archives.txt" \
    "$version" "$tag" "$repo" <<'PY' || manifest_rc=$?
import json
import re
import sys

manifest_path, assets_path, expected_path, version, tag, repo = sys.argv[1:7]
release = json.load(open(manifest_path))["releases"][0]

if release["version"] != version:
    print(f"manifest version {release['version']} != {version}", file=sys.stderr)
    sys.exit(1)

notes = release.get("notes_url")
expected_notes = f"https://github.com/{repo}/releases/tag/{tag}"
if not isinstance(notes, str) or notes != expected_notes:
    print(f"notes_url must equal {expected_notes}: {notes!r}", file=sys.stderr)
    sys.exit(1)

expected = {
    line
    for line in open(expected_path, encoding="utf-8").read().splitlines()
    if line
}
entries = release.get("assets") or []
if not isinstance(entries, list) or not entries:
    print("manifest has no asset entries", file=sys.stderr)
    sys.exit(1)
manifest_names = set()
for entry in entries:
    if not isinstance(entry, dict):
        print(f"invalid manifest asset entry: {entry!r}", file=sys.stderr)
        sys.exit(1)
    name = entry.get("name")
    digest = entry.get("digest")
    url = entry.get("url")
    if not isinstance(name, str) or not name or name in manifest_names:
        print(f"invalid or duplicate manifest asset: {name!r}", file=sys.stderr)
        sys.exit(1)
    if "/" in name or "\\" in name:
        print(f"asset name must be a file name: {name!r}", file=sys.stderr)
        sys.exit(1)
    manifest_names.add(name)
    if not isinstance(digest, str) or not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        print(f"asset {name} lacks a sha256 hex digest: {digest!r}", file=sys.stderr)
        sys.exit(1)
    expected_url = f"https://github.com/{repo}/releases/download/{tag}/{name}"
    if url != expected_url:
        print(
            f"asset {name} URL must equal {expected_url}: {url!r}",
            file=sys.stderr,
        )
        sys.exit(1)

missing_in_manifest = sorted(expected - manifest_names)
extra_in_manifest = sorted(manifest_names - expected)
if missing_in_manifest or extra_in_manifest:
    print(
        "manifest asset set drifted from targets.json: "
        f"missing={missing_in_manifest} extra={extra_in_manifest}",
        file=sys.stderr,
    )
    sys.exit(1)

assets = json.load(open(assets_path))["assets"]
by_name = {asset["name"]: (asset.get("digest") or "") for asset in assets}

# 先看清单里列的资产是否都在线上；缺了就是 repair，与 digest 是否可读无关。
missing = [entry["name"] for entry in entries if entry["name"] not in by_name]
if missing:
    for name in missing:
        print(f"missing published asset: {name}", file=sys.stderr)
    sys.exit(1)

# 这个 API/gh 版本没返回任何 digest 时才退回只比名字。
if not any(by_name[entry["name"]] for entry in entries):
    sys.exit(2)

for entry in entries:
    name = entry["name"]
    if by_name[name] != entry["digest"]:
        print(
            f"digest mismatch for {name}: {by_name[name]!r} != {entry['digest']!r}",
            file=sys.stderr,
        )
        sys.exit(1)
PY

case "$manifest_rc" in
    0) ;;
    2) log "release API exposed no digests; comparing asset names only" ;;
    *)
        log "latest.json does not match the published release of $tag"
        echo repair
        exit 0
        ;;
esac

# 安装包（deb/rpm/AppImage 等）不在 latest.json 里，单独按 targets.json 的期望集合比对。
actual="$(jq -r '.assets[].name' "$assets_json" | grep -vx 'latest.json' | sort -u || true)"
want="$(python3 "$root/.github/packaging/verify/expected-assets.py" list "$version" | sort -u)"

# 用"期望集合是否被实际集合覆盖"而不是完全相等：create-release.sh 只会上传/覆盖，
# 不会删除多余资产，一旦历史上留下过改名或已下线架构的资产，完全相等会让状态
# 永远停在 repair，每次重跑都白烧一遍构建。
missing="$(comm -23 <(printf '%s\n' "$want") <(printf '%s\n' "$actual"))"
if [ -z "$missing" ]; then
    log "release $tag already has every expected asset"
    echo complete
else
    log "release $tag is missing assets; will repair"
    printf '%s\n' "$missing" >&2
    echo repair
fi
