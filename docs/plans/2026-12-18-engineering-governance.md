# 工程治理：系统性收敛（2026-12-18）

分支：`chore/engineering-governance`
范围：全仓库（Rust / GPUI 桌面应用）。目标不是风格美化，而是用更少的概念、状态与间接层
得到职责清晰、行为确定、失败可见的系统；所有删除与调整都以调用关系、数据流和测试为证据。

## 0. 基线与证据

在 `main@95a4e63` 上真实执行（非声明）：

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | 通过 |
| `cargo clippy --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --all-targets --locked` | 通过：250 passed / 1 ignored（需要真实相机） |
| `cargo run --example probe` | 枚举到 2 台真实相机（Integrated Camera、2K USB Camera） |
| `cargo run --example detect` | 真实画面识别到二维码并输出四角坐标 / overlay |

分层、fitness function（`tests/consistency.rs`、`tests/dependency_policy.rs`）已经比较完整，
因此本轮不重写架构，而是修复审查中发现的真实缺陷、消除重复路径与死 API，并把易复发约束
补成自动化检查。

## 1. 发现与取舍

编号沿用审查报告；「确定」= 有代码路径/调用关系证据。

### P0
无。

### P1（正确性/可靠性）
- **E1 视觉线程 panic 静默降级**（`src/vision/worker.rs:121-137`）：zxing 分析 panic 被
  `catch_unwind` 吞成空结果，日志只打前 3 次，UI 永远不知道扫码功能已失效。**确定**。
- **F11 `pending_retries` 在中间态被消费**（`src/app/mod.rs:352-357`）：打开失败时采集线程
  先发布 capabilities（Connecting）再发布 Error；UI 在 Connecting 快照上执行
  `remove(id)`，用户刚选的格式标记被丢弃，进入 Error 后不再自动重连。**确定**（两次独立 wake）。
- **F2 单线程 reaper 串行回收**（`src/capture/session.rs:209-220`）：任一会话 Drop 慢
  （驱动/ffmpeg 收尾）都会让其他相机的回收排队，且 `reaping` 期间无法重开。**确定**。

### P2（可靠性/数据/收敛）
- **E2/F13 扫码日志**（`src/app/scan_log.rs:185-208`、`src/app/mod.rs:321-342`）：
  写失败后每帧重试（无退避），首次提示后永久降为 debug；关闭开关不释放句柄；文件默认 0644。
  **确定**。
- **E3/E4 录像终态**（`src/capture/pipeline.rs:184-227`、`:777-805`、`src/capture/recording.rs:240-249`）：
  相机掉线/采集线程异常退出时，录像在 Drop 中收尾但用户既看不到「已保存」也看不到失败。
  0 帧录像：实测 ffmpeg 以 `Output file does not contain any stream` 失败，用户会看到
  「录像写入失败」这条内部错误，而且日志里还有 ffmpeg 的 stderr；应提前丢弃并给出准确提示。
  属于用户数据可见性/语义问题。**确定**。
- **F12 `preferred_formats` 无界增长**（`src/app/mod.rs:430-483`、`:690-694`）：
  `remove_camera` 清理了另外两张表，却没有清理它；设备以新 id 重现时旧条目永久保留。**确定**，
  但**本轮不修**：注册表只在「非出流且本轮枚举缺失」时移除设备，短暂漏扫会连带清掉用户
  为带宽问题选择的格式，正好复现该偏好要规避的失败。每条只占几十字节，保留比误删更安全。
- **F10 锁内释放整帧**（`src/capture/session.rs:96-101`）：mailbox 在持有 Mutex 时替换并释放
  上一帧（33MB 级 Vec），UI 的 `take()` 可能被 munmap 阻塞。**确定**。
- **F5 外部 crate 越层**（`src/app/update.rs:159`）：`self_update` 只应出现在 `src/update.rs`，
  但 UI 层直接调用 `restart`，且现有分层测试只扫 `crate::`，结构上发现不了。**确定**。
- **启动枚举阻塞 UI**（`src/app/mod.rs:150-157` vs `:160-166`）：首次枚举在 UI 线程同步执行，
  与同文件注释「不能放在 GPUI 主线程」矛盾；同时保留了一条只在启动使用的
  `remove_live_missing` 分支。**确定**。

### P3（复杂度/一致性）
- **F8**：`MetricsPoint`/`MetricsHistory` 是纯数据，却放在 `platform`，导致 `ui -> platform`
  的多余依赖边（`capture -> platform` 是采样器 `CameraMetrics` 的正常依赖，不在本项内）。
  **确定**。
