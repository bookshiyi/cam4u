#!/usr/bin/env bash
# 判定这次发布要不要走 AUR / WinGet 分发，输出 key=value 行，直接供 $GITHUB_OUTPUT 消费。
#
# 开关用仓库变量（vars.PUBLISH_AUR / vars.PUBLISH_WINGET），三态语义：
#   未设置     auto 渠道：凭据齐全就发布，缺凭据就跳过（兼容"只配 secret 不配变量"的老用法）
#              strict 渠道：一律跳过（例如 Store，是不可逆的对外提交，必须显式开启）
#   true       强制开启：缺凭据属于配置错误，release 模式下直接失败
#   false      强制关闭：即使凭据齐全也跳过
#   其它取值   直接失败（防止 'ture' 这类拼写错误静默关掉分发）
#
# 环境变量：
#   MODE                ci | release；只有 release 才把缺失凭据当错误
#   PUBLISH_AUR         true/false/未设置
#   PUBLISH_AUR_NIGHTLY 可选：单独覆盖 Nightly 的 AUR 开关；未设置时沿用 PUBLISH_AUR
#   PUBLISH_WINGET      true/false/未设置
#   PUBLISH_MSSTORE     true/false/未设置
#   AUR_* / WINGET_TOKEN / MSSTORE_*  凭据和 Partner Center 标识本身
#
# 用法：resolve-publishers.sh [stable|nightly] [all|aur]
#
# channel 只影响 Nightly AUR 的独立开关以及"是否最新正式版"的 notice：
# Nightly 是滚动预发布，不应该提示它没有跟着最新正式版走。scope=aur 时只评估
# AUR，供 Nightly gate 使用，避免无关渠道的配置影响 Nightly。
set -euo pipefail

mode="${MODE:?MODE is required}"
channel="${1:-stable}"
scope="${2:-all}"
case "$channel" in
    stable|nightly) ;;
    *)
        echo "::error::unsupported channel '$channel' (expected stable or nightly)" >&2
        exit 1
        ;;
esac
case "$scope" in
    all|aur) ;;
    *)
        echo "::error::unsupported scope '$scope' (expected all or aur)" >&2
        exit 1
        ;;
esac

decide() {
    local name="$1" enabled="$2" toggle="$3" when_unset="$4"
    shift 4

    # 仓库变量是自由字符串，'True' / '1' / 'yes' 都算开启。
    local state forced
    state="$(printf '%s' "$enabled" | tr '[:upper:]' '[:lower:]')"
    forced=0

    case "$state" in
        true|1|yes)
            forced=1
            ;;
        false|0|no)
            echo "$name=disabled"
            echo "$toggle is off; $name will be skipped" >&2
            return 0
            ;;
        "")
            # 未设置：auto 渠道按凭据自动判定（见下方 missing 分支），兼容只配了
            # secret 没配变量的既有配置；strict 渠道直接跳过。
            if [ "$when_unset" != "auto" ]; then
                echo "$name=disabled"
                echo "$toggle is unset; $name will be skipped" >&2
                return 0
            fi
            ;;
        *)
            echo "::error::$toggle has unsupported value '$enabled' (expected true/false, 1/0, yes/no, or unset)" >&2
            exit 1
            ;;
    esac

    local missing=()
    local variable
    for variable in "$@"; do
        if [ -z "${!variable:-}" ]; then
            missing+=("$variable")
        fi
    done

    if [ "${#missing[@]}" -gt 0 ]; then
        if [ "$forced" -eq 1 ]; then
            if [ "$mode" = "release" ]; then
                echo "::error::$toggle is 'true' but these values are missing: ${missing[*]}" >&2
                exit 1
            fi
            echo "$name=disabled"
            echo "$toggle is set but credentials are missing; ignoring in $mode mode" >&2
            return 0
        fi
        # 未设置变量时按凭据自动判定：没配就安静跳过，不打扰 fork 和首次发布。
        echo "$name=disabled"
        echo "$toggle is unset and credentials are missing; $name will be skipped" >&2
        return 0
    fi

    echo "$name=enabled"
}

# 渠道启用但不是最新版本时，release.yml 会跳过对应的 job。这里显式留一条
# notice，否则 run 页面只剩一个 skipped，看不出原因。
notice_if_stale() {
    local name="$1" state="$2"
    if [ "$state" = "$name=enabled" ] && [ "${IS_LATEST:-}" != "true" ]; then
        echo "::notice::$name is enabled but this tag is not the latest release; it will be skipped" >&2
    fi
}

aur_toggle="PUBLISH_AUR"
aur_value="${PUBLISH_AUR:-}"
if [ "$channel" = "nightly" ] && [ -n "${PUBLISH_AUR_NIGHTLY:-}" ]; then
    aur_toggle="PUBLISH_AUR_NIGHTLY"
    aur_value="$PUBLISH_AUR_NIGHTLY"
fi
aur_state="$(decide aur "$aur_value" "$aur_toggle" auto \
    AUR_USERNAME AUR_EMAIL AUR_SSH_PRIVATE_KEY)" || exit $?
echo "$aur_state"

if [ "$channel" = "stable" ]; then
    notice_if_stale aur "$aur_state"
fi
if [ "$scope" = "aur" ]; then
    exit 0
fi

winget_state="$(decide winget "${PUBLISH_WINGET:-}" PUBLISH_WINGET auto \
    WINGET_TOKEN)" || exit $?
echo "$winget_state"
# MS Store 既需要 Azure AD 凭据，也需要 Partner Center 预留的标识（非 secret）。
# strict：填全配置不等于想发商店，必须显式把 PUBLISH_MSSTORE 设为 true。
msstore_state="$(decide msstore "${PUBLISH_MSSTORE:-}" PUBLISH_MSSTORE strict \
    MSSTORE_TENANT_ID MSSTORE_SELLER_ID MSSTORE_CLIENT_ID MSSTORE_CLIENT_SECRET \
    MSSTORE_PRODUCT_ID MSSTORE_IDENTITY_NAME MSSTORE_PUBLISHER \
    MSSTORE_PUBLISHER_DISPLAY_NAME)" || exit $?
echo "$msstore_state"

if [ "$channel" = "stable" ]; then
    notice_if_stale winget "$winget_state"
    notice_if_stale msstore "$msstore_state"
fi

if [ "$msstore_state" = "msstore=enabled" ]; then
    # Partner Center 的发布者永远是 CN=<guid>，最常见的是把显示名填进来。
    # 在这里挡住，比等六平台构建跑完才在 package 阶段失败便宜得多。
    if ! printf '%s' "$MSSTORE_PUBLISHER" |
        grep -Eq '^CN=[0-9A-Fa-f]{8}-([0-9A-Fa-f]{4}-){3}[0-9A-Fa-f]{12}$'; then
        echo "::error::MSSTORE_PUBLISHER must be CN=<guid> from Partner Center (got '$MSSTORE_PUBLISHER')" >&2
        exit 1
    fi
fi
