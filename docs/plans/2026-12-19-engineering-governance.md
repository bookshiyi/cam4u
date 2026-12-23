# 工程治理（第二轮）：正确性、生命周期与发布门禁（2026-12-19）

> 后续变更（2026-12-23）：设置文件为迁移现有用户数据保留 v1 读取兼容并写入 v2；
> #42 性能优化后快照会话归属改为单调 generation（`SnapshotMailbox.generation`），
> 取代本文当时“不新增 generation 状态”的决定。当前实现与决策见
> `2026-12-23-engineering-governance.md`。

分支：`chore/engineering-governance-2`（基于 `main@05f3bd7`）
范围：全仓库（Rust / GPUI 桌面应用 + 发布链路）。目标仍是减少概念、状态与兜底，
让失败可见、行为确定，并用自动化门禁防止已确认的问题复发。

## 0. 基线与证据

在 `main@05f3bd7` 上真实执行：

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | 通过 |
| `cargo clippy --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --all-targets --locked` | 通过 |
| `bash .github/packaging/verify/verify-inputs.sh` | 通过（本机缺少 `pwsh`，PowerShell 语法检查被明确标记为 SKIPPED） |
| `cargo run --locked --example probe` | 枚举到真实相机与支持格式 |
| `cargo run --locked --example detect` | 识别镜头前二维码并写出 overlay |

三份独立只读子代理审查（架构/依赖、正确性/资源、安全/构建/测试/文档）的结论已合并；
P0 未发现。以下只列出本轮确认并处理的项，以及明确暂缓的项。

## 1. 统一架构决策

分层与依赖方向保持不变：`domain -> capture/platform/vision -> ui -> app`；
本轮不引入新抽象层、不新增运行时依赖，优先用现有类型与第一方能力收敛：

1. **一次快照只在其携带新帧时参与扫码观测**。`CameraMailbox` 的 `frame`/`detections`
   语义不变；`Cam4uApp` 用 `snapshot.frame.is_some()` 作为“有新画面”的边界，
   避免错误/提示唤醒重放旧检测。
2. **快照归属用会话邮箱身份校验**。异步快照任务携带创建时的 `Arc<CameraMailbox>`，
   `apply_snapshot` 只有当前 `sessions[id].mailbox()` 与之相同才应用，不新增 generation 状态。
3. **资源收尾必须有界**：
   - ffmpeg 子进程所有权留在 `FfmpegRecorder`，写线程只持有 stdin；收尾轮询子进程并用
     统一超时强制 kill，再 join 写线程。
   - 相机 reaper 保留独立线程，但 UI 侧增加超时回调：超时后解除 `reaping` 锁定并提示，
     不把设备状态永久锁死在“回收中”。
4. **安全边界按文档执行**：`CAM4U_UPDATE_MANIFEST` 运行时/构建期覆盖只在 debug 构建
   生效；release 完全忽略这些环境变量，只使用内置官方更新源。
5. **格式/导出行为与预览一致**：overlay 在上下两侧都碰撞时跳过标签（不再压住检测框）。
6. **发布清单必须覆盖期望归档集合**：`verify-release-state.sh` 与 `verify-manifest.py`
   都以 `targets.json` 为唯一真源校验资产集合、`sha256:` 前缀与精确 `notes_url`。
7. **门禁复用已有实现**：`self_update` 归属复用通用 crate 扫描器；新增 domain 禁止依赖
   `nokhwa` / `gpui_kit` 的检查。

## 2. 问题清单与处置

### P1（本轮修复）
- **A. 陈旧检测导致重复扫码事件**（正确性）：
  `CameraMailbox::take()` 不清空 `detections`，空帧/错误唤醒时 `apply_snapshot` 仍调用
  `observe_snapshot`；超过 2s 去重窗口后会把旧结果当成新事件写入日志/Webhook。
  先写失败测试，再在应用层以“有新帧”为观测条件。
- **B. release 更新源可被环境变量覆盖**（安全）：
  `runtime_manifest_override()` 复用了 `updates_enabled()`（release 下恒真），并可绕过
  渠道校验；第二轮审查进一步指出 `CAM4U_UPDATE_DEV=1` 仍是 release 入口，构建期
  `option_env!` 覆盖也未门控。现在 debug 之外完全忽略运行时与构建期覆盖，补单测。
- **C. 录像收尾无超时可永久阻塞**（可靠性）：
  `FfmpegRecorder::finalize/discard/Drop` 的 `join()` 与 `child.wait()` 没有上界；
  改为子进程留在 recorder 内、统一超时强杀，补超时单测；create 失败清理残留文件。
- **D. 相机 reaper 超时**（可靠性）：
  `camera.frame()` 阻塞时 `reaping` 集合永久保留；UI 侧超时回调解除锁定并给 warning。
- **E. 发布清单缺少期望资产覆盖校验**（发布正确性）：
  `latest.json` 缺平台时 `verify-release-state` 可能判 `complete`；两处脚本改为集合断言。

### P2（本轮修复）
- **F. 旧会话快照串入新磁贴**：邮箱身份校验。
- **G. 格式切换收尾失败误置 `RecordingState::Idle`**：失败保留 `Error`。
- **H. 扫码采集线程/指标线程启动失败不可见**：采集线程失败进入通知；指标线程失败记录
  明确 warning（不新增复杂重试）。
