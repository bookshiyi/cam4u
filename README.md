# cam4u

基于 **Rust + GPUI（gpui-kit）** 的多 USB 相机实时预览程序。

[![CI](https://github.com/bookshiyi/cam4u/actions/workflows/ci.yml/badge.svg)](https://github.com/bookshiyi/cam4u/actions/workflows/ci.yml)

当前阶段聚焦两件事：

- 搭建清晰、可扩展的采集/UI 架构
- 同时预览多个 USB（UVC / V4L2）相机

未来要接入的 ROI 区域监测、条形码 / 二维码识别，已经预留了数据流和叠加层位置（见下文）。

---

## 平台支持

| 平台 | 编译 | 相机采集 |
| --- | --- | --- |
| Linux | ✅ | ✅ nokhwa / V4L2 |
| macOS | 🧪 CI 目标 | ✅ nokhwa / AVFoundation（需要相机权限） |
| Windows | 🧪 CI 目标 | ✅ nokhwa / Media Foundation |

采集统一走 `nokhwa`，Linux 使用 V4L2，macOS 使用 AVFoundation，Windows 使用 Media Foundation。
macOS 首次运行需要授予相机权限；正式打包时需要在 `Info.plist` 添加
`NSCameraUsageDescription`。

## 功能现状

- 自动枚举相机；Linux 下过滤 UVC 的 metadata 节点
- 通过 nokhwa 自动协商格式，优先 `MJPEG`，回退 `YUYV` 等其他格式
- 每相机独立采集线程，MJPEG / YUYV 解码为 RGBA
- 「只保留最新一帧」的邮箱机制，UI 卡顿时自动丢帧，不累积延迟
- 响应式网格布局（1 / 2 / 3 列）
- 点击画面进入单相机聚焦视图，`Grid` 返回网格
- 实时帧率、分辨率、像素格式状态展示
- 每相机 CPU / GPU / 内存占用统计：最近一分钟 FPS / CPU / GPU / RAM 历史曲线（基于 gpui-kit 的 `LineChart`）
  - 1–2 个相机时默认展开；更多相机时默认收起，避免小窗口压掉预览，点 `Stats` 可展开
  - 单相机聚焦视图默认展开
  - CPU：采集线程的 `/proc/self/task/<tid>/stat` 差值
  - GPU：通过 `sysinfo` 的 `gpu` feature 读取进程 GPU 占用（Linux 走 DRM fdinfo，Windows 走 GPU Engine 计数器），再按「分辨率 × 帧率」分摊到各相机（单相机数值为估算）
  - RAM：按采集线程归属的 Rust 堆内存（`tracking-allocator` 分配组；不含内核 mmap 缓冲、GPU 纹理和 ffmpeg 子进程）
- 顶部「Application」汇总栏：整个应用的实时 FPS / CPU / GPU / RAM 和最近一分钟曲线
  - FPS：应用重绘帧率；CPU：进程 CPU（单核百分比，可超过 100%）
  - RAM：进程 RSS；GPU：进程 GPU，依赖驱动暴露 DRM fdinfo / GPU Engine 计数，不可用时显示 `N/A`
- 顶部 `HUD` 按钮显示 [gpui-fps](https://crates.io/crates/gpui-fps) 自带的性能浮层：帧率、帧时间曲线、进程 CPU / GPU / 内存
- 指标实现尽量复用上游：GPU 用 [sysinfo](https://crates.io/crates/sysinfo) 的 `gpu` feature，堆内存用 [tracking-allocator](https://crates.io/crates/tracking-allocator)，图表用 gpui-kit 的 `LineChart`，性能 HUD 用 `gpui-fps`
- 设备自动检测：每 2 秒检查插拔；顶部复选框选择启用哪些相机，未启用的相机不采集、不显示
- 单相机异常可在磁贴内 `Retry`，禁用其他相机释放带宽后会自动重试失败相机
- 点击磁贴底部 `Settings` 可切换分辨率/帧率/像素格式，并调节 nokhwa 提供的相机控制（亮度、对比度、曝光等）
- 截图：保存当前画面为 PNG
- 录像：通过 ffmpeg 写成 MKV（MJPG 直接 copy，YUYV 编码为 H.264），不自己实现封装
- UI 使用 [gpui-kit](https://github.com/longbridge/gpui-kit) 的 `Button` / `Tag` / `Empty` 组件

## 快速开始

Linux 需要 V4L2、Vulkan，以及 Wayland 或 X11；macOS / Windows 通过 nokhwa 使用系统相机后端。
录像需要系统安装 `ffmpeg`（在 `PATH` 中）。Rust 版本要求 1.100+。

```bash
# 开发验证：编译速度优先
cargo run

# 发布：最高优化（fat LTO + 单 codegen unit）
cargo build --release
./target/release/cam4u
```

查看日志：

```bash
RUST_LOG=info cargo run
```

查看当前设备与支持格式：

```bash
v4l2-ctl --list-devices
v4l2-ctl -d /dev/video0 --list-formats-ext
```

单独验证相机采集（不启动 UI）：

```bash
cargo run --example probe
```

## 发布

推送 `v*` 标签会触发 `.github/workflows/release.yml`，以 release 模式构建并自动创建 GitHub Release：

```bash
git tag v0.1.0
git push origin v0.1.0
```

产物覆盖 Linux / macOS / Windows 的 x86_64 与 arm64，解压后直接运行 `cam4u`（Windows 为 `cam4u.exe`）。

## 架构

```
src/
├── main.rs                 # 应用入口：gpui-kit 初始化、主题、窗口
├── app.rs                  # 根视图：相机集合、启停、设备发现/重试
├── metrics.rs              # 每相机 CPU / 堆内存统计（tracking-allocator 分配组）
├── app_metrics.rs          # 整个应用的 FPS / CPU / GPU / RSS 采样（sysinfo）
├── vision.rs               # 检测结果类型 + 帧分析入口（未来 ROI/条码）
├── camera/
│   ├── mod.rs              # 对外类型：CameraInfo / Frame / CameraStatus ...
│   ├── enumerate.rs        # nokhwa 相机枚举 + Linux metadata 过滤
│   ├── decode.rs           # MJPEG / YUYV → RGBA
│   ├── recording.rs        # ffmpeg 子进程录像 + 录像状态
│   ├── storage.rs          # 截图/录像输出路径
│   ├── pipeline.rs         # nokhwa 采集线程主循环
│   └── session.rs          # 会话生命周期 + 最新帧邮箱
└── ui/
    ├── mod.rs              # 顶栏、网格、空状态
    ├── metrics.rs          # 指标卡片、顶部汇总栏、图表格式化
    ├── camera_tile.rs      # 相机磁贴、图像绘制、检测叠加框
    ├── camera_settings.rs  # 格式选择 + 相机控制面板
    └── theme.rs            # 配色常量
```

数据流：

```
nokhwa 相机
   │  Camera::frame()
   ▼
采集线程 ── 解码为 RGBA ── vision::analyze(&frame)
   │
   │  邮箱只保存最新一帧（Mutex<Option<Frame>>）
   ▼
async-channel 唤醒（容量 1，合并通知）
   │
   ▼
GPUI 任务 ── 替换 RenderImage ── cx.notify()
   │
   ▼
Canvas 绘制图像 + 检测叠加框
```

关键设计点：

- **采集与 UI 解耦**：采集线程不接触 GPUI，UI 只消费 `CameraSnapshot`。
- **背压策略**：UI 永远只取最新帧，不会因为渲染慢而排队积压。
- **资源释放**：每帧替换 `RenderImage` 时调用 `App::drop_image`，释放旧的 sprite atlas 贴图。
- **设备占用**：`CaptureSession` Drop 时通知线程退出并 `join`，保证重试/重新启用前设备节点已关闭。

## 截图与录像

- 截图和录像文件统一保存到 `~/Pictures/cam4u/`。
- 截图：`snapshot_<设备序号>_<毫秒时间戳>.png`
- 录像：`record_<设备序号>_<毫秒时间戳>.mkv`，可直接用 mpv / VLC / ffplay 播放。
- 每路磁贴底部的 `PNG` / `REC` 按钮分别用于单路截图和开始/停止录像；录像中会显示红色 `REC mm:ss`。
- 顶栏的 `Snapshot all` / `Record all` 对全部相机统一操作：一键保存所有画面截图，或对所有正在出流的相机同时开始/停止录像。
- 录像使用 ffmpeg 的 wallclock 时间戳，低光下相机自动降帧也不会导致播放速度异常。

## 后续：ROI + 条形码 / 二维码

预留的扩展点：

1. **检测入口**：`vision::analyze(frame: &Frame) -> Vec<Detection>`，目前返回空数组。
2. **检测结果**：`Detection { rect: NormalizedRect, kind, payload }`，坐标是 0..1 归一化值。
3. **数据流**：`pipeline.rs` 在发布帧前调用分析入口，把结果写入 `Frame::detections`。
4. **UI**：`ui/camera_tile.rs` 已支持：
   - 根据 `kind` 绘制 ROI / 条码 / 二维码叠加框
   - 在画面左下角显示识别内容

建议的后续拆分：

```
vision/
├── mod.rs          # Detection、NormalizedRect、analyze()
├── detect.rs       # 自动检测条码/二维码区域
├── barcode.rs      # 一维码识别（如 rxing）
└── qrcode.rs       # 二维码识别（如 quircs / zxing-cpp）
```

检测区域由算法自动给出，不做手动画框。真实条码识别通常需要灰度图，
可以在 `analyze` 内先做 RGBA→灰度，再对候选区域识别，避免整帧开销。

## 已知限制

- 格式选择优先 MJPEG/1280×720，切换格式时会先停止流再重新打开；部分驱动仍可能拒绝某些组合。
- 相机控制项由 nokhwa/驱动决定；未暴露的曝光、对焦等参数无法调节。
- macOS 需要相机权限和正确的应用打包配置；Windows/macOS 的采集实机验证待 CI/用户机器确认。
- 每帧在 CPU 上解码；相机数量很多或分辨率很高时可考虑 GPU 解码/上传。
- Windows/macOS 的采集仍需在对应机器上验证权限和打包配置。
