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

# CI 使用的格式检查。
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

# 本地提交前检查。
check: fmt-check clippy test

# 本地跑一遍 CI 的主要步骤。
ci: fmt-check build test clippy

# 启动应用。
run:
    cargo run

# 相机/格式诊断。
probe:
    cargo run --example probe

# 相机识别诊断：输出检测坐标并保存叠加图。
detect:
    cargo run --example detect

# Release 构建。
release:
    cargo build --release --locked

# 清理构建产物。
clean:
    cargo clean
