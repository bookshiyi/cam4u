# 工程治理（第三轮）：系统性收敛与证据复核（2026-12-23）

范围：全仓库（Rust/GPUI 桌面应用 + 发布链路）。基于 `9ab2b9d`（#42 性能优化合并后），
目标仍是减少概念、重复实现与隐式状态，让失败可见、行为确定，并补齐可自动化的门禁。

## 0. 基线与验证

修改前真实执行：

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | 通过 |
| `cargo clippy --all-targets --locked -- -D warnings` | 通过 |
| `cargo test --all-targets --locked` | 首次全量运行 1 项异步测试超时（`pipeline_forwards_frame_only_when_include_scan_image_enabled`，并行负载下等待 5s 仅收到 1/2 事件）；单独重跑通过；见下文测试稳定性修复 |
| `bash .github/packaging/verify/verify-inputs.sh` | 通过（本机缺 `pwsh`，PowerShell 语法检查明确打印 SKIPPED） |

修改后真实执行见第 4 节。

## 1. 审查方式

- 3 个只读子代理分别审查：架构/模块边界、正确性/资源生命周期、构建/测试/文档/依赖。
- 主代理独立逐段核查 `app` / `capture` / `domain` / `vision` / `webhook` / `settings` /
  `test_service` / 发布脚本与门禁，并统一决策、实施与复验。
- P0 未发现；以下区分确定问题、已处理项、已确认但本轮不处理项与不确定性。

## 2. 统一架构决策

分层方向保持：

`domain -> capture/platform/vision/ui/label_layout/overlay -> app`

1. **标签几何单一来源**：新增纯几何模块 `src/label_layout.rs`，统一预览
   （`app/detection_label.rs`）与导出叠加（`overlay.rs`）的标签旋转角、四角框、
   分离轴碰撞检测和上下避让放置。两层只保留各自的排版/绘制参数；`LabelArea`
   统一表示可用画面区域（预览使用整帧，导出使用 margin 内缩）。`overlay` 与
   `app` 的允许依赖表、`lib.rs` 分层文档、README 架构树同步更新。
2. **截图与 Webhook 共用图片管线**：`app/actions.rs` 不再保留无检测时的
   `image::save_buffer` 分支，统一调用 `overlay::annotated_png`；仅保留共享的
   原子临时文件写入与错误映射 helper。
3. **扫描周期从完成时刻计时**：`analyze_staged` 在完整扫描返回后记录
   `last_full_scan`；`advance_deep_scan` 在深度扫描完成后记录 `next_deep_scan`。
   避免慢机器上扫描耗时超过周期时形成背靠背全量/深度扫描反馈环。
4. **预览重试有上界**：`PreviewRetry` 保留单槽合并，增加连续失败退避
   （16ms 起，指数增长至 1s）；渲染路径不再需要重试时重置退避计数。失败仍保留
   旧纹理/暂存字节，持续失败只记录首次错误，不再以 60Hz 无限唤醒重渲染。
5. **更新提示不静默丢弃**：`UpdateModel::queue_prompt` 在当前提示仍打开时保存
   最新待展示提示；当前提示结束后下一帧展示，避免多窗口/切换渠道时提示丢失。
6. **配置边界校验保留在公共 API**：`settings` / `ScanPipeline` / `Webhook`
   各自构造入口仍校验 URL。评估过引入“已校验配置类型”统一传递，但会为内部调用
   新增类型与转换层，且现有回滚测试依赖“写盘→启动 worker→失败回滚”顺序；本轮
   不引入新抽象，保持每层入口失败可见（见未处理项）。
7. **不机械抽取预览重采样双实现**：`util.rs` 的 `resize_gray`/`resize_bgra`
   位于性能热路径，现有数值对比测试覆盖；没有 release 基准前不做泛型合并以免
   改变向量化/性能特征（见未处理项）。

## 3. 问题清单与处置

### P0

无。

### P1（确定但涉及仓库外/上游，未在本轮机械修改）

- **第三方 Actions 未固定 commit SHA**：所有 workflow/composite action 使用
  `@vN`/`@stable`，包括持有 AUR SSH key、WinGet token、MS Store secret 的发布
  job。修复需要上游 SHA 核验；且 secrets/Environment 需要仓库侧设置。前一轮已
  记录，本轮维持不未经核验写入 SHA，保留为发布链最高优先级安全项。
