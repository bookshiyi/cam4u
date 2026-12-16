#!/usr/bin/env bash
# 判断某个 tag 是不是当前最新的正式版 release，结果写到 stdout：true | false。
#
# 用法：is-latest.sh <tag> <owner/repo>
#
# 需要 GH_TOKEN（读 release 列表）。
#
# 用途：自动分发渠道（AUR / WinGet / Store）只应该跟着最新版本走。
# 重跑一个旧 tag 的发布流程时，如果无条件重推，会把 AUR 和 WinGet 回退到旧版本。
set -euo pipefail

tag="${1:?usage: is-latest.sh <tag> <owner/repo>}"
repo="${2:?usage: is-latest.sh <tag> <owner/repo>}"

# gh 调用统一指向传入的仓库，不依赖 checkout 的 origin。
export GH_REPO="$repo"

# 只看已发布、非预发布、且形如 vX.Y.Z 的 tag。
# `gh release list` 默认包含 draft 和 prerelease：把它们算进"最高版本"会让
#   - 一个灰度预发布把后续补丁版的 latest 判定打成 false（分发静默跳过）；
#   - 一个失败发布会留下的 draft 把新正式版的 latest 指针改坏。
highest="$(gh release list --limit 1000 --json tagName,isDraft,isPrerelease --jq '
    [.[] | select(.isDraft == false and .isPrerelease == false) | .tagName
        | select(test("^v[0-9]+\\.[0-9]+\\.[0-9]+$"))]
    | sort_by(ltrimstr("v") | split(".") | map(tonumber))
    | last // ""')"

if [ -z "$highest" ] || [ "$highest" = "$tag" ]; then
    echo true
    exit 0
fi

# 新 tag 在创建 Release 之前还不在列表里，所以这里还要按 semver 比一次。
# 把失败显式检查掉：BSD/macOS 的 sort 不支持 -V，落进 `[ ]` 里会被静默当成 false。
if ! highest_of_two="$(printf '%s\n%s\n' "$tag" "$highest" | sort -V | tail -n1)"; then
    echo "::error::cannot compare versions: sort -V is unavailable" >&2
    exit 1
fi

if [ "$highest_of_two" = "$tag" ]; then
    echo true
else
    echo false
fi
