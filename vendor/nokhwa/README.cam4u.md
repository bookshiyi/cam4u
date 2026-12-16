# nokhwa 0.10.11（内联补丁）

这个目录是 crates.io 上 `nokhwa 0.10.11` 的源码副本，由根 `Cargo.toml` 的
`[patch.crates-io]` 指向，仅用于携带下面的修复。上游 nokhwa 的最新版本仍是
0.10.11，没有包含该修复的发布版本。

## 补丁

`src/backends/capture/avfoundation.rs` 的 `compatible_list_by_resolution`：

```diff
-            .filter(|x| x.format() != fourcc);
+            .filter(|x| x.format() == fourcc);
```

上游把过滤条件写反了，`compatible_camera_formats()` 因此返回“其它 fourcc”
的格式。当设备的格式都映射到同一个 `FrameFormat` 时（macOS 上 FaceTime 相机的
`420v`/`420f`/`2vuy` 都会映射成 `YUYV`），结果就是空列表，cam4u 的分辨率 /
帧率 / 图像格式三个下拉框随之全空。

## 维护

- 升级 nokhwa 时先比对上游是否已修复；修复后删除本目录和根 `Cargo.toml` 里的
  `[patch.crates-io]`。
- 除上述一行外，本目录应与上游 0.10.11 保持一致。
- 许可证沿用上游的 Apache-2.0，见 `LICENSE`。
