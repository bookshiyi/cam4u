# 扫码事件管线：单生产者 + 本地日志 / Webhook 两个消费者

> 历史设计记录：设置面板现已改为独立设置窗口，设置文件为 v2 并包含 `webhook_enabled` 总开关；为迁移现有用户数据，加载仍兼容读取 v1 文件并统一写回 v2。当前实现以源码与 README 为准。

日期：2026-12-18
分支：`docs/scan-api-design`
状态：已完成

## 背景

`origin/main` 的 `#36` 把扫码去重升级成了按相机物理目标跟踪：

- 目标记住已解码身份、框位置、`last_seen` / `last_decoded`；
- 黄框（未解码 ROI）按空间一对一续命已有目标；
- 支持移动、短暂丢框、多目标隔离、同位置身份替换。

但这份能力目前嵌在 `ScanLog::observe` 里，和 JSONL 写盘、写失败退避耦合，只在
「扫码日志」开关打开时运行。与此同时，外部 Webhook 分支里 `ScanLog` 和 `Webhook`
各自持有一份旧的 2 秒键值去重状态，两边独立判断「是不是新的一次扫码」。

本计划把架构调整为「一个生产者，两个消费者」：

```
CameraSnapshot.detections
   │
   ▼
ScanProducer（ScanTracker：复用 #36 空间跟踪 + 统一事件时间戳）
   │  只产出本帧新出现的已解码目标 ScanEvent[]
   ├──────────────► ScanLog（JSONL 追加 + 失败 pending 重试）
   └──────────────► Webhook（有界队列 + HTTP POST + 可选 ROI 标注图片）
```

消费者只负责投递，不再各自去重；同一帧新产生的事件在两个出口之间内容与时间戳一致。
消费者单独启用/切换 URL 时的重放只发给该消费者，并使用重放时刻作为事件 `time`。

## 设计

### 1. 领域层目标跟踪：`src/domain/scan.rs`

保留 `ScanEvent` / `ScanImage` / `ScanKey` 共享 schema，删除旧的
`ScanDeduper`（`HashMap<ScanKey, Instant>`），替换为从 #36 抽出的
`ScanTracker`：

```rust
pub struct ScanTracker { window: Duration, targets: Vec<Target> }

impl ScanTracker {
    pub fn new(window: Duration) -> Self;
    pub fn clear(&mut self);

    /// 观察一帧整批检测（含黄框 ROI），返回本帧新出现的已解码目标。
    pub fn observe(
        &mut self,
        camera: &CameraId,
        detections: &[Detection],
        now: Instant,
    ) -> Vec<ScanKey>;

    /// 当前仍活跃的、属于指定相机的已解码目标；用于消费者重新启用时重放。
    /// 会按 `now` 清理过期目标。
    pub fn active_decoded(&mut self, camera: &CameraId, now: Instant) -> Vec<ScanKey>;

    /// 相机移除/禁用时清掉该相机目标，避免同一 id 重连沿用旧状态。
    pub fn remove_camera(&mut self, camera: &CameraId);
}
```

跟踪规则沿用 #36：

- 窗口内目标清理与 `touched` 重置；
- 已解码检测按相同 identity + 空间得分匹配已有目标，一对一刷新；
- 同帧重复解码结果去重；
- 新目标解码成功或已跟踪目标移动到旧身份位置后，退役与其实际重叠且本帧未
  在附近独立出现的旧身份目标（同身份检测需空间匹配，重叠的新目标自身 ROI 不算旧目标存活）；
- 黄框按全局得分降序一对一续命未被已解码结果占用的目标；
- 重叠系数 >= 0.1 或中心距离 <= 0.25。

写盘失败不再影响目标是否登记：生产者只负责判断「这是一次新扫码」。

### 2. 应用层生产者：`src/app/scan_events.rs`

`ScanProducer` 持有 `ScanTracker`，负责在应用层统一生成事件：

```rust
pub struct ScanProducer { tracker: ScanTracker }

impl ScanProducer {
    pub fn new() -> Self;
    pub fn clear(&mut self);

    /// 观察一帧，返回新事件；整批共用同一个 RFC 3339 时间戳。
    pub fn observe(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detections: &[Detection],
        now: Instant,
        at: DateTime<Local>,
    ) -> Vec<ScanEvent>;

    /// 返回该相机当前活跃的已解码目标事件（用于开关/换 URL 后的重放）。
    /// 重放事件时间使用本次传入的 `at`；按 `now` 过滤过期目标。
    pub fn active_events(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        now: Instant,
        at: DateTime<Local>,
    ) -> Vec<ScanEvent>;

    /// 相机移除时清掉该相机目标。
    pub fn remove_camera(&mut self, camera: &CameraId);
}
```

### 3. 消费者重构

#### `ScanLog`（`src/app/scan_log.rs`）

