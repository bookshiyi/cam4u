# cam4u

基于 **Rust + GPUI（gpui-kit，gpui-fast 后端）** 的多 USB 相机实时预览程序。

[![CI](https://github.com/bookshiyi/cam4u/actions/workflows/ci.yml/badge.svg)](https://github.com/bookshiyi/cam4u/actions/workflows/ci.yml)

当前聚焦三件事：

- 清晰的采集 / UI 分层与可测试性
- 同时预览多个 USB（UVC / V4L2）相机
- 自动 ROI 与条形码 / 二维码识别

ROI 与条码识别已经接入，检测结果会实时叠加到相机预览上（见下文）。

---

## 平台支持

CI 和 release 都在 3 个 OS × 2 种架构上使用 GitHub 原生 ARM / x86 runner，统一跟随最新系统：
Linux x86 使用 `ubuntu-latest`、Linux ARM 使用 `ubuntu-26.04-arm`；Windows x86 使用
`windows-latest`、Windows ARM 使用 `windows-11-arm`；macOS 使用 `macos-latest`，Intel Mac
使用 `macos-26-intel`。`fmt` / `test` / `clippy` 只在 `linux-x86_64` 的 `lint` / `test` job
跑一次；CI 的 build 环节各平台做 debug 编译，release 流水线使用 release profile。
相机采集本身仍需在对应硬件上人工验证。

| 平台 | CI 覆盖 | 相机采集 |
| --- | --- | --- |
| Linux x86_64 | ✅ fmt + build + test + clippy | ✅ nokhwa / V4L2 |
| Linux aarch64 | ✅ build | ✅ nokhwa / V4L2 |
| macOS arm64 | ✅ build | ✅ nokhwa / AVFoundation（需要相机权限） |
| macOS x86_64 | ✅ build | ✅ nokhwa / AVFoundation（需要相机权限） |
| Windows x86_64 | ✅ build | ✅ nokhwa / Media Foundation |
| Windows ARM64 | ✅ build | ✅ nokhwa / Media Foundation |

采集统一走 `nokhwa`，Linux 使用 V4L2，macOS 使用 AVFoundation，Windows 使用 Media Foundation。
macOS 首次运行需要授予相机权限。发布产物会打包成 `cam4u.app`，并自带
`.github/packaging/templates/Info.plist` 中的 `NSCameraUsageDescription`；如果系统阻止，
可在“系统设置 → 隐私与安全性 → 相机”中手动允许。

## 功能现状

- 自动枚举相机；Linux 下过滤 UVC 的 metadata 节点
- 通过 nokhwa 枚举设备真实支持的格式，再逐个 `Exact` 尝试，优先 `MJPEG`；不依赖 `Closest`，解决只支持 640×480 YUYV 的 UVC 相机打不开的问题
- 容忍采集卡异常帧：空 MJPEG 帧（例如 MS2109 在 1080p@60 下隔帧发送 `FF D8 FF D9`）按“无画面”跳过且永不因此停流，单帧解码失败只丢帧，持续解码失败才停止采集
- 相机打不开时仍会读取并显示真实的分辨率 / 帧率 / 格式下拉框；选择后按所选格式自动重连，带宽不足时可以先降分辨率再恢复，不需要反复点击重试
- 每相机独立采集线程：Linux 下通过 V4L2 `frame_raw` 按 `bytesused` 借用当前帧（不再整块 mmap 容量复制）；MJPEG 使用 zune-jpeg 0.5.17 直接输出 BGRA，YUYV / NV12 使用 yuvutils-rs 的 SIMD 转换，GRAY / RAWRGB / RAWBGR 各有专用 BGRA 快路径；帧像素以 `Arc` 共享给预览、识别和录像，避免整帧复制
- 「只保留最新一帧」的邮箱机制，UI 卡顿时自动丢帧，不累积延迟
- 响应式网格布局（1 / 2 / 3 列）
- 单击画面把该相机放大为主画面、其余相机缩到底部边缘作为次要画面；再次点击主画面回到等分网格；点击预览区空白处会先关闭右侧设置面板，没有打开设置面板时回到等分网格
- 主次画面切换使用真实的位移/缩放过渡：每台相机从原网格位置平滑移动到新位置；底部次要画面保持固定的最大尺寸并居中排列，空间不足时自动缩小，不会横向拉满
  - 预览统一使用持久 GPU `DynamicTexture`：按磁贴显示尺寸与 DPI 下采样上传（不上采样，`MAX_PREVIEW_LONG_EDGE=2560` 对所有分支生效；缩略图上限 480 最长边、约 10Hz 内容刷新但仍响应布局/DPI 几何变化），避免每帧创建/销毁独立纹理和为 220×160 的画面反复上传全分辨率纹理；创建/更新失败时记录错误并保留上一帧纹理（若尚无纹理则留空），不推进版本号，复用暂存字节重试并合并调度延迟重渲染（16ms 起步，连续失败指数退避至 1s），不按渲染帧率重复缩放整帧；不提供 `RenderImage` 回退
  - 多相机快照通过单槽唤醒合并到 UI 批量应用，按会话 generation 过滤旧快照（旧会话仍消费 issues/录像完成报告，但不会覆盖新会话磁贴），渲染通知按约 60Hz 节流；即使相机刚被移除，也会先取走邮箱中的待发错误和录像完成报告。磁贴仍保留完整分辨率源帧，截图/Webhook 图片不受预览降采样影响
- 每个相机信息条提供分辨率 / 帧率 / 格式 三个下拉框（共享相机真实 capabilities 约束）；信息条不再单独显示 FPS 文本，FPS 并入右侧指标面板；下拉框右侧的设置图标用于展开/收起设置面板，设置面板从右侧以与左侧栏一致的整列容器弹出；打开面板时该相机会自动成为主画面
- 每相机 CPU / GPU / 内存占用统计：最近一分钟 FPS / CPU / GPU / RAM 历史曲线（基于 gpui-kit 的 `LineChart`；每相机 CPU 采样目前仅在 Linux 实现）
  - 始终显示在相机信息条右侧，不再提供 Stats 隐藏/展开按钮
  - CPU：采集线程的 `/proc/self/task/<tid>/stat` 差值；其他平台目前显示 `N/A`
  - GPU：Linux 直接读 DRM fdinfo；Windows 用 `sysinfo` 的 GPU Engine 计数器，macOS 用 `sysinfo` 的 IORegistry/IOAccelerator 累计时间；进程 GPU 占用再按「分辨率 × 帧率」分摊到各相机（单相机数值为估算）
  - RAM：按采集线程归属的 Rust 堆内存（`tracking-allocator` 分配组；不含内核 mmap 缓冲、GPU 纹理和 ffmpeg 子进程）
- 左侧栏底部应用资源汇总栏：整个应用的实时 FPS / CPU / GPU / RAM 和最近一分钟曲线
  - FPS：应用重绘帧率；CPU：进程 CPU（单核百分比，可超过 100%）
  - RAM：进程 RSS（Linux 含 ffmpeg 等子进程，其他平台目前只统计主进程）；GPU：进程 GPU，依赖驱动暴露 DRM fdinfo / GPU Engine 计数，不可用时显示 `N/A`
- 指标实现尽量复用上游：GPU 在非 Linux 用 [sysinfo](https://crates.io/crates/sysinfo)（Windows GPU Engine / macOS IOAccelerator）、Linux 直接读 DRM fdinfo，堆内存用 [tracking-allocator](https://crates.io/crates/tracking-allocator)，图表用 gpui-kit 的 `LineChart`，性能 HUD 用 `gpui-fps`
- `gpui-fps` HUD 固定在整个窗口右上角，始终显示；展开时显示 FPS / INTERVAL / FRAME / P95 / DROP / GPU / CPU / MEM 和滚动帧曲线，保留 240 帧历史和 250ms 资源刷新；点击折叠，右键切换 MAX / Observed
- 设备自动检测：每 2 秒检查插拔；左侧栏上方的相机列表复选框选择启用哪些相机，未启用的相机不采集、不显示
- 左侧栏：上方相机列表、相机列表下方的扫码检测码制选择（可逐项勾选 Code 128 / Code 39 / Code 93 / EAN-13 / EAN-8 / UPC-A / UPC-E / ITF / Codabar / 二维码，也可一键全部 / 一维码 / 二维码 / 关闭）、中间截图/录像操作、下方应用资源图表
- 单相机异常可在磁贴内点击“重试”，禁用其他相机释放带宽后会自动重试失败相机
- 统一的错误处理：采集、录像、截图、格式切换和相机控制错误都会生成同一条 `Issue`
  （摘要 + 技术原因 + 处理建议），界面和日志使用同一份文案；致命相机错误显示在磁贴内，
  非致命错误交给 GPUI Kit 通知，逐帧渲染错误会限流，避免刷屏；更新提示和错误通过系统原生弹窗展示（Linux 由 GPUI 窗口内提示兜底）
- 通过信息条上的设置按钮展开右侧设置面板（再次点击收起），调节 nokhwa 提供的相机控制（亮度、对比度、曝光等）；数字项使用滑动条，开关项使用 Switch；打开面板时该相机自动成为主画面
  - 设置面板的「重置」按钮会把相机控制恢复为驱动报告的默认值（不影响分辨率/格式/FPS）
  - 预览页信息条的分辨率 / 格式 / FPS 下拉框共享相机真实 capabilities；切换分辨率/格式时自动选择合法 FPS，不会产生相机不支持的组合
- 截图：保存当前画面为 PNG
- 录像：通过 ffmpeg 写成 MKV（MJPEG 直接 copy，其他格式编码为 H.264），不自己实现封装；
  非 MJPEG 帧通过共享 `Arc` 零拷贝进入录像队列，MJPEG 只复制截断后的 payload；非 MJPEG 默认使用 `libx264`（`-preset veryfast`），可用 `CAM4U_FFMPEG_ENCODER` 显式指定硬件编码器（`nvenc` / `qsv` / `vaapi` / `videotoolbox` / `mf` 或完整编码器名，不自动探测、不静默回退）；开始录像时会统一校验该变量（包括 MJPEG，非 UTF-8 或未知值直接报错）；
  相机掉线或采集线程退出时会先收尾并提示文件是否保存成功，快速开始/停止导致没有写入任何帧时
  会删除空文件并提示「录像没有写入任何帧」
- 自动 ROI + 条形码/二维码识别：使用 [zxing-cpp](https://crates.io/crates/zxing-cpp) 的上游检测器，后台 vision 线程异步分析
  - 检测器直接返回四角定位；检测框会拟合成真正的旋转矩形，已解码为绿色、只检测到候选但未解码为黄色；一维码再沿短边扩展到完整条码高度，而不是只框住扫描线附近
  - 识别成功后，内容字符串与底色框一起平行于条码长边（读取方向）旋转，贴着长边的上方或下方显示；长文本按当前画面可用宽度自动换行（最多 6 行，超出以省略号结尾），文字在图标左侧的文字列内居中；标签与检测框保持固定间距，空间不足时宁可被画面裁剪或跳过标签，也不会覆盖框线
  - 识别标签右侧带复制图标，和文字一起随标签旋转；点击标签任意位置即可把当前识别结果的原文写入剪贴板，并弹出一条「已复制识别结果」通知；悬停整块标签时光标变成手型并显示「点击复制识别结果」提示，预览画面本身不再显示手型光标（点击画面仍进入主画面）
  - 低清晰度时上游可能返回「检测到但解码失败」的位置；找不到则返回空，不再手搓覆盖大半画面的假 ROI
  - 分析线程与采集线程解耦，队列容量 1；采集线程默认最多 10Hz 提交（`CAM4U_VISION_INTERVAL_MS` 可调）共享帧句柄，灰度化、快速缩放和 zxing 分析都在工作线程完成，工作线程忙时跳过提交，避免拖慢采集
  - 分阶段扫描：常规帧先走快速路径（`max_symbols=1`、`try_harder=false`、`try_denoise=false`，保留旋转/反色/适度缩放）；检测到候选但解码失败、周期到期（`CAM4U_VISION_FULL_SCAN_MS`，默认 250ms）或深度扫描（固定 2s，按相机标签错峰）时走完整高召回路径（TryHarder / TryRotate / TryInvert / TryDownscale / TryDenoise / 多符号）；普通完整扫描在 LocalAverage 无有效内容时依次尝试 GlobalHistogram/FixedThreshold，深度扫描会运行全部三个二值化器并合并去重结果，保留多码、小码、旋转/反色/低对比度识别；两次完整扫描之间的快速帧会合并最近一次完整扫描结果，保留多码/候选框并避免闪烁（额外符号/候选的刷新延迟最多约 250ms，深度扫描的额外二值化器每 2s 一次）
  - 4K 相机最多降到 2560 长边分析，使用可复用的可分离定点三角/双线性快速缩放与缓冲池（不再经过 `image` 的 f32 中间图），保留小条码细节；EAN/UPC 附加码也会尝试读取
  - 左侧栏相机列表下方的扫码设置面板可以逐个勾选码制，并提供全部 / 一维码 / 二维码 / 关闭快捷项；选择会实时同步到所有相机的分析线程，取消全部勾选时只停止识别与绿框绘制
  - 扫码结果由单一生产者按「相机 + 物理目标」跟踪去重：同一目标持续可见（包括框移动、短暂无法解码退化成黄框 ROI 或短暂丢框）时只记一条，离开至少 2 秒后再次出现才记新的一条；本机日志与 Webhook 共享同一份事件与时间戳。扫码日志以 JSON Lines 追加到系统本地数据目录的 `cam4u/scan-events.jsonl`，可用 `CAM4U_SCAN_LOG` 覆盖路径。打开/重新打开扫码日志时，会在该相机下一次快照观察时把仍活跃的已解码目标重放写入一次（时间戳记录为打开时刻；若相机无新快照或目标已离开窗口则不重放），且不影响 Webhook 的去重状态
  - 侧栏底部的「应用设置」按钮打开独立的原生设置窗口；Webhook 区域提供总开关、URL 输入框与「测试」按钮，应用后写入系统本地数据目录的 `cam4u/settings.json`（可用 `CAM4U_SETTINGS` 覆盖路径）；关闭总开关时保留 URL 但不再推送。出现新的已解码扫码结果时，后台线程向该 URL 发送 `POST`，未开启完整画面时请求体与扫码日志 JSON 相同并带 `X-Cam4u-Event: scan`；不重试、不保证事件不丢，网络失败只记日志且不阻塞预览。开启开关/切换 URL 成功或发送线程从失败状态恢复时，会在该相机下一次快照观察时把仍活跃的已解码目标重放给 Webhook（时间戳记录为切换/恢复时刻；若相机无新快照或目标已离开窗口则不重放），不重复写入日志
  - 设置窗口里的「测试」按钮会在本机启动仅限回环地址的测试接收器（优先 `127.0.0.1:8765`，占用时顺延 8766~8775）、把 `/hook` 地址填入输入框并在浏览器打开调试页；调试页展示简单解析后的扫码字段与缩略图（限制最大显示尺寸，点击可打开大图 lightbox），`GET /events` 返回事件摘要 JSON，图片按需从 `/events/<id>/image` 加载
  - 设置窗口里的「推送完整画面」开关（默认关闭）开启后，新扫码事件的 JSON 会额外附带 `image: { mime: "image/png", width, height, data_base64 }`，内容为当时该相机完整画面叠加 ROI 框（已解码绿框、候选黄框）和扫码结果标签；同一快照的多个检测共享一份画面（同批只复制/渲染/编码一次），其原始像素只计一次，并计入整个待发送队列共享的 128MB 图片预算（预算不足时该批降级为无图事件）；UI 线程只克隆共享帧 `Arc`（不做像素复制），整帧像素复制、叠加渲染、PNG 编码与 base64 都在后台线程完成
  - 截图（拍照）与 Webhook 图片共用同一套叠加渲染，保存的画面包含与预览一致的 ROI 框和识别结果标签，便于定位
- UI 使用 [gpui-kit](https://github.com/longbridge/gpui-kit) 的 `Button` / `Tag` / `Empty` / `Checkbox` / `Popover` / `Slider` / `Switch` / `RadioGroup` 组件
- 界面文案跟随系统语言自动切换：中文系统用简体中文，其他语言回退英文；文案按语言/领域拆分在 `locales/<locale>/*.yml`，启动时用 `sys-locale` 检测一次，`gpui-kit` / `gpui-component` 自带的组件文案也会一起切换；驱动报告的相机控制项名称会映射到 `control.*`，macOS/Linux 的专有名称同样有中文文案；码制名称、`ffmpeg` / `PATH` / `Release` 等专有名词保持原样，不强行翻译

## 快速开始

Linux 需要 V4L2、Vulkan，以及 Wayland 或 X11；macOS / Windows 通过 nokhwa 使用系统相机后端。
录像需要系统安装 `ffmpeg`（5.0+，非 MJPEG 录像用到 `-fps_mode`）。程序会依次在 `/opt/homebrew/bin`、`/usr/local/bin`、`~/.local/bin`、`/usr/bin` 与 `PATH` 中查找（Windows 只查 `PATH`）；也可用 `CAM4U_FFMPEG` 指定路径。显式指定的路径不可执行时不会回退到其他 ffmpeg，而是直接报错。非 MJPEG 录像默认使用 `libx264`；如需硬件编码，可用 `CAM4U_FFMPEG_ENCODER` 显式指定 `nvenc` / `qsv` / `vaapi` / `videotoolbox` / `mf`（或完整编码器名 `h264_nvenc` 等）。不会自动探测或静默回退到 `libx264`：非 UTF-8 或未知值在开始录像时直接报错（含 MJPEG，MJPEG 仍走 copy），硬件编码器不可用时由 ffmpeg 在录像创建/写入阶段报错；VAAPI 固定使用 `/dev/dri/renderD128`。
Rust 版本要求 1.100+。
条形码检测使用 `zxing-cpp` 的 bundled 构建，首次编译会同时编译 C++ 源码，时间会比之前长。
Linux 下对 `nokhwa-bindings-linux 0.1.4` 做了内联补丁（`vendor/nokhwa-bindings-linux`），让 V4L2 `frame()` / `frame_raw()` 按 `bytesused` 截断，避免复制整块 mmap 容量和尾部残留脏数据；`nokhwa` 本身的 macOS 格式过滤补丁仍维护在 `vendor/nokhwa`。
`gpui-fast 0.1.25` 也做了本地补丁（`vendor/gpui-fast`）：指标曲线、性能 HUD 轨迹和检测标签每帧都会生成新的 path，上游 path cache 每代允许保留 8 MiB，长时间运行会把主线程堆内存推高数十 MB；补丁把每代预算收紧到 128 条 / 256 KiB，并把 `BINNED` key 持有的曲线计入预算，说明见 `vendor/gpui-fast/README.cam4u.md`。

```bash
# 开发验证：编译速度优先
cargo run

# 发布：最高优化（thin LTO + 单 codegen unit）
cargo build --release
./target/release/cam4u
```

查看日志：

```bash
RUST_LOG=info cargo run
```

采样预览链路的耗时和进程资源（输出 `preview profile` / `vision profile` / `app profile`）：

```bash
CAM4U_PROFILE=1 RUST_LOG=cam4u=info cargo run
```

只测某一个相机（按名称或设备路径匹配）：

```bash
CAM4U_CAMERA=HIK CAM4U_PROFILE=1 RUST_LOG=cam4u=info cargo run
```

关闭条码分析，仅测预览/渲染开销：

```bash
CAM4U_CAMERA=HIK CAM4U_DISABLE_VISION=1 CAM4U_PROFILE=1 RUST_LOG=cam4u=info cargo run
```

## 开发命令

仓库根目录提供 `justfile`，安装 [just](https://github.com/casey/just) 后可以直接使用：

```bash
# 安装（任选其一）
cargo install just
# 或使用系统包管理器

just --list      # 查看全部命令
just check       # fmt check + clippy + test
just ci          # 按 CI 的阶梯顺序跑一遍（含发布链路的静态校验，不含 actionlint）
just verify-inputs             # 只跑发布链路的静态校验（脚本语法、清单、workflow 引用）
just lint-workflows            # 用 actionlint 检查 workflow 语义（需联网下载固定版本）
just release-check v<version>  # 复现发布 tag 判定（tag 必须已存在）
just run                       # 启动应用
just probe                     # 相机/格式诊断
just detect                    # 识别坐标诊断 + 叠加图
just release                   # release 构建
```

`just ci` / `just verify-inputs` 需要 `jq`、Python 3，以及 YAML 解析器（PyYAML 优先，
Ruby 作为后备）。两者都不存在时 `verify-inputs` 会直接报错；只有 Ruby 而缺 PyYAML 时，
重复 YAML key 与 PowerShell 语法检查会明确打印 `SKIPPED`，不会伪装成已通过（CI 会安装
PyYAML，且 `CI=true` 时任何跳过都会让检查直接失败）。`just ci` 只构建宿主平台。

### 元素检查器

`gpui-kit` 自带元素检查器：选中 div 后可以查看布局、源码位置和样式，并临时编辑样式。
它是 gpui-devtools 在 `gpui-fast` 后端上的原生等价物，不会引入第二份 GPUI 核心。

```bash
# debug 构建默认已启用，直接运行即可
cargo run

# release 构建需要显式打开 devtools feature
cargo build --release --features devtools
```

Linux / Windows 按 `ctrl-shift-i`，macOS 按 `cmd-alt-i` 开关。

上面的 `CAM4U_*` 环境变量是 shell 语法；Windows PowerShell 下请用
`$env:CAM4U_PROFILE=1` 这类写法。
`CAM4U_PROFILE` / `CAM4U_DISABLE_VISION` / `CAM4U_DEBUG_DETECTIONS` / `CAM4U_UPDATE_DEV`
接受 `1/true/yes/on` 作为开启值，`0/false/no/off` 视为关闭。
其他常用配置：`CAM4U_VISION_INTERVAL_MS`（视觉提交间隔，默认 100ms）、`CAM4U_VISION_FULL_SCAN_MS`（完整高召回扫描周期，默认 250ms）、`CAM4U_FFMPEG_ENCODER`（默认 `libx264`；显式指定 `nvenc` / `qsv` / `vaapi` / `videotoolbox` / `mf` 或完整编码器名；非 UTF-8 或不支持的值会在开始录像时报错，包括 MJPEG 录像）。

查看当前设备与支持格式：

```bash
v4l2-ctl --list-devices
v4l2-ctl -d /dev/video0 --list-formats-ext
```

单独验证相机采集（不启动 UI）：

```bash
cargo run --example probe
```

抓一帧识别并输出坐标与叠加图：

```bash
CAM4U_CAMERA=USB2.0 CAM4U_DEBUG_DETECTIONS=1 RUST_LOG=cam4u=info \
    cargo run --example detect
# 叠加图：系统临时目录下的 cam4u_detect.png（Linux 通常是 /tmp/cam4u_detect.png）
```

应用运行时也可以用 `CAM4U_DEBUG_DETECTIONS=1` 打印底层四角坐标和映射后的屏幕坐标（每秒最多一次）。

本机联调扫码 Webhook 接收器（默认监听 `127.0.0.1:8765`）：

```bash
cargo run --example webhook-receiver
# 在 cam4u 的「应用设置」窗口里点「测试」，或手动填入 http://127.0.0.1:8765/hook，然后扫码
# 浏览器打开 http://127.0.0.1:8765/ 查看解析后的字段和缩略图（点击图片可查看大图），GET /events 返回事件摘要 JSON
```

## 发布

推送 `v*` 标签会触发 `.github/workflows/release.yml`。它按阶梯推进：先做十几秒的
`verify`（tag 形态、与 `Cargo.toml` 版本一致、tag 必须来自 `main` 或 `release/*`、
静态输入可解析），再跑和 CI 相同的 `lint` / `test`，然后用 release 模式做六平台编译、
打包、生成构建来源证明并创建 GitHub Release；任何一级失败都不会继续往下走：

```bash
# <version> 必须与 Cargo.toml 的 version 一致
git tag v<version>
git push origin v<version>
```

打完 tag、推送之前，可以先在本地跑同一套 tag 判定（脚本要求 tag 已存在）：

```bash
git tag v<version>
just release-check v<version>
```

产物覆盖 Linux / macOS / Windows 的 x86_64 与 arm64。
Linux / Windows 解压后直接运行 `cam4u`（Windows 为 `cam4u.exe`）；macOS 解压后打开
`cam4u.app`，首次启动会请求相机权限。Linux 归档里的 `share/` 是桌面入口和图标，
直接运行二进制时可以忽略，想装进菜单就复制到 `~/.local/share/`。

Linux 还会额外生成发行版安装包：deb / rpm 由 `package.yml` 的 `linux` job 构建，
AppImage 由独立的 `appimage` job 在对应架构的 runner 上构建：

| 资产 | 适用 |
| --- | --- |
| `cam4u-<triple>.tar.gz` | Linux / macOS 压缩包，也是自更新使用的资产 |
| `cam4u-<triple>.zip` | Windows 压缩包（内含 `cam4u.exe`），也是自更新使用的资产 |
| `cam4u_<version>_amd64.deb` / `cam4u_<version>_arm64.deb` | Debian / Ubuntu |
| `cam4u-<version>-1.x86_64.rpm` / `cam4u-<version>-1.aarch64.rpm` | Fedora / openSUSE / RHEL |
| `cam4u-<version>-x86_64.AppImage` / `cam4u-<version>-aarch64.AppImage` | 免安装，单文件运行 |

`.deb` / `.rpm` 用 [nfpm](https://nfpm.goreleaser.com/) 生成（一个 x86_64 runner 跨架构
出包），AppImage 用 [appimagetool](https://github.com/AppImage/appimagetool) 在对应架构的
Linux runner 上生成。两者共用 `assets/` 下的图标（`icon.svg` 是母版，`icon.png` 是从它
导出的 256×256 位图，AppImage 的 `.DirIcon` 只能吃 PNG）和 `.github/packaging/templates/`
下的 `.desktop`、`nfpm.yaml`；tar.gz 里也会带上 `share/` 下的桌面入口和图标，
方便 AUR 直接安装。

deb / rpm 的 `libc6` / `glibc` 依赖带版本下限，数值由 `package-deb-rpm.sh` 从二进制里
实际用到的最高 `GLIBC_*` 符号版本推导（不是手写常量），所以构建机升级后不会出现
"旧发行版装得上、启动报 GLIBC not found"。低于该下限的发行版会被 apt / dnf 直接拒绝
安装。想支持更老的发行版，需要把 Linux 构建挪到固定的老基线镜像里，这是后续工作。

### AUR

AUR 上有两个包：

- `cam4u-bin`：正式版，直接安装 Release 里的预编译二进制，由
  `.github/workflows/publish-aur.yml` 在 tag 发布后渲染 PKGBUILD（版本号 + 资产 SHA-256）并推送。
- `cam4u-nightly-bin`：Nightly，直接安装滚动 `nightly` Release 里的 Linux 归档，由
  `nightly.yml` 在 Nightly 发布并回验成功后自动更新。两个包的 `conflicts` 都包含
  `cam4u` 和另一个包（`cam4u-bin` ↔ `cam4u-nightly-bin`），同一时间只能装一个。

`nightly` 资产每天会被覆盖，因此 Nightly PKGBUILD 的 `source` 指向固定地址、
`sha256sums` 使用 `SKIP`。CI 渲染时会下载归档并与 `nightly/latest.json` 记录的
SHA-256 对比，但用户以后从 AUR 重建/安装时可能拿到更新后的滚动归档，`pkgver` 记录
可能与实际二进制版本不一致，这是滚动 tag 设计的已知取舍。`pkgver` 形如
`0.2.8.nightly.20261223.42`，预发布号里的 `-` 会替换成 `.`，因为 PKGBUILD 的
`pkgver` 不允许连字符。

两个包都只声明 `x86_64`；Linux arm64 请使用 Release 归档或 AppImage。
只提供 `-bin` 不违反 AUR 规则（规则只要求预编译包必须带 `-bin` 后缀）；Arch 是滚动
发行版，glibc 始终比构建机新，所以不需要再维护源码包。

自动发布需要三个**仓库 secret**。开关是**仓库变量** `PUBLISH_AUR`，三态：
未设置时按凭据自动判定（配好 secret 就发，这就是老用法，不用额外操作；注意这也会
自动启用 Nightly 的 `cam4u-nightly-bin`，包括首次创建该 AUR 仓库）；显式设为
`true` 则强制要求凭据齐全；设为 `false` 则即使凭据齐全也跳过。Nightly 还可以用
`PUBLISH_AUR_NIGHTLY` 单独覆盖：未设置时沿用 `PUBLISH_AUR`，设为 `false` 只关闭
Nightly 的 AUR 推送而保留稳定版自动发布。配置错误（显式 `true` 但缺凭据，或取值
拼错例如 `ture`）的失败位置：正式版在 `verify` 环节报错；Nightly 每次调度都会在
`nightly.yml` 的 gate（`Resolve AUR availability`）检查并报错，即使当天没有新提交。

secret 入口：仓库 `Settings → Secrets and variables → Actions → New repository secret`，
或者用 `gh`：

```bash
gh secret set AUR_USERNAME        --body '<你的 AUR 用户名>'   --repo bookshiyi/cam4u
gh secret set AUR_EMAIL           --body '<你的 AUR 邮箱>'     --repo bookshiyi/cam4u
gh secret set AUR_SSH_PRIVATE_KEY --repo bookshiyi/cam4u < ~/.ssh/aur

# 凭据配好后，打开自动发布开关（未设置时按凭据自动判定；设为 false 才强制关闭）
gh variable set PUBLISH_AUR --body true --repo bookshiyi/cam4u
```

| Secret | 内容 |
| --- | --- |
| `AUR_USERNAME` | AUR 用户名（也作为 PKGBUILD 的提交作者名） |
| `AUR_EMAIL` | AUR 账号邮箱 |
| `AUR_SSH_PRIVATE_KEY` | 与 AUR 账号里登记的**公钥**配对的私钥全文，必须无 passphrase |

私钥不需要在开发机上，也不要求和注册 AUR 用的是同一台机器：CI 只拿 secret 里的私钥去
连 AUR，账号归属由 AUR 上的公钥决定。建议给 CI 单独生成一把，
`ssh-keygen -t ed25519 -f aur_ci -N ''`，把 `aur_ci.pub` 追加到 AUR 账号的
*My Account → SSH Public Key*（该字段支持多把公钥、换行分隔），然后把 `aur_ci` 私钥
整份内容存进 secret。这样以后单独吊销 CI 的密钥即可。

配好后不需要在本地做任何事：下一次 tag 发布会自动更新 `cam4u-bin`，下一次 Nightly
发布并回验成功后会尝试自动更新 `cam4u-nightly-bin`（两者都受 `PUBLISH_AUR` 开关控制；
Nightly 的 AUR 推送失败需手动补发，见下）。想提前确认密钥是否配对，可以在任意有私钥的
机器上跑 `ssh -i aur_ci aur@aur.archlinux.org help`，能打印 AUR 命令列表就说明认证通过
（只读，不会推送）。

首次推送时 AUR 上还没有对应包仓库；`git clone ssh://aur@aur.archlinux.org/<包名>.git`
（例如 `cam4u-bin` 或 `cam4u-nightly-bin`）会在克隆时创建它（提示
"You appear to have cloned an empty repository" 属正常），发布 action 内部就是这么做的。
之后 workflow 才能往这个包里推。

Nightly 的 AUR 推送发生在滚动 Release 线上回验成功并写入 `nightly-commit` 标记之后。
如果 AUR 推送失败，下一次定时任务在没有新提交时不会再构建/重试 AUR，需要手动补发。
手动触发 `publish-aur` workflow 属于手动覆盖：不会检查 `PUBLISH_AUR` /
`PUBLISH_AUR_NIGHTLY` 开关，也不经过发布凭据预检，凭据缺失会在实际执行发布步骤时
失败（stable 的非最新 tag 会先被 latest 检查跳过，不会走到凭据校验）。补发 Nightly
时仍会核对 Release 已发布、带成功构建标记且 `latest.json` 的版本与摘要一致；如果
CDN 尚未收敛或渲染期间 Nightly 又更新了，会让 workflow 失败，重新触发即可。`version`
留空会读取当前 `nightly/latest.json` 的版本：

```bash
# 补发当前 Nightly 的 AUR 包
gh workflow run publish-aur.yml \
  -f channel=nightly -f tag=nightly --repo bookshiyi/cam4u

# 也可以用 force=true 触发新一轮 Nightly（成功后再次尝试推送 AUR）
gh workflow run nightly.yml -f force=true --repo bookshiyi/cam4u
```

整条正式发布流水线只接受 `vX.Y.Z` 形式的正式版 tag（版本号会直接进 `pkgver`、`source` URL
和安装包文件名）。预发布 tag（`v0.3.0-rc.1`）会在 `verify` 环节被拒绝，且不会产出任何
资产；Nightly 的 `cam4u-nightly-bin` 是独立滚动包，不走预发布 tag。`WinGet`、`MSStore`
和稳定版 `latest.json` 仍然只使用正式版。

发布完成后，workflow 会先通过和该 tag 绑定的
`releases/download/<tag>/latest.json` 拉一次清单，并逐个下载资产核对 SHA-256，
提前发现清单、命名、上传截断等问题；如果这个 tag 仍是最新版本，还会再验一遍
客户端真正访问的 `releases/latest/download/latest.json` 别名。

### Microsoft Store

Windows 侧除了 GitHub Release 的 zip 和 WinGet，还会提交到 Microsoft Store。
流程分两段：`package` 环节用微软官方的
[WinApp CLI](https://github.com/microsoft/WinAppCli)（有专门的 Rust 指南，
目前标注 **public preview**）
从一份清单模板和一张母版图标生成两个架构的 MSIX 并组合成 `.msixbundle`；
`publish-msstore` 环节用
[`msstore` CLI](https://github.com/microsoft/msstore-cli) 提交。两个 CLI 的版本
都在 workflow 里钉死（`winapp v0.8.0`、`msstore v0.4.5`），避免 preview 工具的
选项漂移。Store 会对提交的
包重新签名，所以**不需要购买代码签名证书**。

商店渠道默认关闭。要开启，先在 Partner Center 把应用名预留下来，拿到几个标识值，
再把它们填进仓库设置（`Settings → Secrets and variables → Actions`）：

| 类型 | 名称 | 内容 |
| --- | --- | --- |
| Variable | `PUBLISH_MSSTORE` | 设为 `true` 开启商店提交 |
| Variable | `MSSTORE_PRODUCT_ID` | 商店产品 ID（形如 `9NXXXXXXX`） |
| Variable | `MSSTORE_IDENTITY_NAME` | Partner Center 里的**包标识名** |
| Variable | `MSSTORE_PUBLISHER` | **发布者**，必须形如 `CN=xxxxxxxx-xxxx-…` |
| Variable | `MSSTORE_PUBLISHER_DISPLAY_NAME` | 发布者显示名 |
| Secret | `MSSTORE_TENANT_ID` | 用于调用提交 API 的 Azure AD 租户 ID |
| Secret | `MSSTORE_SELLER_ID` | Partner Center 的 Seller ID |
| Secret | `MSSTORE_CLIENT_ID` | Azure AD 应用的 Client ID |
| Secret | `MSSTORE_CLIENT_SECRET` | 该应用的 Client Secret |
| Secret（可选） | `MSSTORE_PFX_BASE64` / `MSSTORE_PFX_PASSWORD` | 想自己签 MSIX 时才需要，Store 提交可以不填 |

`MSSTORE_IDENTITY_NAME` 和 `MSSTORE_PUBLISHER` 必须和 Partner Center 里预留的
完全一致（前者是包标识名，不是显示名），否则提交会被拒。

表里 **9 个必填项**（5 个 Variable + 4 个 Secret）缺任何一个，`PUBLISH_MSSTORE=true`
时 `verify` 环节会直接失败并列出缺哪几项。`MSSTORE_PFX_*` 是可选的，但两项要么都
填、要么都不填——这个配对检查发生在 `package` 阶段。

第一次上架必须手工做一次，之后 CI 才能接管：

1. 在 Partner Center 走完一次完整提交，**并且让它发布出去**（上传一个 MSIX、填
   年龄分级和商店信息）。商店 CLI 不支持"从未发布过的应用"的首次建 listing，
   直接跑会报 `first submission ... not supported`；留在草稿里的提交也会让 CLI
   拒绝上传（"submissions created in Partner Center"）。
2. **手工这一版的版本号要低于第一个 CI 版本**（先手工发一个较低版本，再从下一个
   tag 开始交给 CI）。否则 CI 第一次提交会因为"版本必须递增"被拒。
3. 拿到产品 ID 和包标识后，按上表配置变量和 secret，把 `PUBLISH_MSSTORE` 设为 `true`。

此后每次 tag 都会自动提交。几个实现上的取舍和限制：

- **MSIX 不进 GitHub Release**。它是给商店用的、带商店标识的包，且（未签名时）
  普通用户装了也起不来，所以只作为同一次运行的 artifact 传给提交环节。
- **提交 ≠ 上架**。CLI 返回 0 只代表提交被接受，认证是异步的、按小时计。
  workflow 会把产品页链接和 `submission status` 的文本写进 run 的 summary
  （那是产品 dashboard，不是某一次 submission 的直达链接），最终结果要回
  Partner Center 看。
- **被拒只能发新版本**。商店只接受严格递增的版本号，所以"同一个版本重新提交"
  在 MSIX 层行不通；认证失败后修复代码、升版本、再打 tag。
> **注意**：只有 `msstore publish` **本身失败**（提交未被接受）时才能重试——用 run
> 页面的 **Re-run failed jobs**，或 `workflow_dispatch` 并指定原始 run-id 从那次运行
> 取包（artifact 保留 30 天）。如果提交已经被接受、只是后续步骤出问题，重提同一个
> 版本会被"版本必须递增"拒绝，只能升版本打新 tag。整条 run 重跑时 `publish` 会被
> 跳过，Store 也不会自动重试。
- `winapp` 首次运行会从 NuGet 拉 Windows SDK 的 BuildTools 并校验签名，所以
  `package` 环节需要网络。两个 CLI 的版本已在 workflow 里钉死；action 本身目前仍是
  可移动的 tag（`@v0.3` / `@v1.4`），供应链加固时应改为 commit SHA。
- 通过商店安装的副本由商店自己更新，应用内的自动更新在这种安装方式下不可用
  （它没有权限改写 `WindowsApps` 下的文件）。

### WinGet

Windows 包管理器（winget）通过
[winget-pkgs](https://github.com/microsoft/winget-pkgs) 分发同一份 zip。
配置好 `WINGET_TOKEN` 后，每个**最新版本**的 `v*` tag 都会自动提 PR；重跑旧 tag
不会把 winget-pkgs 回退到旧版本。`PUBLISH_WINGET` 是可选的强制开关（未设置时按
凭据自动判定，`true` 强制要求凭据，`false` 强制关闭）。

首次上架需要手动提交一版 manifest，完整步骤见
[`.github/packaging/templates/winget/README.md`](.github/packaging/templates/winget/README.md)。

### Nightly 构建

`.github/workflows/nightly.yml` 每天 UTC 00:00 检查一次 `main`：只有出现
上一次成功 Nightly 之后的新提交才重新编译。`nightly` Release 的 body 里记录
`<!-- nightly-commit: ... -->`，这个标记只在资产上传并线上回验成功后写入，因此
构建或回验失败后的下一次调度会自动重试；也可以手动 `workflow_dispatch` 并设置
`force=true` 强制重跑。

Nightly 复用正式发布的 `build.yml` / `package.yml`，但只生成自更新需要的
tar.gz / zip，不发 deb / rpm / AppImage，也不推 WinGet / Store；AUR 开启时会在
滚动 Release 回验成功并写入标记后，把 Linux 归档更新到 `cam4u-nightly-bin`。
AUR 推送失败不会触发下一次自动重试（标记已写入），需要按 AUR 小节手动补发。
产物发布到固定的预发布 tag `nightly`，资产每天被覆盖，下载地址保持不变：

```text
https://github.com/bookshiyi/cam4u/releases/download/nightly/latest.json
```

Nightly 的版本号形如 `0.2.6-nightly.20261218.42`（`Cargo.toml` 版本 + UTC 日期 +
run id），由 `build.yml` 在编译期通过 `CAM4U_BUILD_VERSION` 注入二进制。

### 自动更新

应用启动后会在后台检查更新，有新版本时在左下角版本号旁出现更新按钮；手动检查、发现新版本和失败提示使用系统原生弹窗（Linux 由 GPUI 窗口内提示兜底），下载进度显示在左下角版本号位置。在「应用设置」
窗口里可以在 **稳定版（stable）** 和 **每日构建（nightly）** 之间切换：

```text
stable  https://github.com/bookshiyi/cam4u/releases/latest/download/latest.json
nightly https://github.com/bookshiyi/cam4u/releases/download/nightly/latest.json
```

渠道选择与 Webhook 设置共用 `cam4u/settings.json`（`CAM4U_SETTINGS` 同样可覆盖路径），
在「应用设置」窗口里点击「应用」后保存，重启后保留；没有保存过时跟随当前二进制的构建渠道（Nightly 安装包默认使用 nightly）。两个渠道的版本号不能直接比较（`0.2.6-nightly...` 在 semver 上低于 `0.2.6`），
所以切换渠道时会按清单里的版本号精确安装目标渠道的最新版本，允许“降级”回到稳定版；
同一渠道内仍然只在版本更高时提示更新。自动检查只提示真实升级，跨渠道的切换提示在用户
主动检查或应用渠道切换时出现。手动从网页安装 nightly 但配置里已有 stable 时，仍按 stable
检查并提示切回。

清单由 `.github/packaging/publish/gen-update-manifest.py` 在发布流水线里生成，包含每个平台产物的下载地址和
SHA-256。`build.yml` 的 artifact 名直接使用 target triple（例如
`cam4u-x86_64-unknown-linux-gnu`），发布时只按平台打包，不再维护额外的 target 映射表；
`latest.json` 从最终归档生成。`self_update` 会按架构和系统
自动选择资产。Release 说明由 GitHub 自动生成（What's Changed / Full Changelog），
客户端通过清单里的 `notes_url` 打开对应版本页面（稳定版是 `/releases/tag/vX.Y.Z`，
Nightly 是 `/releases/tag/nightly`），
不再维护 `notes.md` 或手写使用说明。

debug 构建默认不检查更新，避免开发时覆盖本地二进制。联调时可以指定自己的清单地址
（运行时覆盖只在 debug 构建生效，需配合 `CAM4U_UPDATE_DEV=1` 启用更新检查；release
构建完全忽略该环境变量。两个渠道都会使用这个地址，方便本地用同一份清单验证切换流程）：

```bash
CAM4U_UPDATE_DEV=1 \
CAM4U_UPDATE_MANIFEST=http://127.0.0.1:8000/latest.json \
cargo run
```

当前只校验 `latest.json` 里的 SHA-256；签名（zipsign）和 macOS 公证/Windows 代码签名尚未接入。
macOS 首次运行请先把 `cam4u.app` 放进 `/Applications` 等可写目录，避免 App Translocation
导致无法原地更新；ad-hoc 签名下更新后系统可能重新询问相机权限。

## 架构

```
src/
├── lib.rs                  # 库入口：模块分层 + 全局 allocator
├── main.rs                 # 应用入口：gpui-kit 初始化、主题、窗口、panic 日志
├── i18n.rs                 # 系统语言检测；编译期加载 locales/<locale>/ 文案
├── domain/                 # 纯领域模型，不依赖 nokhwa / GPUI / ffmpeg
│   ├── camera.rs           # CameraId / CameraInfo / StreamFormat / CameraStatus
│   ├── control.rs          # ControlId / ControlValue / ControlInfo
│   ├── detection.rs        # Detection / NormalizedRect / NormalizedQuad
│   ├── frame.rs            # Frame 与 BGRA 校验
│   ├── metrics.rs          # MetricsPoint / MetricsHistory（相机与应用共用的采样窗口）
│   ├── recording.rs        # 录像状态与统计
│   ├── scan.rs             # ScanEvent 模型 + ScanTracker 物理目标跟踪（含 ROI 续命）
│   ├── scan/
│   │   └── tests.rs        # ScanTracker 跟踪/ROI/冲突退役/相机隔离测试
│   └── error.rs            # CaptureError / Issue（统一摘要、细节、建议）
├── capture/                # 采集适配器：nokhwa / ffmpeg
│   ├── nokhwa.rs           # 枚举、格式协商/打开、后端类型转换
│   ├── pipeline.rs         # 采集线程主循环 + vision worker 提交
│   ├── profile.rs          # 可选预览分段计时
│   ├── session.rs          # 会话生命周期 + 最新帧邮箱
│   ├── decode.rs           # MJPEG / YUYV / NV12 / GRAY / RAW → BGRA 专用快路径
│   ├── recording.rs        # ffmpeg 子进程录像（共享帧零拷贝队列）
│   ├── ffmpeg.rs           # 定位 ffmpeg、H.264 编码器显式选择（默认 libx264）
│   ├── capabilities.rs     # 格式组合去重/排序/打开优先级
│   ├── fps.rs              # 平滑帧率
│   ├── frame_size.rs       # 原始帧期望长度
│   └── storage.rs          # 截图/录像输出路径
├── platform/               # 平台/运行时观测（采样器；纯数据类型在 domain/metrics.rs）
│   ├── mod.rs              # 模块声明与采样器导出
│   ├── metrics.rs          # 每相机 CPU / 堆内存（tracking-allocator）
│   └── app_metrics.rs      # 应用 FPS / CPU / GPU / RSS（Linux GPU 读 DRM fdinfo）
├── util.rs                 # 跨层小工具：环境变量、数据路径、字节格式化、快速缩放、panic 文案
├── label_layout.rs         # 预览与导出叠加共用的标签几何（旋转框、碰撞与上下放置）
├── update.rs               # 更新服务：清单、渠道、下载、校验、替换（不依赖 GPUI）
├── settings.rs             # 应用设置持久化（webhook_enabled / webhook_url / include_scan_image / update_channel）+ URL 校验/脱敏
├── settings/
│   └── tests.rs            # 设置持久化/严格解析/URL 校验/脱敏测试
├── overlay.rs              # ROI 框 + 扫码标签叠加渲染（Webhook 图片 / 截图共用，resvg）
├── webhook.rs              # 扫码 Webhook：后台线程 + 有界队列 + 图片字节预算（ureq/base64）
├── webhook/
│   └── tests.rs            # Webhook 投递/队列/图片预算/URL 切换/epoch 取消测试
├── test_service.rs         # 仅回环的本机测试服务：axum + /hook /events /events/<id>/image
├── app/                    # 应用编排 + GPUI 视图
│   ├── mod.rs              # 应用编排、会话/指标/通知、生命周期
│   ├── app_settings.rs     # 应用设置窗口（Webhook / 测试服务 / 完整画面开关 / 更新渠道）与「应用」保存
│   ├── app_settings/
│   │   └── tests.rs        # 设置保存/规范化/校验失败/配置失败回滚测试
│   ├── registry.rs         # 设备发现差量 + 用户启用状态
│   ├── actions.rs          # 截图、录像、重试
│   ├── camera_layout.rs    # 主次布局计算 + 位移/缩放动画
│   ├── view.rs             # 左侧栏、选择器、Render
│   ├── camera_tile.rs      # 相机磁贴状态、DynamicTexture 预览、工具条与布局外壳
│   ├── camera_overlay.rs   # 画面绘制、ROI 框与识别标签叠加
│   ├── detection_label.rs  # 识别文字/底色随四角框旋转、画面内定位与复制命中/悬停提示
│   ├── format_select.rs    # 生成格式下拉选项 + 菜单（缓存由 CameraTile 持有）
│   ├── control_sliders.rs  # 数字控制项滑动条实体与 capabilities 同步
│   ├── camera_settings.rs  # 相机控制面板（滑动条 / Switch / 重置）
│   ├── scan_events.rs      # 扫码事件生产者：ScanTracker + 统一时间戳 / 重放
│   ├── scan_events/
│   │   └── tests.rs        # ScanProducer 事件/时间戳/重放/相机清理测试
│   ├── scan_pipeline.rs    # 单生产者双消费者编排：fanout、独立 replay、清理
│   ├── scan_pipeline/
│   │   └── tests.rs        # ScanPipeline fanout/独立 replay/恢复/失败回滚测试
│   ├── scan_log.rs         # 扫码日志消费者：JSONL 追加 + 失败 pending 重试
│   ├── scan_log/
│   │   └── tests.rs        # ScanLog JSONL/权限/退避/pending 上限/轮转测试
│   ├── notices.rs          # 后台结果/错误 → GPUI Kit 通知（复用上游 toast）
│   └── update.rs           # 更新状态、左下角入口、更新提示框（Linux 窗口内兜底）
├── ui/                     # 可复用展示组件，不反向依赖 app
│   ├── metrics.rs          # 指标卡片、图表格式化
│   └── theme.rs            # 配色常量
└── vision/                 # 条形码/二维码检测
    ├── mod.rs              # analyze 入口
    ├── prepare.rs          # BGRA→灰度、快速定点缩放、缓冲复用
    ├── decode.rs           # zxing-cpp 检测/识别 + 四角坐标（快速/完整分阶段）
    ├── refine.rs           # 拟合旋转矩形并扩展到完整条码高度
    └── worker.rs           # 每相机分析线程 + 共享帧准备 + 最新结果邮箱
```

数据流：

```
nokhwa / V4L2 相机
   │  frame_raw()/frame()（Linux 按 bytesused 截断）
   ▼
采集线程 ── 解码直接输出 BGRA ── Frame { pixels: Arc<Vec<u8>> } 共享给邮箱与 vision 队列
   │                                             │
   │                                             ▼
   │                                      vision worker：灰度 / 快速缩放 / zxing 分阶段识别
   │                                      → 四角框 + 文本 → 结果邮箱
   │                                             │
   ▼                                             │
邮箱保存最新一帧与状态（Mutex<MailboxState>）
   │
   ▼
单槽合并唤醒（按会话 generation 过滤旧快照，批量取脏相机最新帧，约 60Hz 节流通知）
   │
   ▼
CameraTile ── 按显示尺寸降采样 ── DynamicTexture 上传/更新（失败保留旧纹理/空白并合并调度重试）
   │                                             ▲
   │                                             └─ Cam4uApp ── 节流后 cx.notify()
   ▼
Canvas 绘制图像 + 绿色旋转框 + 随框旋转的识别文字
```

关键设计点：

- **采集与 UI 解耦**：采集线程不接触 GPUI，UI 只消费 `CameraSnapshot`；帧像素通过 `Arc` 共享，避免预览/识别/录像之间复制整帧。
- **采集与分析解耦**：`vision::VisionWorker` 独立线程，队列容量 1；默认 10Hz 提交共享帧句柄，灰度化/缩放/识别都在工作线程完成，分析忙时直接跳过提交，识别慢时不会拖慢采集；常规帧快速路径与难码/多码完整路径自动切换。
- **资源采样不阻塞 UI**：应用级 CPU / GPU / RSS 在独立线程每秒采样，每相机 CPU 在采集线程采样；UI 接收后台线程推送的应用级 `MetricsPoint`，每相机 CPU/RAM 读取采集线程写入的原子值。
- **背压策略**：UI 永远只取最新帧，不会因为渲染慢而排队积压；多相机唤醒合并为单 UI 任务，预览纹理只在帧版本或显示尺寸变化时更新。
- **上游检测**：使用 zxing-cpp 的 TryHarder / TryRotate / TryInvert / TryDownscale / TryDenoise / ReturnErrors，减少手写图像算法和误报；快速路径 `max_symbols=1` / `try_harder=false`，周期性/候选回退到完整多码高召回路径。
- **减少重复分配**：Linux 采集零拷贝借用 mmap 帧；vision worker 跨帧复用 luma、源灰度和 resize 临时缓冲，并用可分离定点三角/双线性缩放替代 `image` 的 f32 中间图；预览复用降采样 staging/scratch；识别标签按文本、可用宽度和 DPI 缓存换行/字形结果；打开相机时优先复用枚举用的 nokhwa `Camera`，失败后才重新创建设备。
- **资源释放**：每相机持有一块持久 `DynamicTexture`，尺寸变化/移除/销毁时释放；创建/更新失败保留上一帧纹理（若尚无纹理则留空），记录错误并安排有界重试，不维护 `RenderImage` 回退路径。
- **设备占用**：`CaptureSession` Drop 时通知线程退出并 `join`；删除/禁用由后台 reaper 异步回收，重试会等待回收完成后再重新打开设备。

## 截图与录像

- 截图和录像文件统一保存到系统图片目录下的 `cam4u` 子目录（通常是 `~/Pictures/cam4u/`，
  Windows 为「图片」文件夹；无法定位时退回 `./cam4u`）。
- 截图：`snapshot_<设备序号>_<毫秒时间戳>.png`
- 录像：`record_<设备序号>_<毫秒时间戳>.mkv`，可直接用 mpv / VLC / ffplay 播放。
- 截图/录像统一通过左侧栏的圆形按钮操作：拍照按钮保存全部画面截图，红色录像按钮对所有正在出流的相机同时开始/停止录像；录像中的磁贴会显示红色 `REC mm:ss`。
- 单个相机磁贴不再提供独立的拍照/录像按钮，避免与全局操作重复。
- 截图/录像保存完成的通知带一个文件夹图标：点击后交给系统文件管理器定位刚保存的文件（Linux 打开所在目录）。
- 录像使用 ffmpeg 的 wallclock 时间戳，低光下相机自动降帧也不会导致播放速度异常。

## 条形码 / 二维码

已经接入自动检测，不需要手动画框：

1. **检测/识别**：`vision::decode` 使用 [zxing-cpp](https://crates.io/crates/zxing-cpp) 识别 Code 128 / Code 39 / Code 93 / EAN-13 / EAN-8 / UPC-A / UPC-E / ITF / Codabar / QR；左侧栏的扫码设置面板可以逐个开关码制，把检测限制到具体格式，也可以完全关闭。
2. **旋转框**：上游返回四角坐标，`Detection.quad` 保存归一化四角框，UI 用描边路径绘制绿色旋转框。
3. **低清晰度**：开启 `return_errors`；上游能找到候选位置但解不出内容时，只画黄色候选框、不显示文本。找不到就返回空，避免假 ROI。
4. **数据流**：`VisionWorker` 独立线程分析，结果随 `CameraSnapshot.detections` 交给 UI（不写回 `Frame`，因为分析可能落后于当前画面）；重叠的重复框/候选框会先合并，UI 再在条码长边上方或下方绘制识别内容（空间不足时换边，并夹在画面内）；长文本在当前画面可用宽度内尽量单行显示，超出才换行（最多 6 行）；文字和底色框沿长边旋转，底色严格包住文字并在框内居中。标签会避开所有检测框，保持固定间距；两侧都被占用时跳过标签，而不是遮住框线。
5. **坐标**：`Detection.rect` 是裁剪到 0..1 的轴对齐外接框；`Detection.quad` 是实际旋转四角框，边缘点可能略超出 0..1，由 Canvas 绘制时裁剪。

用真实相机验证各码制时，可以打开 [`docs/index.html`](docs/index.html)：
单文件离线样本页，覆盖全部支持的条形码与二维码（生成方式见 `examples/barcode-page/README.md`）。

测试覆盖：

- `tests/barcode_decode.rs` 使用真实 Code 128 图片（`tests/fixtures/code128.png`）验证端到端识别；
- 把条码缩小后嵌入 1280×720 画面，验证小目标识别；
- 旋转 90° 后验证返回四角框是倾斜的，而不是横平竖直；
- 极小/模糊条码不产生覆盖大半画面的假 ROI；
- 快速定点缩放下条码/二维码仍能解码（`tests/barcode_decode.rs` 覆盖 Code 128 与大于 2560 画面中的 QR）；
- `src/capture/decode.rs` 覆盖 MJPEG BGRA 直出、YUYV/NV12/GRAY/RAWBGR/RAWRGB 通道顺序/零尺寸校验，以及损坏/空 MJPEG 帧处理；录像测试覆盖共享帧队列、MJPEG 缓冲回收与各编码器参数；预览测试覆盖 staging 复用/尺寸上限、缩略图几何刷新、降采样后截图仍为全分辨率、旧会话 generation 过滤与失败重试调度；worker 测试覆盖分阶段多码缓存、epoch 重置、深扫推进、panic 回收与环境变量解析；
- `domain/camera.rs` 的单元测试覆盖格式组合规则，`domain/frame.rs` 覆盖帧布局校验，
  `domain/metrics.rs` 覆盖历史窗口；`src/app/registry.rs` 的单测覆盖设备发现差量，不依赖硬件或 UI。
- `tests/consistency.rs` 校验中英文文案 key 树、代码里的字面量 `t!` key、
  README 架构树中的源文件列表、语言枚举与 locale 文件、模块依赖方向是否一致；
  `domain/control.rs` 的单测校验动态控制项 key，防止文档、文案与分层漂移。

## 已知限制

- 格式选择默认优先 MJPEG 与可用分辨率；切换格式时会先停止流再重新打开，部分驱动仍可能拒绝某些组合。
- 相机控制项由 nokhwa/驱动决定；未暴露的曝光、对焦等参数无法调节。
- macOS 发布包使用 `cam4u.app` + `Info.plist` 申请相机权限；未做 Developer ID 签名/notarization，首次打开可能需要在系统设置中手动允许。
- 每帧仍在 CPU 上解码（Linux 采集已按 `bytesused` 零拷贝借用、MJPEG 直接 BGRA，但 4K MJPEG 仍占 CPU；解码后的最终帧缓冲每帧独立分配一次并由 `Arc` 共享）；相机数量很多或分辨率很高时可考虑 GPU 解码/上传。
- 录像的 `CAM4U_FFMPEG_ENCODER` 只做显式选择并统一校验（非 UTF-8/未知值报错，包括 MJPEG 启动 copy 时），不探测 ffmpeg 是否支持；硬件编码器不可用时会在开始录像或写入阶段报错，不会自动回退 `libx264`；VAAPI 固定使用 `/dev/dri/renderD128`。
- 预览只使用 gpui-fast `DynamicTexture`；创建/更新失败保留旧纹理（若有），仅在尚无纹理时留空，并调度重试（16ms 起步、连续失败指数退避至 1s）；不提供 `RenderImage` 回退。分阶段识别的多码/候选结果以完整扫描周期（默认 250ms）刷新；完整扫描与深度扫描从完成时刻重新计时；深度扫描固定 2s，会运行全部三个二值化器并合并结果。
- Linux 的 `frame_raw` 零拷贝采集使用打开/切换格式时缓存的元数据，并要求定长格式紧致排列（`bytesused == width × height × 字节数`）；带行对齐 padding 或静默改格式的驱动不在当前支持范围内（会被长度校验拒绝，需要重新打开格式）。
- 测试基准中的“9~10ms”等数字来自单核合成画面实测，实际耗时随 CPU、分辨率和画面内容变化；debug 构建的依赖未优化，不具参考性。
- 低分辨率/强模糊条码可能完全检测不到，或只能返回候选框；优先提高分辨率、曝光和对焦，而不是继续堆图像算法。

## 许可证

本项目使用 [Apache License 2.0](LICENSE)。
