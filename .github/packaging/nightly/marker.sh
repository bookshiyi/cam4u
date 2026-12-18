#!/usr/bin/env bash
# Nightly Release body 里的“已成功构建”标记，格式固定为：
#   <!-- nightly-commit: <40 位 sha> -->
#
# 只在 mark-nightly.sh（线上回验成功后）写入，由 resolve-nightly.sh 读取。
# 格式只在这里维护一处，避免三个脚本各自写一遍正则。

nightly_marker_read() {
    sed -n 's/.*<!-- nightly-commit: \([0-9a-f]\{40\}\) -->.*/\1/p' | tail -n 1
}

# 从 stdin 读取 body，去掉旧标记后追加本次 sha，输出新的 body。
nightly_marker_append() {
    local sha="$1"
    local body
    body="$(cat)"
    body="$(printf '%s\n' "$body" \
        | sed '/<!-- nightly-commit: [0-9a-f]\{40\} -->/d')"
    printf '%s\n\n<!-- nightly-commit: %s -->\n' "$body" "$sha"
}