- **I. overlay 两侧都碰撞仍画标签**：改为跳过，与预览和 README 一致，补测试。
- **J. JPEG 截断遇 EXIF 缩略图会截断正文**：按 JPEG marker 解析到主图 EOI，补合成测试。
- **K. 依赖门禁缺口**：`self_update` 复用通用扫描器；domain 禁止 `nokhwa`/`gpui_kit`。
- **L. 死 API**：删除仅测试调用的 `save_update_channel`；`MetricsHistory::is_empty` 保留为
  `len` 的标准集合配对（clippy `len_without_is_empty`）。

### P3（文档/清理）
- 更新 README 的 YUYV 解码描述、`verify-inputs` 的 SKIPPED 语义、一致性测试覆盖描述。
- 清理治理计划中已不存在的 `resolve_log_path` 说明。

### 明确未处理（记录原因）
- 第三方 Actions 固定到 commit SHA / 发布环境审批：涉及仓库侧规则集与外部 SHA 校验，
  且 `dtolnay/rust-toolchain@stable` 需要选择固定工具链策略；不在本轮机械改动，
  保留为发布链下一步安全项。
- `verify.yml` 中 secrets 与早于 tag 校验的脚本同 job：需要拆分发布 workflow 并配合
  GitHub Environment；无仓库设置访问权限，暂不单方面改发布编排。
- Webhook 线程 panic 的 UI 通知：当前无已知 panic 路径，需要扩展 `ScanOutcome` 语义；
  本轮先保留日志与 `worker_dead` 检测，列入后续。
- UI 线程克隆整帧像素：与 `RenderImage` 所有权/`Frame` 表示强相关，需要性能基准支撑，
  不凭推测做数据表示大改。
- `tracking-allocator` 组 ID 4096 上限：触发需要累计数千次重试/热插拔；无锁计数器替换
  会引入全局锁开销，需要单独设计。
- `CameraCommand` 无界通道与更新重启与录像的竞态：需要产品语义/可注入相机抽象，
  不做无测试支撑的大改。
- `test_service` 细节、`open_append` O_NOFOLLOW、vendor/nokhwa 全树哈希：列为后续加固。

## 3. 实施顺序（每步独立可验证）

1. TDD：陈旧检测观测条件（A）+ 邮箱身份校验测试（F）。
2. TDD：release 更新覆盖门控（B）；overlay 碰撞跳过（I）；JPEG marker 解析（J）。
3. TDD：ffmpeg 收尾超时与失败清理（C）；reaper 超时（D）；录制状态（G）。
4. 启动失败可见（H）；门禁（K）；死 API（L）。
5. 发布脚本清单完整性（E）+ 手工 fixture 验证。
6. 文档（P3）与全量门禁、真实相机复验、第二轮独立审查、PR/CI/合并。

## 4. 验证结果

以下为实际执行结果（不是声明）：

- `cargo fmt --all --check`：通过。
- `cargo clippy --all-targets --locked -- -D warnings`：通过。
- `cargo test --all-targets --locked`：通过（lib 328 passed / 1 ignored；全部集成测试通过）。
- `cargo build --all-targets --locked`：通过。
- `bash .github/packaging/verify/verify-inputs.sh`：通过；本机缺少 `pwsh`，PowerShell 语法检查明确标记 SKIPPED。
- `cargo run --locked --example probe`：枚举真实相机与格式。
- `cargo run --locked --example detect`：识别镜头前二维码并生成 overlay。
- `cargo test --locked --lib app::scan_log::tests::real_cameras_log_visible_codes_once -- --ignored --nocapture`：3 台真实相机各产出 1 条事件（去重后 3 条）。
- 发布脚本 fixture 验证：`verify-manifest.py --manifest-only` 接受由 `gen-update-manifest.py` 生成的完整清单，拒绝缺资产、非 `sha256` hex、错误仓库 URL 与外部 `notes_url`；`verify-release-state.sh` 用 mock `gh`/`curl` 对完整发布返回 `complete`、缺清单资产返回 `repair`。

## 5. 已执行的两轮独立审查

- 第一轮：3 个只读子代理分别审查架构/依赖、正确性/资源生命周期、安全/构建/测试/文档；发现全部汇总后统一决策。
- 第二轮：2 个只读子代理审查本轮 diff 与全仓库交互，提出 1 项 P1 与若干 P2/P3；已修复并复核。

## 6. 本轮遗留与风险

- 第三方 Actions 固定 commit SHA、发布 workflow 拆分 secrets job、GitHub Environment/tag 规则集：需要仓库侧设置与上游 SHA 验证，保留为发布链后续项。
- Webhook 线程 panic 的 UI 通知、UI 线程整帧 PNG 图片克隆、`tracking-allocator` 组 ID 上限、无界命令通道、更新重启与录像竞态、测试服务细节、`open_append` 符号链接与 vendor/nokhwa 全树校验：已在审查中记录，未在本轮无基准/无接口支撑下大改。
- 自动化发布脚本回归 fixture 目前通过本地验证脚本执行，尚未固化为 CI 中的独立测试；`verify-release-state.sh` 完整状态检查仍按设计允许线上存在额外历史资产。
