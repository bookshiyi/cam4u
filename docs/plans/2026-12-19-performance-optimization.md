# 全链路性能优化：采集 / 预览 / 扫描 / 识别

日期：2026-12-19
状态：已完成并经过多轮审查修复（代码 + 文档 + 门禁已同步）

> 后续变更（2026-12-23）：预览纹理失败重试改为 16ms 起步指数退避（上限 1s）；
> 完整/深度扫描从完成时刻重新计时；截图与 Webhook 共用 `overlay::annotated_png`；
> 标签几何抽到 `label_layout`。当前实现与决策见 `2026-12-23-engineering-governance.md`。

## 目标与边界

优化采集、解码、预览、识别与录像链路的 CPU/内存/GPU 占用与延迟，同时保留条码/二维码识别能力（码制、旋转、反色、低对比度、多码、小码、候选 ROI 框）：

- 4K 视觉前处理不阻塞采集线程；
- 分阶段扫描降低常规识别 CPU，完整高召回路径保留多码与难码识别；
- 解码路径直接输出 BGRA，减少整帧复制/交换/分配；
- 预览只使用持久 `DynamicTexture`，按显示尺寸上传，合并 UI 快照/通知；
- 录像零拷贝共享帧、明确编码器策略，不引入隐式探测/静默回退。

用户确认可以重构、减少兜底路径，无需保留历史兼容行为；本轮据此删除了 `RenderImage` 预览回退、编码器自动探测/运行时回退以及未使用的解码 `*_into` 复用接口。

## 优化前实测基线（合成 1080p/2560 画面，单核 min-of-N）

| 路径 | 基线 |
|---|---|
| 4K→2560 灰度缩放 `image::imageops::resize(Triangle)` | 约 283ms/次（内部生成 88MB `Rgba32FImage` 中间缓冲），且发生在采集线程 `publish` 之前 |
| 自实现可分离定点缩放 4K→2560 | 约 13.6ms/次 |
| zxing 当前配置 1080p/2560 有码帧 | 约 40ms/帧（`max_symbols=8` 解出一个码后仍继续扫所有金字塔层/反色/denoise） |
| zxing `max1` / `max1 + try_harder=false` | 有码帧约 8.7~10ms / 1D 约 0.6~0.7ms；空场景约 16.6ms（1080p）/ 24ms（2560） |
| zune-jpeg 0.5.15 RGBA+swap | 1080p 约 9.2ms，4K 约 36.3ms |
| zune-jpeg 0.5.17 BGRA 直出 | 1080p 约 5.9ms，4K 约 22.9ms |
| nokhwa `Buffer::with_timestamp` | 每帧 `Bytes::copy_from_slice` 整个 mmap buffer（按容量而非 `bytesused`） |

> 这些数字仅用于判断相对收益与设计取舍，不是 release 全链路承诺值。当前仓库没有 release 构建下的前后对比测量；真实验证见下文（以 debug 构建做功能/多相机回归）。需要精确性能对比时应在 release 构建和实际相机上用 `CAM4U_PROFILE=1` 复测。

## 实现结果

### 1. 共享帧与视觉线程

- `Frame.pixels` 改为 `Arc<Vec<u8>>`，`Frame::Clone` 只增加引用计数；采集、邮箱、vision、录像、Webhook 共享同一只读帧缓冲。
- `VisionWorker::submit` 只投递共享帧句柄；`Prepared`（BGRA→灰度、缩放）、`PrepareBuffers`（luma/source_luma/`ResizeScratch` 复用）和 zxing 分析全部在 worker 线程完成，采集线程不再阻塞在 `publish` 前。
- 分析 panic 时仍回收 prepared luma；`next_deep_scan` 只在真正执行深扫的准备成功帧上推进；`busy` 协调改为 Acquire/Release 并记录不变量。

### 2. 快速缩放与缓冲复用