- 删除 `ScanDeduper` 及所有键值去重逻辑，只接收生产者事件。
- `deliver(events: &[ScanEvent], now: Instant) -> io::Result<usize>`：
  - 入站事件追加到有界 pending 队列；
  - 退避期内返回 `Ok(0)`；
  - 到达重试时间后按顺序写盘，失败则保留未写事件、关闭句柄并重新退避；
  - 返回本次真正写出的条数。
- `close()` 关闭句柄并清空 pending/退避（关闭开关后不再补写旧事件）。
- JSONL v1 字段与权限、转义行为保持不变。

#### `Webhook`（`src/webhook.rs`）

- 删除 `ScanDeduper` 及 `record_detections` / 内部去重。
- 新入口 `publish_events(events, detections, frame) -> usize`：
  - `events` 为空直接返回；
  - 队列满/关闭只影响 Webhook；
  - 保留批次共享同一份 job 内 `PendingImage`、128MB 图片预算降级、后台 PNG 编码与 overlay；
  - `set_url` 仍清空旧队列、切换 epoch，并增加 `is_active()` 供 App 判断
    disabled → active 的恢复；不再重置共享跟踪器；
  - 发送线程在编码前与每条事件发送前都检查 epoch/closed，切换 URL 或关闭后丢弃
    在途批次剩余事件；
  - `set_url` 入口复用 `settings::validate_webhook_url` 校验 URL。
- 保留 `set_url` 空字符串关闭、`disabled()` 恢复、错误不重试等语义。

### 4. 管线编排与重放语义

新增 `src/app/scan_pipeline.rs::ScanPipeline` 持有生产者、日志、Webhook 与两个消费者
各自的待重放相机集合（`log_replay` / `webhook_replay`）。`Cam4uApp` 只把快照和配置变化
传给管线，不再直接管理这些状态：

1. 仅当日志开启或 Webhook URL 非空时，`observe_snapshot` 观察一次整批检测（含 ROI）。
2. 生产者给出本帧 `new_events`。
3. 对日志消费者：若该相机在 `log_replay` 中，改用 `active_events`（覆盖当前所有可见已解码目标）并移除标记；否则用 `new_events`。
4. 对 Webhook 消费者同理使用独立的 `webhook_replay`，并传入快照的 `detections` 与可选 `frame`。
5. 两个消费者互不影响，同一帧新事件时间来自同一次 `at`。

开关/设置变化：

- 打开扫码日志：只把当前所有相机加入 `log_replay`；不触碰 Webhook 状态。
- 关闭扫码日志：关闭文件、清空日志 pending 与 `log_replay`；Webhook 仍在运行时保留共享跟踪器。
- 保存 Webhook URL 或 worker 从 disabled 恢复：`set_url` 清旧队列；若新 URL 非空且 URL 变化
  或 `is_active` 从 false 变 true，把当前所有相机加入 `webhook_replay`；不触碰日志状态。
- `ScanPipeline::configure_webhook` 只在 `set_url` 成功后提交运行态；App 保存失败时回滚设置文件。
- 移除相机：`ScanPipeline::remove_camera` 清掉该相机目标与两个 replay 标记。
- 两个消费者都关闭时：清空生产者跟踪状态和两个 replay 集合；下一次任一开启时从当前画面重新开始。

消费者被启用/切换/恢复时会记录操作时刻；该相机下一次 `observe_snapshot` 若目标仍在窗口内，
重放事件使用记录的操作时刻作为 `time`（不是最初扫码时刻），若没有新快照或目标已离开窗口则不会重放。
同一帧新产生的事件在两个出口之间内容与时间戳一致。

## 改动文件

| 文件 | 改动 |
| --- | --- |
| `src/domain/scan.rs` | 用 `ScanTracker` 替换 `ScanDeduper`，保留事件 schema |
| `src/app/scan_events.rs`（新增） | `ScanProducer`：事件生成、统一时间、replay、相机清理 |
| `src/app/scan_pipeline.rs`（新增） | 单生产者双消费者编排、独立 replay、Webhook 恢复与失败回滚 |
| `src/app/scan_log.rs` | 纯 JSONL 消费者 + pending/退避重试 |
| `src/webhook.rs` | 纯 Webhook 消费者：`publish_events`，删除内部去重 |
| `src/app/mod.rs` | 接入单生产者 fanout、replay 集合、开关/URL 联动 |
| `src/app/app_settings.rs` | 保存 URL / 图片开关时维护 Webhook replay 标记 |
| `tests/webhook_test_service.rs` | 适配事件入口 |
| `README.md` / 计划文档 | 更新架构说明 |
| `tests/consistency.rs` | 如新增模块则同步架构树检查 |

## 测试清单

