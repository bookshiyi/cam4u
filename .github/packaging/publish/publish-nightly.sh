#!/usr/bin/env bash
# 创建或更新固定的 `nightly` 预发布 Release。
#
# 用法：publish-nightly.sh <tag> <dist-dir> <owner/repo> <version> <sha>
#
# `nightly` 是一个滚动 tag：资产每天被覆盖，下载地址保持稳定。
# body 里的 `<!-- nightly-commit: ... -->` 由 mark-nightly.sh 在清单回验
# 成功后写入，下一次 gate 只把带标记的提交视为“已成功构建”。
set -euo pipefail

usage="usage: publish-nightly.sh <tag> <dist-dir> <owner/repo> <version> <sha>"
tag="${1:?$usage}"
dist="${2:?$usage}"
repo="${3:?$usage}"
version="${4:?$usage}"
sha="${5:?$usage}"

# gh 的所有调用都指向同一个仓库，和参数保持一致。
export GH_REPO="$repo"

die() { echo "::error::$*" >&2; exit 1; }

# shellcheck source=../nightly/marker.sh
. "$(dirname "$0")/../nightly/marker.sh"

# 日期是版本号的一部分，不再作为单独输入传递，避免两处不一致。
if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+-nightly\.([0-9]{8})\.[0-9]+$ ]]; then
    die "invalid nightly version: $version (expected X.Y.Z-nightly.YYYYMMDD.RUN)"
fi
date="${BASH_REMATCH[1]}"

shopt -s nullglob
files=("$dist"/*)
if [ "${#files[@]}" -eq 0 ]; then
    die "no nightly assets in $dist"
fi
[ -f "$dist/latest.json" ] || die "missing update manifest in $dist"

# 资产先传，latest.json 最后传：客户端只读这个清单，提前上传会让它短暂
# 指向尚未传完的归档。这里和正式发布保持同样的顺序。
assets=()
for file in "${files[@]}"; do
    [ "$(basename "$file")" = "latest.json" ] || assets+=("$file")
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
notes="$work/notes.md"
placeholder="$work/placeholder.md"

cat > "$notes" <<EOF
main 分支的每日构建（${date}）。

- 版本：\`${version}\`
- 提交：\`${sha}\`

该 Release 每天滚动更新，资产会被下一次构建覆盖。Nightly 可能不稳定，适合想提前体验新功能的用户。
EOF

# 先用占位说明创建 draft：构建标记必须等上传和线上回验都成功后才出现，
# 否则失败的下一次调度会误判“这个提交已经构建过”而跳过。
printf 'Nightly build in progress for %s.\n' "$sha" > "$placeholder"

token="${GH_TOKEN:?GH_TOKEN is required}"
if ! code="$(curl -sS --max-time 30 --retry 3 --retry-all-errors -o /dev/null \
    -w '%{http_code}' \
    -H "Authorization: Bearer $token" \
    -H 'Accept: application/vnd.github+json' \
    "https://api.github.com/repos/$repo/releases/tags/$tag")"; then
    die "network error while querying release $tag"
fi

case "$code" in
    200)
        # 一次拿到 body 和资产列表：body 用于旧 run 保护，assets 用于判断
        # 当前是否已有 latest.json（缺 manifest 的坏状态允许修复发布）。
        gh release view "$tag" --json body,assets > "$work/release.json" \
            || die "cannot read release $tag"

        # 有人可能重跑旧 run；如果当前 nightly 已经建在更新的提交上，
        # 不能用旧产物覆盖它。compare 的 base...head 为 ahead 表示
        # 当前 marker（head）比本次 sha（base）更新。
        last="$(jq -r '.body // ""' "$work/release.json" | nightly_marker_read)"
        if [ -n "$last" ] && [ "$last" != "$sha" ]; then
            status="$(gh api "repos/$repo/compare/$sha...$last" --jq .status)" \
                || die "cannot compare $sha with the current nightly commit $last"
            if [ "$status" = "ahead" ]; then
                die "refusing to replace nightly built from $last with older commit $sha"
            fi
        fi

        # 同一提交重跑时也要防版本号回退（例如重跑旧的 run）。
        if jq -e '.assets | any(.name == "latest.json")' "$work/release.json" >/dev/null; then
            current_dir="$work/current"
            mkdir -p "$current_dir"
            gh release download "$tag" -p latest.json -D "$current_dir" >/dev/null \
                || die "cannot download the current nightly manifest"
            current_version="$(python3 -c \
                'import json, sys; print(json.load(open(sys.argv[1]))["releases"][0]["version"])' \
                "$current_dir/latest.json")" \
                || die "cannot read the current nightly manifest version"
            if [ "$current_version" != "$version" ]; then
                newest="$(printf '%s\n%s\n' "$current_version" "$version" | sort -V | tail -n1)"
                if [ "$newest" != "$version" ]; then
                    die "refusing to downgrade nightly from $current_version to $version"
                fi
            fi
        else
            echo "release $tag has no latest.json; allowing repair publish" >&2
        fi

        # 上传前先清掉上一次成功留下的 marker。任何上传/回验失败都必须让下一次
        # gate 重试同一个提交，否则“部分新资产 + 旧 marker”会永久卡住。
        gh release edit "$tag" --notes-file "$placeholder" >/dev/null
        echo "release $tag already exists; replacing nightly assets" >&2
        ;;
    404)
        # /releases/tags 看不到 draft，需要单独查列表（带分页，避免漏掉旧 draft）。
        draft="$(gh release list --limit 1000 --json tagName,isDraft \
            --jq "[.[] | select(.tagName == \"$tag\")] | first | .isDraft // empty")" \
            || die "cannot list releases while looking for a draft of $tag"
        if [ "$draft" = "true" ]; then
            echo "release $tag exists as a draft; resuming it" >&2
            # 旧 run 留下的 draft 的 target 可能指向旧提交；恢复时对齐到本次 sha。
            gh release edit "$tag" --target "$sha" >/dev/null
        else
            echo "creating release $tag at $sha" >&2
            gh release create "$tag" \
                --draft \
                --prerelease \
                --title "Nightly ${date}" \
                --notes-file "$placeholder" \
                --target "$sha"
        fi
        ;;
    *)
        die "cannot query release $tag (HTTP $code)"
        ;;
esac

# 同名资产直接覆盖；latest.json 留到最后。
if [ "${#assets[@]}" -gt 0 ]; then
    gh release upload "$tag" "${assets[@]}" --clobber
fi
gh release upload "$tag" "$dist/latest.json" --clobber

# 全部资产到位后发布为 prerelease；构建标记由回验后的 mark-nightly.sh 追加。
gh release edit "$tag" \
    --title "Nightly ${date}" \
    --notes-file "$notes" \
    --draft=false \
    --prerelease \
    --latest=false

gh release view "$tag" --json url --jq .url >&2 || true
