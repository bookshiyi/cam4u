#!/usr/bin/env bash
# 创建或修补 GitHub Release，并把 dist/ 里的资产传上去。
#
# 用法：create-release.sh <tag> <dist-dir> <owner/repo>
#
# 幂等：同一个 tag 重跑时走 upload --clobber，而不是在"Release 已存在"上失败。
# 发布事故的重跑是常态，不能因为第一次成功创建了 Release 就永远修不了。
#
# 输出：若设置了 GITHUB_OUTPUT，写入 is_latest=true|false，
# 供后面的线上回验决定要不要额外验证 /releases/latest/ 别名。
set -euo pipefail

tag="${1:?usage: create-release.sh <tag> <dist-dir> <owner/repo>}"
dist="${2:?usage: create-release.sh <tag> <dist-dir> <owner/repo>}"
repo="${3:?usage: create-release.sh <tag> <dist-dir> <owner/repo>}"
root="$(cd "$(dirname "$0")/../../.." && pwd)"

# gh 的所有调用都指向同一个仓库，和第 3 个参数保持一致（否则以 checkout 的
# origin 为准，两者不一致时会静默操作错仓库）。
export GH_REPO="$repo"

die() { echo "::error::$*" >&2; exit 1; }

shopt -s nullglob
files=("$dist"/*)
if [ "${#files[@]}" -eq 0 ]; then
    die "no release assets in $dist"
fi

# 是否把 latest 指针指向这个 tag。新 tag 在创建之前还不在 gh 的列表里，
# 所以不能只问"列表里的最高版本是不是它"。
is_latest="$(bash "$root/.github/packaging/verify/is-latest.sh" "$tag" "$repo")"

# 显式传 true/false：不传时 gh 会按"最近创建"自动把新 Release 设成 latest，
# 于是修补旧 tag 时会把 /releases/latest 倒退回去。
if [ "$is_latest" = true ]; then
    marker=(--latest=true)
else
    marker=(--latest=false)
fi

token="${GH_TOKEN:?GH_TOKEN is required}"
if ! code="$(curl -sS --max-time 30 --retry 3 --retry-all-errors -o /dev/null \
    -w '%{http_code}' \
    -H "Authorization: Bearer $token" \
    -H 'Accept: application/vnd.github+json' \
    "https://api.github.com/repos/$repo/releases/tags/$tag")"; then
    die "network error while querying release $tag"
fi

publish_existing() {
    # gh 的 --clobber 是"先删后传"，而且是 5 路并发。中途失败会留下"资产被删了
    # 但没补回来"的状态，所以这里只传真正需要更新的资产；清单放到最后单独传，
    # 保证它不会指向还没到位的资产。
    local -A remote=()
    local name remote_digest file local_digest
    while IFS=$'\t' read -r name remote_digest; do
        [ -n "$name" ] && remote["$name"]="$remote_digest"
    done < <(gh release view "$tag" --json assets \
        --jq '.assets[] | [.name, (.digest // "")] | @tsv' 2>/dev/null || true)

    local changed=()
    for file in "${files[@]}"; do
        name="$(basename "$file")"
        [ "$name" = "latest.json" ] && continue
        local_digest="sha256:$(sha256sum "$file" | cut -d' ' -f1)"
        # API 不返回 digest 时 remote 为空，等于全部重传（和以前行为一致）。
        if [ "${remote[$name]:-}" != "$local_digest" ]; then
            changed+=("$file")
        fi
    done

    if [ "${#changed[@]}" -gt 0 ]; then
        echo "uploading ${#changed[@]} changed asset(s)" >&2
        gh release upload "$tag" "${changed[@]}" --clobber
    else
        echo "all assets already match; nothing to upload" >&2
    fi

    gh release upload "$tag" "$dist/latest.json" --clobber
    # --draft=false 是这里的关键，也是唯一需要它的地方（见下面的 404 分支）。
    gh release edit "$tag" --title "$tag" --draft=false ${marker[@]+"${marker[@]}"}
}

case "$code" in
    200)
        echo "release $tag already exists; re-uploading assets" >&2
        publish_existing
        ;;
    404)
        # /releases/tags 只返回**已发布**的 release：draft 同样是 404。
        # 而 gh release create 带资产时是"先建 draft、传完再发布"，中途失败
        # 就会留下 draft；此时直接 create 会以 already_exists 失败，
        # 该 tag 就永远发不出去了。所以先确认列表里有没有 draft。
        # 用 release 列表而不是 `releases?per_page=100`：前者支持大 limit，
        # 不会在仓库有超过 100 个 Release 后漏掉旧 draft。
        draft="$(gh release list --limit 1000 --json tagName,isDraft \
            --jq "[.[] | select(.tagName == \"$tag\")] | first | .isDraft // empty")" \
            || die "cannot list releases while looking for a draft of $tag"

        if [ "$draft" = "true" ]; then
            echo "release $tag exists as a draft; uploading assets and publishing it" >&2
            publish_existing
        else
            # latest.json 必须最后上传：客户端只读这个 manifest，提前上传会让
            # 它短暂指向尚未上传完的归档。先建 draft、传归档、再传 manifest，
            # 最后一次性发布，和上面“修补已有 release”的顺序保持一致。
            assets=()
            for file in "${files[@]}"; do
                [ "$(basename "$file")" = "latest.json" ] || assets+=("$file")
            done
            # 说明完全交给 GitHub 生成（What's Changed / New Contributors /
            # Full Changelog），不手写任何正文。
            gh release create "$tag" ${assets[@]+"${assets[@]}"} \
                --draft \
                --title "$tag" \
                --generate-notes \
                --verify-tag
            gh release upload "$tag" "$dist/latest.json" --clobber
            gh release edit "$tag" --title "$tag" --draft=false ${marker[@]+"${marker[@]}"}
        fi
        ;;
    *)
        die "cannot query release $tag (HTTP $code)"
        ;;
esac

echo "is_latest=$is_latest" >> "${GITHUB_OUTPUT:-/dev/null}"
# Release 已经发布成功，这里查 URL 只是为了日志；查询抖动不该让发布判红。
gh release view "$tag" --json url --jq .url >&2 || true
