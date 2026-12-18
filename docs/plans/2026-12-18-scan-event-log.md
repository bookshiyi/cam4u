# 扫码日志：实施计划

日期：2026-12-18
分支：`feat/scan-event-log`

> 状态：已完成（`49d0a36` 合入 main）。本文保留为实现时的决策记录。
>
> 后续更新：物理目标跟踪见 `2026-12-18-scan-log-roi-tracking.md`；
> 单生产者 + 日志/Webhook 双消费者管线见 `2026-12-18-scan-event-pipeline.md`。
> 下文的键值去重与“写盘成功后才登记目标”已被上述方案取代，仅作历史记录。

## 目标

1. 记录**每台相机**在**什么时间**识别到了**什么内容**的条形码/二维码（含具体码制）。
2. 左侧栏「扫码检测码制」下拉框**下方**提供「扫码日志」开关。
3. 同一条码在画面里持续出现时只记一条，避免按帧重复写入；离开足够久后再次出现才记新的一条。

## 现状与切入点

- 每台相机一个采集线程（`src/capture/pipeline.rs`）把灰度帧交给 `VisionWorker`，识别结果随 `CameraSnapshot.detections` 回到 UI。
- UI 在 `Cam4uApp::apply_snapshot`（`src/app/mod.rs`）收到快照；这里是唯一同时拿到相机、检测结果和当前开关状态的地方，适合做日志观察。
- `Detection` 当前只有 `kind`（一维码/二维码）和 `payload`，没有具体码制。给它增加 `format: Option<ScanFormat>`，由 zxing 的 `BarcodeFormat` 映射，日志即可写出 `EAN-13` / `QR` 等。
- 左栏扫码控件在 `src/app/view.rs` 的 `scan_formats_selector`；gpui-kit 1.0 自带 `component::switch::Switch`，直接复用。

## 日志格式与位置

- 格式：JSON Lines，每条一行，便于追加和外部工具处理。
  ```json
  {"v":1,"time":"2026-12-18T09:15:04.123+08:00","camera_id":"...","camera":"Camera 0","format":"ean13","payload":"6901234567892"}
  ```
  `format` 优先写稳定短名（`ean13` / `qr` / …）；上游返回未映射格式时退化为 `"qr"` / `"barcode"`。
- 路径：系统**本地**数据目录下的 `cam4u/scan-events.jsonl`
  （`dirs::data_local_dir()`；Linux `~/.local/share/cam4u/`、macOS `~/Library/Application Support/cam4u/`、Windows `%LOCALAPPDATA%\cam4u\`）。
- 可用环境变量 `CAM4U_SCAN_LOG` 覆盖完整路径（测试/开发用）。
- 时间使用本地时区的 RFC 3339（带毫秒和偏移），由 `chrono` 生成；时间取 UI 处理快照的时刻（比实际解码晚约 0~300 ms）。
- 写入使用追加模式；启动后首次记录时惰性创建目录和文件。当前不做轮转，持续运行数月时文件会缓慢增长。

## 去重策略（已被后续方案取代）

按 `(相机 id, 检测类型, 码制, 内容)` 作为唯一键，记录每个键的 `last_seen`：

- 键不存在：写入一条，记录当前时间。
- 键存在且距 `last_seen` 小于 `DEDUP_WINDOW`（2 秒）：视为同一目标持续可见，**不写**，只刷新 `last_seen`。
- 键存在且距 `last_seen` 大于等于窗口：认为码已经离开画面后重新出现，写入新的一条。
- 每次观察时清理超过窗口未再出现的键，避免状态无限增长。
- 状态按相机隔离；关闭开关后不写入，重新打开时清空去重状态，正在画面里的码会立即记录。
- 写盘成功后才把键标记为已记录；一次写入失败不会让该目标被压制到窗口过期之后。

这样持续对准一个码时每个码只产生一条记录；快速晃过又回来（<2 秒）不会刷屏。

## 改动文件

| 文件 | 改动 |
| --- | --- |
| `Cargo.toml` / `Cargo.lock` | 增加 `chrono`、`serde_json`；`[dev-dependencies]` 增加 `tempfile` |
| `src/domain/detection.rs` | `Detection` 增加 `format: Option<ScanFormat>`；测试同步 |
| `src/vision/decode.rs` | 从 zxing `BarcodeFormat` 映射 `ScanFormat` 并填入 |
| `src/app/scan_log.rs`（新增） | 日志条目、去重器、JSONL writer、路径解析 |
| `src/app/mod.rs` | 持有 `ScanLog` 与 `scan_logging` 状态；`apply_snapshot` 观察检测结果；开关 setter；错误通知 |
| `src/app/view.rs` | 下拉框下方添加 `Switch` |
| `locales/en/ui.en.yml`、`locales/zh-CN/ui.zh-CN.yml` | 开关文案与写入失败提示 |
| `README.md` 架构树 | 增加 `app/scan_log.rs` |
| `docs/plans/2026-12-18-scan-event-log.md` | 本计划 |

## TDD 步骤

1. **红灯**：`src/app/scan_log.rs` 中先写测试
   - 首次出现 → 写入 1 条；
   - 持续出现（间隔 < 窗口）→ 仍只有 1 条；
   - 同一内容不同相机 → 各自 1 条；
   - 相同相机不同内容/码制 → 各自 1 条；
   - 离开超过窗口后再次出现 → 第 2 条；
   - 超时键被清理；
   - 关闭开关不写入，重新开启会重置；
   - JSONL 字段与转义（引号、换行、Unicode）可被 `serde_json` 解析；
   - 路径 env 覆盖。
2. **红灯**：`Detection.format` 的映射测试（EAN-13、Code 128、QR）。
3. 实现至绿灯。
4. UI 冒烟：连接多台相机，同时对准同一个二维码，确认只各记一条；移开超过 2 秒再对准，确认新增一条。

## 风险与取舍

- UI 线程同步追加写入：去重后写入频率极低（每个码每次出现一条），单行写入可接受；写入失败只提示一次，避免通知刷屏。
- 码制映射：zxing 还可能返回 UPC-A 被识别为 EAN-13 的重复结果，`decode::merge_detections` 已合并；日志只记录最终保留的检测。
- 时间依赖：`chrono::Local` 需要系统时区；无法取得时区时仍能输出带本地偏移的时间（chrono 会回退到 UTC），不影响功能。
- 不记录 ROI（未解码）候选，避免把“看到疑似条码”当成扫码结果。