- `src/util.rs` 提供可复用的可分离定点三角/双线性 `resize_gray` / `resize_bgra` 和 `ResizeScratch`；权重表按 `(src_len, dst_len)` 缓存，尺寸不变时不重建，替换 `vision/prepare.rs` 的 `image::imageops::resize`（不再生成 f32 中间图）。
- vision 跨帧复用输出 luma、源灰度与缩放临时缓冲；UI 预览复用 staging/scratch。
- 采集路径的最终帧缓冲仍每帧独立分配一次（`Frame` 的 `Arc` 会被预览/视觉/录像共享）；未删除前提供的未使用解码 `*_into` 接口已清理，避免误导。

### 3. zxing 分阶段扫描

- 快速路径：`LocalAverage`、`max_symbols=1`、`try_harder=false`、`try_denoise=false`，保留 rotate/invert/downscale/return_errors/min_line_count/ean_add_on。
- 完整路径：`max_symbols=8`、`try_harder=true`、`try_denoise=true`；非深度普通完整扫描在 LocalAverage 无有效内容时依次尝试 GlobalHistogram / FixedThreshold（首个有效结果即采用，否则保留候选更丰富的结果）；候选但无有效内容时立即触发完整扫描，周期由 `CAM4U_VISION_FULL_SCAN_MS`（默认 250ms）控制；每 2s 的深度扫描会运行全部三个二值化器并合并去重结果，按相机标签错峰。
- 合并修复：快速与完整扫描结果通过 `decode::merge_detections` 合并，候选 ROI 不会因快速结果为空而丢失；worker 保存最近一次完整扫描结果，在两次完整扫描之间的快速帧中继续合并，避免多码/候选闪烁；每次完整扫描（包括空结果）替换缓存，epoch 变化重置缓存。多码/候选的额外更新延迟最多约一个完整扫描周期（默认 250ms）；深度扫描的全部二值化器周期仍为 2s。
- 同步测试入口 `vision::analyze_with_formats` 仍执行完整高召回语义。

### 4. 采集 / 解码 / 录像

- `zune-jpeg` 升级 0.5.17，MJPEG 直接解码输出 BGRA，去掉 RGBA→BGRA 整帧交换；所有解码函数统一直接返回 `DecodedFrame` BGRA8，每帧独立分配 `Vec`（符合共享 `Arc` 生命周期）。
- YUYV / NV12 使用 yuvutils-rs SIMD 转换；GRAY / RAWBGR / RAWRGB 各有专用 BGRA 快路径。
- `vendor/nokhwa-bindings-linux` 内联补丁（0.1.4）：
  - V4L2 `frame()` / `frame_raw()` 按 `meta.bytesused` 截断，避免整块 mmap 容量复制/尾部脏数据；
  - 保留上游 import 的 `#[cfg(feature = "no-arena-buffer")]` 条件（默认 feature 下无条件导入会触发 unused import），详情见 `vendor/nokhwa-bindings-linux/README.cam4u.md`。
- Linux 采集使用 `frame_raw()` 零拷贝借用当前帧；循环内不再调用相机方法，借用只在本迭代有效。定长格式按期望字节数校验，长度不匹配直接报错；`format` 状态在打开相机和格式切换成功时刷新（`frame_raw` 不提供逐帧元数据，该约束已写入代码注释）。
- 录像：
  - 非 MJPEG 帧通过 `Arc<Vec<u8>>` 零拷贝进入队列，MJPEG 只复制按 EOI 截断后的 payload 并复用回收缓冲；
  - 非 MJPEG 默认使用 `libx264`；`CAM4U_FFMPEG_ENCODER` 显式选择 `libx264` 或硬件编码器（`nvenc`/`qsv`/`vaapi`/`videotoolbox`/`mf` 及完整名），不自动探测、不静默回退；非 UTF-8/未知值在开始录像时直接报错，且创建录像时统一校验（包括 MJPEG，仍使用 copy）；硬件不可用时由 ffmpeg 在录像创建/写入阶段通过现有错误链路报错；VAAPI 固定 `/dev/dri/renderD128`。定长解码入口统一拒绝 0 宽高，非 Linux/旧式带 padding 的 MJPEG 仍保留 EOI 截断兜底（Linux 主要由 `bytesused` 截断）。

