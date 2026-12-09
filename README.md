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
| Linux | ✅ | ✅ V4L2（MJPG / YUYV） |
| macOS | 🧪 CI 目标 | 🚧 待接入 AVFoundation |
| Windows | 🧪 CI 目标 | 🚧 待接入 Media Foundation |

macOS / Windows 目前由 `camera/pipeline_unsupported.rs` 提供可编译的占位后端，
应用可以正常启动并显示「采集后端未实现」的空状态；截图、录像、UI 与录制器本身是跨平台的。
后续只需要为这两个平台实现实际的采集 pipeline，UI 和上层架构无需改动。

## 功能现状

- 自动枚举 `/dev/video*`，过滤掉 UVC 的 metadata 节点
- 自动协商采集格式：
  - 优先 `MJPG`（USB 带宽友好），回退 `YUYV`
  - 分辨率上限 1280×720，按「像素数 × 帧率」选择最佳组合
- 每相机独立采集线程，JPEG 解码（zune-jpeg）或 YUYV→RGBA 转换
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
- 截图：保存当前画面为 PNG
- 录像：通过 ffmpeg 写成 MKV（MJPG 直接 copy，YUYV 编码为 H.264），不自己实现封装
- UI 使用 [gpui-kit](https://github.com/longbridge/gpui-kit) 的 `Button` / `Tag` / `Empty` 组件

## 快速开始

Linux 需要 V4L2、Vulkan，以及 Wayland 或 X11；macOS / Windows 当前为可编译的占位采集后端。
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

单独验证某个相机的采集链路（仅 Linux，不启动 UI）：

```bash
cargo run --example probe -- /dev/video2
```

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
│   ├── enumerate.rs        # /dev/video* 枚举与 capabilities 过滤
│   ├── format.rs           # MJPG/YUYV 与分辨率/帧率协商
│   ├── decode.rs           # MJPG → RGBA、YUYV → RGBA
│   ├── recording.rs        # MJPEG AVI 录制器 + 录像状态
│   ├── storage.rs          # 截图/录像输出路径
│   ├── pipeline.rs         # 单相机采集线程主循环
│   └── session.rs          # 会话生命周期 + 最新帧邮箱
└── ui/
    ├── mod.rs              # 顶栏、网格、空状态
    ├── metrics.rs          # 指标卡片、顶部汇总栏、图表格式化
    ├── theme.rs            # 配色常量
    └── camera_tile.rs      # 相机磁贴、图像绘制、检测叠加框
```

数据流：

```
V4L2 设备
   │  MmapStream + poll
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

- Linux 使用 V4L2；macOS / Windows 目前只有可编译的占位采集后端。
- 只做格式自动协商，暂未提供曝光、对焦、白平衡等相机控制 UI。
- 每帧在 CPU 上解码；相机数量很多或分辨率很高时可考虑 GPU 解码/上传。
- `gpui_http_client → zed-async-tar → xattr 0.2.3` 需要 `libc::ENOATTR`，
  因此 Linux 下把 `libc` 固定在 `0.2.186`；上游修复后可移除。
