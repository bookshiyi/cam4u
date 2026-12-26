# 内存统计持续上涨排查与修复（gpui-fast path cache）

日期：2026-12-27
状态：已完成

## 现象与复现

应用运行一段时间后，左侧栏底部的应用 RAM 数值持续上涨。复现（debug 构建，Linux）：

- 不打开相机（`CAM4U_CAMERA=NOPE`）：RSS 在 60 秒内从约 147 MB 涨到 155 MB；
- 四台相机同时预览：90 秒内从约 153 MB（首帧前）涨到约 341 MB，并继续上升。

## 根因定位

1. 进程 RSS 增长来自 Rust 堆的匿名页；按线程统计分配净字节后，持续增长集中在
   UI 主线程（相机、视觉、采样线程的净占用稳定）。
2. 在临时诊断中逐项关闭界面内容：
   - 关闭指标图表与 `gpui-fps` HUD 后，主线程净堆占用完全稳定；
   - 仅关闭 HUD（保留指标图表）时仍以约 28 KB/s 增长，仅关闭指标图表仍以约
     50 KB/s 增长，说明两者都命中同一处增长源。
3. 两者都会在每帧/每次数据更新时通过 `PathBuilder` + `window.paint_path` 绘制
   形状不断变化的曲线；每相机检测框、识别标签背景/复制图标也走同一条路径。
   gpui-fast 的 `src/fast/path_cache.rs` 用线程本地三代缓存
   （`BUILT` / `BINNED` / `MOVED`）保存**所有**最近出现过的形状，每代上限
   2048 条 / 8 MiB，且保留两代。动态形状永远不会命中旧缓存，却会持续堆积，
   最坏为每个缓存约 16 MiB、合计约 48 MiB；多相机时增长更快。
4. 另发现 `BINNED` 缓存只把 value（tiles）计入字节预算，key 中持有的曲线
   `Arc` 未计数；`BUILT` 淘汰后这部分内存会绕过预算继续滞留。

因此这不是每帧无限增长的裸泄漏，而是上游 path cache 对一次性动态 path 的
过度保留导致的长时内存膨胀；会表现为内存统计连续数分钟上涨并最终停在数十 MB。

## 修复方案（最小且保留全部 UI 功能）

对 `gpui-fast 0.1.23` 做本地 vendor 补丁（与现有 nokhwa patch 同一机制）：

- `vendor/gpui-fast/src/fast/path_cache.rs`
  - `KEPT: 2048 -> 128`、`KEPT_BYTES: 8 MiB -> 256 KiB`；三个缓存（各两代）
    合计最坏约 1.5 MiB（单条超过预算的极端 path 除外），静态形状仍能跨帧复用，
    动态形状快速淘汰；
  - `BINNED` 的字节预算加上 key 持有的曲线大小，避免未计数滞留；
  - 文件头记录 cam4u 修改声明。
- `Cargo.toml`：`[patch.crates-io]` 将 `gpui-fast` 指向 `vendor/gpui-fast`。
- `vendor/gpui-fast/README.cam4u.md`：记录补丁原因、范围与升级同步步骤。
- `tests/dependency_policy.rs`：新增 vendor 补丁门禁，校验 Cargo.toml/lock
  来源、版本、Apache-2.0 LICENSE、`path_cache.rs` 的预算与计费修复，以及说明文档。
- `README.md`：记录该 vendor 补丁，避免文档漂移。

未改动业务层的图表/HUD/检测标签实现、模块边界或依赖方向。

## 测试清单

- `tests/dependency_policy.rs::vendored_gpui_fast_matches_the_locked_version`
  （先写失败测试再落补丁；验证 patch 映射、版本、lock 无 source/checksum、
  预算常量、`BINNED` key 计费与 README/许可证）。
- 全量 `cargo fmt --all --check`、`cargo clippy --all-targets --locked -- -D warnings`、
  `cargo test --all-targets --locked`、`cargo build --all-targets --locked`。
- 运行冒烟：
  - 无相机空跑：观察 RSS 不再持续线性上涨；
  - 多相机真实启动预览/扫码：观察内存稳定，功能与日志正常。

## 验证结果

- 修复后无相机空跑 60 秒：RSS 约 149.8 MB → 151.5 MB（仅缓存填充期少量增长后持平）。
- 修复后四台相机运行 50 秒：RSS 在 304–310 MB 之间稳定波动，不再随运行时间上升。
- 全量 fmt / clippy / test / build 结果见交付说明。

## 风险与回滚

- 缓存预算变小后，持续变化的 path 可能更频繁地重建轮廓/分块，带来轻微 CPU
  开销；静态 UI 形状仍命中最近一代缓存，性能回归应可忽略。
- 回滚只需移除 `[patch.crates-io] gpui-fast` 与 `vendor/gpui-fast`，并恢复
  `tests/dependency_policy.rs`/README 对应说明；Cargo.lock 随生成恢复。