### 5. UI / 预览纹理

- `CameraTile` 只使用持久的 gpui-fast `DynamicTexture`（删除了 `RenderImage` 回退、`cx.drop_image` 和 `PreviewSurface` 枚举）；`camera_overlay` 直接绘制动态纹理，使用完整源帧宽高比计算 letterbox/检测框映射。
- `sync_preview` 按布局显示尺寸 + DPI 用 `resize_bgra` 降采样上传；`MAX_PREVIEW_LONG_EDGE=2560` 对所有分支生效（包括接近源尺寸快捷路径、缩略图上限和无效视口/DPI 退化分支）；不上采样；缩略图上限 480 最长边、约 10Hz 内容刷新，但布局/DPI 几何变化期间仍会重建纹理。
- 降采样 staging 字节按 `(frame_revision, target_size)` 缓存；`update_dynamic_texture` 失败时保留旧纹理与缓存字节，后续渲染直接复用暂存字节重试，不重复执行 `resize_bgra`；创建/更新失败保留上一帧纹理（若尚无纹理则留空），记录错误并合并调度约 16ms 的延迟重渲染重试，不再回退全分辨率 `RenderImage`。
- 多相机快照：`SnapshotWake` 的脏相机表保存带单调 session generation 的 `SnapshotMailbox` 句柄；旧代次唤醒不会覆盖新会话脏条目，`drain_camera_snapshots` 总是先取走并处理所有代次的 issues/recording_reports，但只把当前代次快照应用到新磁贴；即使磁贴/会话已移除也不会丢失通知；所有当前快照仍逐个交给 `ScanPipeline` 观察；UI 更新合并为单任务，渲染通知约 60Hz 节流并保证最后一帧。
- 截图使用磁贴保留的完整分辨率源 `Frame`；`write_snapshot_job` 不再无条件复制整帧，只有无检测、需要原地交换红蓝通道时才复制，有检测时直接把只读像素交给 `overlay::annotated_png`。

### 6. 文档与门禁

- README 已同步：功能描述、数据流、架构树、环境变量、已知限制、vendor 补丁说明、Webhook UI 仅 `Arc::clone` 的行为、分阶段扫描节奏与多码合并语义。
- `tests/dependency_policy.rs`：
  - patch 检测按包名精确匹配，修复 `nokhwa-bindings-linux` 误命中 `nokhwa` patch 的问题；
  - 校验 `vendor/nokhwa-bindings-linux` 版本与 `Cargo.lock` 唯一版本 0.1.4 一致、lock 中无 source/checksum（path patch），在 Linux module/impl 作用域内检查 `truncate_to_bytesused(data, meta.bytesused)` 同时用于 `frame()` 与 `frame_raw()` 且包含 clamp 实现；
  - 校验 vendor LICENSE 存在、manifest 声明 `Apache-2.0`、README.cam4u.md 描述 `bytesused`/条件 import；
  - 文件头说明同步更新。
- `tests/consistency.rs`：新增测试 fixture 存在性（含 `red_16x16.jpg`）与源码中字面量 `CAM4U_*` 环境变量在 README 中的文档同步检查。
- `vendor/nokhwa-bindings-linux/src/lib.rs` 顶部加入 Apache-2.0 §4(b) 修改声明。

## 验证

