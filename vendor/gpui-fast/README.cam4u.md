# cam4u patch: gpui-fast 0.1.23

`vendor/gpui-fast` 是 crates.io `gpui-fast 0.1.23` 的本地补丁，仅修改
`src/fast/path_cache.rs`：

- 动态图表（指标曲线、`gpui-fps` 帧时间轨迹）与覆盖层（检测框、识别标签）
  每帧都会生成新的 path shape；原实现每个 generation 保留最多 2048 条 /
  8 MiB path 数据，且保留两代，导致长时间运行时主线程堆内存持续上涨到
  数十 MiB 才稳定。
- 将每个 generation 的上限收紧到 128 条 / 256 KiB（`KEPT` / `KEPT_BYTES`，
  三个缓存各保留两代，合计最坏约 1.5 MiB；单条超过预算的极端 path 除外），
  并把 `BINNED` 缓存 key 持有的曲线也计入字节预算，避免 `BUILT` 淘汰后这部分
  内存绕过预算继续滞留。

修改声明依据 Apache-2.0 §4(b)。升级 `gpui-fast` 时把同一修复同步到新版本后
再更新 `Cargo.toml` 的 `[patch.crates-io]` 与 `tests/dependency_policy.rs`。