- **D1**：ffmpeg 固定查找目录在 `candidate_dirs` 与 `search_summary` 各写一遍。**确定**。
- **vendor/nokhwa 版本漂移**：`vendor/` 与 `Cargo.lock` 的版本一致性无人校验。**确定**。
- **F14**：`src/capture/decode.rs` 三处未检查乘法，与 `frame_size.rs`/`frame.rs` 的 checked 风格不一致。**确定**。
- **T3/E6/E7**：诊断丢弃不一致：issue 溢出静默、`join` panic 被丢弃、stop 分支错误完全静默。**确定**。
- **X1 死 API**：`CameraRegistry::enabled`（仅集成测试）、`AppMetrics::default`、
  `domain/mod.rs` 的无人使用重导出、`ControlInfo::adjust`（生产 0 调用，仅测试）。
  `resolve_log_path` 虽然只做转发，但它是 `CAM4U_SCAN_LOG` 覆盖规则的测试缝
  （避免测试修改进程环境变量），评估后保留。**确定**。

### 明确不采纳 / 已验证不成立
- **F6「缩略图模式仍每帧上传整帧纹理」：不成立**。`RenderImage::new` 只是包装
  `image::Frame`（`gpui-fast-0.1.23/src/assets.rs:64-74`），GPU 上传发生在 `paint_image`；
  缩略图模式绘制的是缩略图。CPU 侧只是移动已拥有的 Vec，无额外拷贝。不改。
- **F4/F5 4K 分析/帧缓冲池**：问题真实，但收益需要实测，且改动会引入新的缓存生命周期；
  本轮不做，列入未处理项。
- **S1 `UpdateModel` / S2 `Detection` 改成和类型**：能消除非法状态，但会牵动更新对话框与
  检测/绘制/日志四处；当前没有观察到的行为缺陷。本轮不做，列入未处理项。
- **C1 `capture_loop` 拆分**：价值是让命令分支可测，但需要先有可注入的相机抽象；
  本轮不做，避免为测试引入新的 trait 层。
- **F6/HUD 与自研指标合并、更新签名、命令通道背压**：产品/密钥/语义决策，列入未处理项。

## 2. 目标状态

分层不变（`domain -> capture/platform/vision -> ui -> app`），只做两处收敛：

1. `MetricsPoint`/`MetricsHistory` 归入 `domain`；`platform` 只保留采样器。
   依赖方向变为 `ui -> domain`、`platform -> domain`。
2. `self_update` 只允许出现在 `src/update.rs`；UI 通过 `update::restart()` 调用。

运行时状态收敛：

- 每个采集会话的回收使用独立短生命周期线程（替代单线程队列 + `SessionReaper` 类型）。
- 启动只保留一条设备枚举路径：后台扫描线程启动时立即扫描一次，之后每 2 秒。
- 扫码日志：失败后 5 秒退避；成功写入后重置错误状态；关闭开关释放句柄；文件 0600。

## 3. 实施阶段（每阶段独立可验证）

### 阶段 A：P1
1. **F11**：把「是否消费 pending retry」提取为纯函数
   （`Connecting` 保留、`Streaming` 清除、`Error` 消费并重试），先写失败测试。
2. **E1**：`VisionWorker` 增加 panic 上报（60 秒冷却），采集线程取走并生成一次 warning
   `Issue`；先写冷却逻辑测试。
3. **F2**：删除 `SessionReaper` 队列与长生命周期线程，改为每次回收 spawn 一个命名线程；
   保留 `reaping` 集合与完成回调（跨相机故障隔离）。

### 阶段 B：P2 可靠性
4. **E2/F13**：`ScanLog` 增加 `retry_at` 退避、成功写重置、`close()`；Unix 下 0600
   （已有文件也收紧，chmod 失败只记 debug，避免在不支持的文件系统上把日志写死）。
   TDD：失败后窗口内不再尝试、窗口后恢复写入、关闭后重开、权限收紧。
   app 层的「一次连续失败只提示一次」是简单布尔复位，未单独单测（`ScanLog` 层已覆盖
   退避与恢复）。
5. **E3/E4**：采集循环的可变状态收进 `CaptureRuntime`（扫码码制 + 录像），
   `run()` 在正常/错误/panic 退出时统一 finalize 并上报；0 帧录像在 finalize 前丢弃，
   发 warning 并删除空文件（避免暴露 ffmpeg 内部错误）。真实相机验证见第 6 节。
6. **F10**：mailbox 在锁外释放旧帧。F12 评估后不清理偏好（理由见发现项）。
7. **启动枚举**：删除 `Cam4uApp::new` 的同步 `list_cameras` 与 `apply_scan` 的
   `remove_live_missing` 参数；扫描线程先扫一次再进入 2 秒循环。枚举线程 panic 时
   向 UI 发送一条 `Enumerate` 错误，使故障可见。首帧在首扫返回前会短暂显示
   “未发现相机”（<200ms），接受这个代价以换取不阻塞首帧。