1. `ScanTracker`（31）：迁移 #36 全部场景 + 移动/短丢框/同内容一对一/重叠 payload、阈值边界、同分 tie-break、DetectionKind 隔离、`active_decoded` 过期过滤、`remove_camera`、事件格式 fallback、严格 v1 事件解析。
2. `ScanProducer`（6）：同一批新目标只生成一次事件；ROI 不产生事件；`active_events` 重放字段一致且使用重放时刻时间戳；过期目标不重放；相机移除后同码可重新产出。
3. `ScanLog`（15）：首条写入、多事件写入、JSON 转义/权限、退避期间缓存、恢复后补写、持续失败每个退避周期重新报错、关闭清 pending 且立即清退避、轮转后重开、尾部半行修复、pending 上限淘汰最旧。
4. `Webhook`（20）：发送统一事件 JSON（含 `time`）、带图/无图、批次共享图片与预算降级、预算发送后释放、队列不阻塞、失败不重试、URL 切换/关闭丢弃在途与排队任务、切换释放旧图片预算、非法 URL 拒绝、disabled/worker 退出恢复。
5. `ScanPipeline`（11）：一次 observe 同时分发日志与 Webhook 且字段一致；开启日志只重放日志；切换 Webhook URL 只重放 Webhook；都关闭后同目标可再次触发；disabled Webhook 同 URL 恢复并重放；配置失败保留运行态；移除相机清理目标与 replay；URL 规范化与图片开关；frame 仅在开启时传递；日志写失败后仍保持跟踪并恢复补写；记录操作时刻的重放时间戳。
6. `app_settings`（3）：规范化保存、校验失败不写盘/不改运行态、配置失败回滚设置文件并保持运行态。
7. 端到端：`ScanProducer` 产出（含持续可见不重复产生事件）→ Webhook → 本机测试服务（含 ROI 标注图片，UTC 跨时区通过）。
8. 原有 settings/test_service/overlay/dependency_policy/consistency 测试全部通过。

## 文件结构与兜底收敛

- 测试模块从生产文件拆到子目录：`domain/scan/tests.rs`、`app/scan_events/tests.rs`、
  `app/scan_pipeline/tests.rs`、`app/scan_log/tests.rs`、`webhook/tests.rs`、`settings/tests.rs`；
- `ScanEvent` 解析要求完整 v1 字段，去掉缺字段 serde 默认值；
- 设置文件解析要求完整 `v` / `webhook_url` / `include_scan_image` 且版本/URL 合法，去掉字段级兜底与旧配置兼容；
- 文件缺失/损坏仍统一回退默认值，属于必要的可恢复边界，不再叠加多层局部兜底。

## 实施结果

- `ScanTracker` 已抽到 `src/domain/scan.rs`，保留并迁移了 #36 的空间跟踪规则与测试；
- `ScanTracker` 补齐 #36 迁移时遗漏的移动/短丢框/同内容一对一/重叠不同 payload 等测试，并修复已跟踪目标移动到旧身份位置与同身份空间匹配的冲突退役边界；
- 新增 `src/app/scan_events.rs` 作为生产者，统一生成 `ScanEvent` 与时间戳，并提供
  `active_events`（按 `now` 过滤过期、按重放时刻生成时间）与 `remove_camera`；
- 新增 `src/app/scan_pipeline.rs` 抽离单生产者双消费者 fanout、独立 replay、Webhook
  恢复/失败回滚与相机清理，并补 app 层集成测试；
- `ScanLog` 改为纯 JSONL 消费者，增加有界 pending 队列、溢出告警、单次 `write_all`、写失败回滚、
  尾部半行修复、关闭时未写事件告警与恢复补写；测试覆盖关闭/轮转/半行修复/队列上限；
- `Webhook` 改为 `publish_events` 入口，删除内部去重/死字段，增加 URL 校验、`is_active()`、
  worker 退出检测与同 URL 重启、发送前 epoch/closed 检查；测试覆盖 URL 切换/关闭丢弃在途与排队任务、
  切换释放旧图片预算、图片预算发送后释放；
- `ScanPipeline` 记录消费者启用/切换/恢复的操作时刻用于重放事件时间，先在内部规范化 URL；
  测试覆盖图片开关/frame 接线、日志写失败保持跟踪并恢复补写、remove_camera 清理 replay 标记；
- 设置保存失败回滚设置文件并把恢复失败并入错误提示；新增 `app_settings` 测试；
- `ScanEvent` 校验 v1 版本；`test_service` 移除 ParsedScan 的兼容 Option 兜底，并补缺字段/版本/零尺寸图片测试；
- 依赖扫描器补齐 raw string / char / 嵌套块注释 / 多行 use 处理及自测；
- 验证通过：`cargo fmt --all --check`、
  `cargo clippy --all-targets --locked -- -D warnings`、
  `cargo test --all-targets --locked` 及 `TZ=UTC cargo test --test webhook_test_service --locked`（含新增 tracker、ScanLog、Webhook、ScanPipeline、app_settings 与端到端测试）。
