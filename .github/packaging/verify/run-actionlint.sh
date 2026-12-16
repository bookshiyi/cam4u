#!/usr/bin/env bash
# 下载并运行 actionlint（固定版本 + 校验和）。
#
# 为什么需要它：verify-inputs.sh 覆盖的是"仓库内部契约"（脚本路径、模板、targets.json），
# 但看不到 workflow 自身的语义——空 workflow、`on:`/`jobs` 结构、表达式语法、
# `needs` 拼错、runner label、reusable workflow 的 input、以及内联 bash。
# 在 CI 的 ubuntu runner 上还会顺带用镜像自带的 shellcheck 检查内联 bash。
#
# 用法：run-actionlint.sh [额外参数...]
set -euo pipefail

version=1.7.12
tool="actionlint_${version}_linux_amd64.tar.gz"
base="https://github.com/rhysd/actionlint/releases/download/v${version}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL --retry 5 --retry-all-errors -o "$work/$tool" "$base/$tool"
curl -fsSL --retry 5 --retry-all-errors \
    -o "$work/checksums.txt" "$base/actionlint_${version}_checksums.txt"

awk -v t="$tool" '$NF == t' "$work/checksums.txt" | (cd "$work" && sha256sum -c -)
tar -xzf "$work/$tool" -C "$work" actionlint

root="$(cd "$(dirname "$0")/../../.." && pwd)"
cd "$root"
"$work/actionlint" -color "$@"