### 阶段 C：架构与门禁
8. **F5**：`update::restart()` 封装 `self_update`；在 `tests/dependency_policy.rs` 增加
   「`self_update` 只能出现在 `src/update.rs`」的静态检查。
9. **F8**：`domain/metrics.rs`；更新导入与 `tests/consistency.rs` 的 ALLOWED 表、README 架构树。
10. **P3 清理**：死 API、ffmpeg 目录单一来源、decode checked_mul、诊断日志一致性；
    补充 vendor 版本守卫测试。
11. **CI 门禁**：在 `ci.yml` 增加顶层 `ci-gate`，聚合 verify/check/build；被调用
    workflow 的 summary 在上游失败时不会运行，放在 caller 才能保证失败可见。
    已核对 GitHub API：仓库当前 **未配置 branch protection**，因此不需要迁移
    required check；该 job 可供后续开启保护时直接使用。

### 阶段 D：文档与交付
12. 更新 README 的既有漂移（架构树与路径、测试列表、发布资产、AUR 架构限制、
    action 版本、docs/index 入口、本地命令依赖），并补充本轮新增的用户可见提示
    （0 帧录像、识别线程 panic、扫码日志失败退避与文件权限）。
13. 全量门禁 + 真实相机运行验证 + 两轮独立子代理审查 + PR/CI/合并。

## 4. 测试清单（新增/修改）

- `src/app/mod.rs` 或 `actions.rs`：pending retry 三态转换。
- `src/vision/worker.rs`：panic 上报冷却。
- `src/app/scan_log.rs`：写失败退避、恢复、错误状态复位；关闭句柄后重开。
- 录像终态：真实相机集成验证（临时 example，运行后删除），见第 6 节。
- `tests/dependency_policy.rs`：`self_update` 只出现在 `update` 模块；vendor/lock 版本一致。
- `src/capture/ffmpeg.rs`：查找目录与错误文案共用同一来源。
- `tests/consistency.rs`：分层表随 metrics 迁移更新；README 文件检查改为**完整相对路径**
  （能发现移动/重复），模块检查改为双向集合比较并增加解析器自测；locale 目录必须
  反向映射到 `Language::ALL`。
- 删除：`tests/domain_rules.rs`（两条断言分别与 `frame.rs` 单测重复、以及只测试死 API
  `ControlInfo::adjust`）。

## 5. 风险与回滚

| 改动 | 风险 | 缓解 |
| --- | --- | --- |
| 回收改独立线程 | 线程数上升（相机数级） | 线程短生命周期；失败时记录并立即完成回调 |
| 录像统一收尾 | 可能重复 finalize | 复用 `finalized` 幂等标志；仅在 recorder 仍存在时执行 |
| 启动异步枚举 | 首帧短暂显示“未发现相机” | 扫描线程立即扫描；失败/panic 复用 `auto_refresh` 提示 |
| 扫码日志退避 | 失败时延迟记录 | 仅失败后退避，成功后立即恢复 |
| metrics 迁移 | 导入遗漏 | 编译器 + consistency 测试 + README 文件清单测试 |

回滚：每个阶段一个提交，可单独 revert；不涉及数据格式（除日志文件权限，向后兼容）。

## 6. 已执行的运行时验证

> 本节是人工/硬件验证记录：多相机、录像和扫码日志结果依赖真实相机与临时脚本，
> 无法从仓库直接复现；扫码可用下方 ignored 测试复现。

- `cargo run --example probe`：枚举到 2 台真实相机；`cargo run --example detect`：
  从真实画面识别出二维码并输出四角坐标。
- 运行应用（`RUST_LOG=cam4u=info`）：4 台相机（Integrated / 2K USB / HIK / USB Video）
  同时出流，说明启动异步枚举与多相机会话正常。
- 扫码：`cargo test --locked --lib app::scan_log::tests::real_cameras_log_visible_codes_once -- --ignored --nocapture`：
  3 台相机识别同一二维码，去重后写入 3 条 JSONL。
- 录像：临时 example 启动会话、录制 2 秒后直接丢弃会话；录像被上报并落盘
  （7.3 MB，ffprobe 可读）。立即开始/停止的 0 帧录像被删除并产生
  「recording was empty」提示。

## 7. 验证

每阶段：`cargo fmt --all --check`、`cargo clippy --all-targets --locked -- -D warnings`、
`cargo test --all-targets --locked`。交付前额外：
`bash .github/packaging/verify/verify-inputs.sh`、`cargo build --all-targets --locked`、
真实相机运行（多相机预览、扫码、复制、截图、录像、禁用/启用、退出）。