- **发布工具下载完整性**：appimagetool 无校验和/固定 continuous runtime；
  actionlint/nfpm 的 checksums 与 tarball 同源；PyYAML 未固定版本。需要引入可信
  上游摘要/版本锁定，本轮未联网核验，不凭猜测填写哈希。

### P2（本轮已修复）

- **Nightly 绕过所有门禁**：`.github/workflows/nightly.yml` 在构建前新增
  `verify`（`mode: ci`）与 `check`（lint+test）reusable workflow，`build`
  `needs: [gate, verify, check]`；仅 `build == true` 时执行。
- **CI 中 PowerShell/PyYAML 跳过仍绿**：`verify-inputs.sh` 在 `CI=true` 时对任何
  `SKIPPED` 直接失败；本地仍保留明确的 SKIPPED 提示。已用本地 `CI=true` 执行验证
  返回失败。
- **标签放置/碰撞算法双份维护**：预览与导出各约 180 行相同几何实现，容易漂移；
  抽出 `label_layout` 单一实现，现有预览与 overlay 放置测试全部通过。
- **截图 PNG 两条编码分支**：统一走 `overlay::annotated_png`，删除无检测特判、
  `swap_red_blue` 分支与 `image_write_issue`。
- **慢机背靠背完整/深度扫描**：计时改为完成时刻，测试改为断言从完成时刻起的
  区间。
- **预览纹理持续失败 60Hz 重试**：加入退避到 1s 与成功/无需重试时重置。
- **更新提示并发丢失**：`prompt_open` 时新提示不再被丢弃；补纯逻辑单测。
- **测试在并行负载下等待过短**：`wait_for_events` 截止从 5s 调整为 15s，覆盖
  首次系统字体加载/PNG 编码排队；修改后全量测试稳定通过。
- **`overlap_coefficient` 重复**：移到 `NormalizedRect::overlap_coefficient`，
  `domain::scan` 与 `vision::decode` 共用。

### P3（本轮已修复）

- 删除 `SnapshotWake::mark` 中恒为真的 `should_replace` 防御分支；不同代次通过
  不同 key 并存，旧代不会覆盖新代。
- 删除 `CameraTile::release()` 及其唯一调用：`remove_camera` 随后立即丢弃磁贴，
  清理职责已由 `PreviewState::drop` 承担。
- 删除无生产调用的 `ControlInfo::is_default` / `ControlInfo::value_label` 及旧测试，
  保留 `ControlKind::current_value` 并测试实际使用行为。
- `app::registry` 收回为 crate 内部模块；删除与 `src/app/registry.rs` 单测重复的
  `tests/camera_registry.rs`，README 覆盖说明同步。
- 抽取 `tests/common/mod.rs` 共用源码扫描的 raw string/字符字面量跳过逻辑，消除
  `consistency.rs` 与 `dependency_policy.rs` 的重复实现。
- 打包脚本固定临时路径改为 `mktemp`：`package-deb-rpm.sh` 使用独立 stage 根目录，
  `install-appimagetool.sh` 使用唯一临时文件，避免共享主机 symlink/覆盖风险。
- 文档漂移：README 补全 Linux 更新提示的 GPUI 兜底说明、CI 跳过即失败语义、
  Linux `frame_raw` 紧致排列已知限制；历史计划顶部补充被后续实现取代的说明
  （设置 v1 读取兼容、快照 generation、预览退避/扫描计时/共享渲染路径）。

### 已确认但本轮未处理（含原因）

- **卡死相机 reaper 超时后的旧线程占用（P2）**：驱动阻塞在取帧/关闭时，超时解除
  `reaping` 后允许新会话可能短暂并存旧设备句柄。上一轮明确选择“超时解除锁并提示”
  以避免永久锁死；需要可取消的帧读取或产品级强制重试语义，不在本轮无测试支撑下
  反转该决策。
- **Linux `frame_raw` 丢失逐帧元数据与 stride padding（P2）**：vendor 的
  `frame_raw` 只返回 `bytesused` 截断字节，不携带 `bytesperline`；当前定长格式
  要求紧凑排列。已在 README 记为已知限制；完整修复需要扩展 vendored bindings
  元数据接口和带 stride 解码，并需真实/模拟驱动验证。
