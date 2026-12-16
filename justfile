# cam4u 开发命令入口。
#
# 安装 just：
#   cargo install just
# 或使用系统包管理器。
#
# 查看所有命令：
#   just --list

# 默认显示命令列表。
default:
    @just --list

# 格式化代码。
fmt:
    cargo fmt --all

# 格式检查。
fmt-check:
    cargo fmt --all --check

# Clippy，和 CI 保持一致。
clippy:
    cargo clippy --all-targets --locked -- -D warnings

# 全部测试。
test:
    cargo test --all-targets --locked

# 构建所有 target。
build:
    cargo build --all-targets --locked

# 校验发布链路的静态输入（脚本语法、清单格式、workflow 引用）。
verify-inputs:
    bash .github/packaging/verify/verify-inputs.sh

# 用 actionlint 检查 workflow 语义；会下载固定版本，需要网络。
lint-workflows:
    bash .github/packaging/verify/run-actionlint.sh

# 本地复现发布 tag 判定（形态、版本一致、在 main 或 release/* 上）。
# 脚本要求 tag 已存在，所以在本地打完 tag、推送之前跑。
release-check tag:
    bash .github/packaging/verify/verify-tag.sh "{{tag}}"

# 本地提交前检查。
check: fmt-check clippy test

# 按 CI 的阶梯顺序跑一遍：最便宜的检查排在最前面。
ci: verify-inputs fmt-check clippy test build

# 启动应用。
run:
    cargo run --locked

# 相机/格式诊断。
probe:
    cargo run --locked --example probe

# 相机识别诊断：输出检测坐标并保存叠加图。
detect:
    cargo run --locked --example detect

# Release 构建。
release:
    cargo build --release --locked

# 清理构建产物。
clean:
    cargo clean
