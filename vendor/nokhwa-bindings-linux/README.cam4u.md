# nokhwa-bindings-linux 0.1.4（内联补丁）

这个目录是 crates.io 上 `nokhwa-bindings-linux 0.1.4` 的源码副本，由根 `Cargo.toml`
的 `[patch.crates-io]` 指向，仅用于携带下面的两项改动。上游 nokhwa 的最新版本仍是
0.10.11 / bindings-linux 0.1.4，没有包含这些修改的发布版本。

## 补丁

### 1. 按 V4L2 `bytesused` 截断当前帧

V4L2 mmap 流复用固定大小的 buffer，但 `v4l::io::mmap::Stream::next()` 返回的是整个
映射区切片，而不是 `Metadata::bytesused` 指示的当前帧有效长度。`frame()` 会把整块
容量拷贝进 `nokhwa::Buffer`（通常固定 1 MiB），`frame_raw()` 也会把尾部残留的上一帧
数据暴露给调用方；这会让 MJPEG 的空帧/SOS 检测、录像 payload 截断和缓冲区裁剪都
看到脏数据。

`src/lib.rs` 中新增 `truncate_to_bytesused`，并在 `frame()` 与 `frame_raw()` 中使用：

```rust
fn truncate_to_bytesused(data: &[u8], bytesused: u32) -> &[u8] {
    let len = usize::try_from(bytesused)
        .unwrap_or(usize::MAX)
        .min(data.len());
    &data[..len]
}
```

### 2. 仅在 `no-arena-buffer` 下导入 `Stream` trait

上游 0.1.4 无条件导入 `v4l::io::traits::Stream`，但该 trait 只在
`#[cfg(feature = "no-arena-buffer")]` 的 `stream.start()` 调用中需要。cam4u 未启用
这个 feature，默认构建会在 Linux 上产生 `unused import: Stream` 警告，因此把该导入
放进 `#[cfg(feature = "no-arena-buffer")]`；行为不变，启用 feature 时仍能编译。

## 维护

- 升级 nokhwa / nokhwa-bindings-linux 时先确认上游是否已按 `bytesused` 截断；
  修复后删除本目录和根 `Cargo.toml` 里的 `[patch.crates-io]` 对应条目。若上游已修正
  导入范围，可同时去掉第 2 项改动。
- 除上述两项修改外，本目录（含 `Cargo.toml`、`src/lib.rs`、上游 `README.md`）与
  crates.io 发布的上游 0.1.4 保持一致；`README.cam4u.md` 为本仓库补充说明。
- 许可证沿用上游的 Apache-2.0（见本目录 `LICENSE`）。