- **预览降采样在 UI 线程执行且 scratch 高水位保留（P2/P3）**：4K 每相机
  `ResizeScratch` 可达数十 MB，UI 线程缩放/上传延迟需 release 基准。移动线程或
  缩容策略会改变所有权/吞吐，留待基准设计与实测。
- **`Cam4uApp` 每相机状态分散多张 map（P2）**：`sessions` / `reaping` /
  `preferred_formats` / `pending_retries` / `preference_fix_pending` /
  `session_generations` / `control_sliders` 的一致性靠集中 insert/remove；重构为
  单一 entry 会牵动 GPUI 测试构造与 `preferred_formats` 有意保留语义，本轮记录
  为主要后续架构项。
- **配置真源与多层校验（P2）**：见架构决策 6；当前各边界校验是 fail-fast 的
  显式契约，未新增配置类型层。
- **Webhook 配置/启动失败与 UI 通知（P3）**：无已知 panic 路径，仍保留日志与
  `worker_dead` 检测；UI 通知策略需要产品语义。
- **发布脚本 fixture 回归未进 CI（P2）**：需要 mock `gh`/`curl` 与合成 `dist/`
  资产测试框架，工作量较大，本轮未在无网络依赖验证下仓促加入。
- **依赖漏洞/许可证审计门禁缺失（P2）**：需要 `cargo deny`/`cargo audit` 策略与
  允许列表决策，且依赖数据库更新需要网络策略。
- **Rust 工具链浮在 `stable`、MSRV 未单独验证（P2/P3）**：需要固定工具链策略与
  升级节奏；当前本机版本 1.100.0 与 `Cargo.toml` 一致，但 CI 未固定。
- **`VisionWorker` 在 `catch_unwind` 之外 panic 的 busy 状态（P3）**：未发现现实
  panic 路径；需要 worker death 状态语义，暂留观察。
- **`util.rs` 两个重采样实现重复（P3）**：性能热路径，需基准保障向量化后再合并。
- **`tests/dependency_policy.rs` 与 `tests/consistency.rs` 其余源码解析器重复**：
  仅抽取了确定相同的字面量跳过辅助，其余扫描策略不同，未强行合并。
- **`app::scan_events` 公开面**：被跨模块集成测试使用，暂保留 `pub mod`；若未来
  无外部调用可收回并迁入内部测试。

## 4. 验证

修改后真实执行：

- `cargo fmt --all --check`：通过。
- `cargo clippy --all-targets --locked -- -D warnings`：通过。
- `cargo test --all-targets --locked`：通过（lib 423 passed / 1 ignored；barcode_decode 9；
  consistency 15；dependency_policy 26；webhook_test_service 1；examples 编译通过）。
- `cargo build --all-targets --locked`：通过。
- `bash .github/packaging/verify/verify-inputs.sh`：通过；本地缺 `pwsh` 明确打印
  SKIPPED。
- `CI=true bash .github/packaging/verify/verify-inputs.sh`：按预期失败并输出
  `::error::checks may not be skipped in CI: PowerShell`（验证 CI 跳过门禁生效）。
- `verify-inputs.sh` 已覆盖 shell 语法（22 文件）、Python 编译（6 文件）、
  workflow/action YAML 解析与引用、MSIX 清单渲染、targets 映射。
- 未完成 `run-actionlint.sh`（本机联网下载固定版本长时间无响应，已终止；未将其
  视为通过）；未做真实相机/硬件回归（本轮未改采集会话/解码行为，除扫描计时与
  预览重试调度）；release 性能对比仍缺少目标硬件测量。

## 5. 遗留风险

- 发布链安全项（Actions SHA 固定、密钥 Environment/审批、工具摘要固定）仍是最
  高优先级后续工作，涉及仓库设置与上游核验，未在本轮伪造完成。
- 性能相关改动（预览线程/内存、标签几何重构）保持现有行为与测试覆盖，但未做
  release 构建下的帧耗时与内存前后对比。
- Linux `frame_raw` 对 stride padding/静默改格式驱动的限制已文档化但未实现兼容。
- 设置 v1 读取兼容是为避免现有用户配置丢失，后续若停止支持需提供明确迁移策略。