- `cargo fmt --all --check` ✅
- `cargo clippy --all-targets --locked -- -D warnings` ✅
- `cargo test --all-targets --locked` ✅（已变基到 `origin/main@0afc23e` 后复测）：lib 423 passed / 1 ignored（`real_cameras` 需硬件）；`barcode_decode` 9 passed；`camera_registry` 3 passed；`consistency` 15 passed；`dependency_policy` 26 passed；`webhook_test_service` 1 passed；examples 编译通过。新增覆盖快速缩放/权重缓存/QR 降采样、分阶段合并与多码跨帧缓存、exhaustive 全二值化器合并、快照 generation 过滤与生产 drain 路径、预览 staging 缓存/失败重试调度/尺寸上限/缩略图几何刷新、降采样后全分辨率截图、NV12/YUYV/GRAY/RAW 零尺寸与长度校验、录像队列回收、编码器 env 非 UTF-8/非法值/MJPEG 校验、worker 环境变量解析/epoch/深扫/panic 回收、vendor LICENSE/门禁与 README 环境变量同步等测试。
- 真实多相机（已连接硬件，优化及首轮审查修复后验证）：
  - `cargo run --example probe` 枚举并打开多台相机；
  - `cargo run --example detect` 在 2K USB Camera（1920×1080 MJPEG）和 HIK 720P CAMERA（1280×720 MJPEG）识别到二维码；
  - `cargo test --lib app::scan_log::tests::real_cameras -- --ignored --nocapture`：可见相机各产生 1 条事件，跨相机隔离去重正常；
  - 真实应用（debug，`CAM4U_CAMERA="2K USB" CAM4U_PROFILE=1`）：正常打开 1920×1080 MJPEG 并产生扫码事件；`vision_bridge` 约 0.01ms、`publish` 约 0.01~0.06ms，确认视觉准备已离开采集关键路径。
  - 最终审查修复后的二次真实相机冒烟：采集/解码/应用启动正常，但当时相机画面过暗（帧均值约 12/255），未能在这次现场复测中解出二维码；识别逻辑由全部离线/合成测试覆盖。

## 已知取舍与限制

- **未完成 release 性能对比**：当前验证是功能/单测/真实相机 debug 运行；debug 构建的 gpui/wgpu 依赖未优化，FPS/解码绝对耗时不可作为性能结论。release 构建与 `CAM4U_PROFILE` 对比仍待后续在目标硬件完成。
- **测试覆盖现状**：预览尺寸/staging 复用/失败重试调度/缩略图几何刷新/截图全分辨率组合/快照 generation 过滤与生产 drain/分阶段多码缓存/exhaustive 合并等有单元或集成测试；DynamicTexture 的真实 GPU 创建/更新失败仍依赖真实窗口/渲染后端，目前通过纯逻辑状态测试、重试调度测试和真实应用正常路径冒烟验证，没有 headless GPU 自动化测试。
- **分阶段识别节奏**：快速路径每帧最多优先 1 个符号；完整多码/候选结果以 `CAM4U_VISION_FULL_SCAN_MS`（默认 250ms）刷新，通过缓存上次完整结果避免快速帧闪烁；深度扫描固定 2s，会运行全部三个二值化器并合并去重。
- **采集帧分配**：最终帧缓冲仍每帧独立分配一次 `Vec<u8>` 并由 `Arc` 共享；跨帧复用需要像素池/回收通道，本轮未引入。
- **Linux 帧元数据**：`frame_raw()` 借用不提供逐帧元数据，pipeline 使用打开/切格式时维护的 `format` 状态；定长格式做长度校验，MJPEG 由 JPEG 头解析真实尺寸。若驱动静默改格式而不经过重开路径，当前无法逐帧检测。
- **预览约束**：只支持 gpui-fast `DynamicTexture`；创建/更新失败保留旧纹理（若尚无纹理则留空），记录错误并由 Cam4uApp 合并调度约 16ms 重试，不提供 `RenderImage` 回退；预览目标尺寸估算未扣除底部 footer 高度（偏保守上限）。
- **录像编码器**：`CAM4U_FFMPEG_ENCODER` 仅做显式名称映射且创建录像时统一校验（含 MJPEG，非 UTF-8/未知值报错），不探测、不自动回退 `libx264`；硬件不可用时录像创建/写入失败；VAAPI 固定 `/dev/dri/renderD128`。
- **未跟踪文件**：`vendor/nokhwa-bindings-linux/`、`tests/fixtures/red_16x16.jpg`、本计划文档需在提交时一并 `git add`。
