//! 扫码日志：按相机记录识别到的条码/二维码，并按物理目标去重。
//!
//! 日志为 JSON Lines，每条一行，追加写入系统数据目录下的 `cam4u/scan-events.jsonl`。
//! 每个已解码目标记住身份、位置和最近观察时间：同一目标持续出现（包括框移动、
//! 退化成黄框 ROI 或短暂丢框）时只写一条；离开超过窗口后再次出现才写新记录。
//! 规则与取舍见 `docs/plans/2026-12-18-scan-event-log.md` 与
//! `docs/plans/2026-12-18-scan-log-roi-tracking.md`。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, SecondsFormat};
use serde_json::json;

use crate::domain::camera::CameraId;
use crate::domain::detection::{Detection, DetectionKind, NormalizedRect, ScanFormat};

/// 同一目标离开画面多久后再次出现才记为新的一条。
pub const DEDUP_WINDOW: Duration = Duration::from_secs(2);

/// 写盘失败后的重试间隔。
///
/// 扫码日志由 UI 在每帧快照里观察；磁盘满或目录不可写时，如果每帧都重试
/// 会产生持续的 syscall 和日志噪声。退避期间直接跳过，恢复后自动继续。
const WRITE_RETRY_DELAY: Duration = Duration::from_secs(5);

/// 日志位置：`CAM4U_SCAN_LOG` 优先，否则使用系统本地数据目录下的
/// `cam4u/scan-events.jsonl`。
pub fn scan_log_path() -> PathBuf {
    let override_path = std::env::var_os("CAM4U_SCAN_LOG").filter(|value| !value.is_empty());
    resolve_log_path(override_path).unwrap_or_else(default_log_path)
}

fn resolve_log_path(override_path: Option<std::ffi::OsString>) -> Option<PathBuf> {
    override_path.map(PathBuf::from)
}

fn default_log_path() -> PathBuf {
    // 追加型日志放本地数据目录：Windows 的 roaming profile 不适合持续增长的文件。
    match dirs::data_local_dir().or_else(dirs::data_dir) {
        Some(directory) => directory.join("cam4u").join("scan-events.jsonl"),
        None => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!("system data directory is unavailable; saving scan log to ./cam4u");
            });
            PathBuf::from(".").join("cam4u").join("scan-events.jsonl")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ScanKey {
    camera: CameraId,
    kind: DetectionKind,
    format: Option<ScanFormat>,
    payload: String,
}

impl ScanKey {
    fn new(camera: &CameraId, detection: &Detection, payload: &str) -> Self {
        Self {
            camera: camera.clone(),
            kind: detection.kind,
            format: detection.format,
            payload: payload.to_string(),
        }
    }
}

/// 重叠面积 / 较小框面积达到该值即认为两个框指向同一目标。
///
/// 一维码的 ROI 候选常是一条细扫描线，被完整条码框包含时这个比值接近 1，
/// 比普通 IoU 更适合“细框套在大框里”的情况。
const MIN_OVERLAP: f32 = 0.1;

/// 没有重叠时允许的最大中心距离（归一化画面单位）。
const MAX_CENTER_DISTANCE: f32 = 0.25;

/// 一个持续可见的物理目标。
///
/// 已解码后记住身份和最近一次看到的框；黄框（ROI）只刷新位置和时间，
/// 不改变身份，也不写日志。
struct Target {
    identity: ScanKey,
    rect: NormalizedRect,
    last_seen: Instant,
    /// 最近一次以「已解码」状态被看到的时间；用于同分时优先续命刚解码过的目标。
    last_decoded: Instant,
    /// 本次快照是否已经匹配过已解码结果，保证同一帧内一对一分配。
    touched: bool,
}

fn center(rect: NormalizedRect) -> (f32, f32) {
    (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

fn overlap_coefficient(left: NormalizedRect, right: NormalizedRect) -> f32 {
    let smaller = left.area().min(right.area());
    if smaller <= f32::EPSILON {
        return 0.0;
    }
    left.intersection_area(right) / smaller
}

/// 两个框属于同一目标的空间得分；越相关得分越高，明显不相关返回 `None`。
fn match_score(left: NormalizedRect, right: NormalizedRect) -> Option<f32> {
    let overlap = overlap_coefficient(left, right);
    if overlap >= MIN_OVERLAP {
        return Some(1.0 + overlap);
    }
    let (left_x, left_y) = center(left);
    let (right_x, right_y) = center(right);
    let distance = ((left_x - right_x).powi(2) + (left_y - right_y).powi(2)).sqrt();
    (distance <= MAX_CENTER_DISTANCE).then(|| 1.0 - distance / MAX_CENTER_DISTANCE)
}

/// 按「相机 + 物理目标」管理扫码状态。
///
/// 每个目标记住已解码身份、最近一次框和最近观察时间：
/// - 已解码结果按 identity + 空间匹配刷新已有目标，不再写重复日志；
/// - 黄框（ROI）按空间一对一匹配刷新已有目标，让目标在无法解码时保持存活；
/// - 超过窗口没有检测到的目标自动清理。
pub struct ScanDeduper {
    window: Duration,
    targets: Vec<Target>,
}

impl ScanDeduper {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            targets: Vec::new(),
        }
    }

    fn begin_snapshot(&mut self, now: Instant) {
        let window = self.window;
        self.targets
            .retain(|target| now.saturating_duration_since(target.last_seen) < window);
        for target in &mut self.targets {
            target.touched = false;
        }
    }

    /// 已解码检测命中已有目标时刷新位置/时间并返回 `true`。
    ///
    /// 同一帧内优先匹配还没被本帧解码结果占用过的目标；如果只匹配到本帧已经
    /// 刷新过的目标，说明是同一目标的重复检测（例如同帧重复结果），直接去重，
    /// 不再写第二条日志。
    fn refresh_decoded(&mut self, key: &ScanKey, rect: NormalizedRect, now: Instant) -> bool {
        let mut best: Option<(usize, f32)> = None;
        let mut matched_touched = false;
        for (index, target) in self.targets.iter().enumerate() {
            if &target.identity != key {
                continue;
            }
            let Some(score) = match_score(target.rect, rect) else {
                continue;
            };
            if target.touched {
                matched_touched = true;
                continue;
            }
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((index, score));
            }
        }
        let Some((index, _)) = best else {
            return matched_touched;
        };
        let target = &mut self.targets[index];
        target.rect = rect;
        target.last_seen = now;
        target.last_decoded = now;
        target.touched = true;
        true
    }

    /// 新解码出一个目标时，清掉与它**实际重叠**、但当前帧里并没有同时出现的旧身份目标。
    ///
    /// 例如 A 离开后 B 在同一位置只以黄框存在：黄框能暂时续命 A（无法区分），
    /// 但 B 一旦解码成功，就必须把 A 替换掉，否则两个重叠目标会一直争抢黄框。
    /// 只按重叠判断，避免误删旁边仅距离较近、本帧恰好短暂丢框的独立目标。
    fn retire_conflicting(
        &mut self,
        key: &ScanKey,
        rect: NormalizedRect,
        detections: &[Detection],
    ) {
        self.targets.retain(|target| {
            if &target.identity == key
                || target.identity.camera != key.camera
                || overlap_coefficient(target.rect, rect) < MIN_OVERLAP
            {
                return true;
            }
            // 该身份也在当前快照里解码出来，或者旧目标位置当前仍有黄框，
            // 说明它可能仍是独立可见的目标，保留。
            detections.iter().any(|detection| {
                if detection.kind == DetectionKind::Roi {
                    return match_score(target.rect, detection.rect).is_some();
                }
                detection.kind == target.identity.kind
                    && detection.format == target.identity.format
                    && detection.payload.as_deref() == Some(target.identity.payload.as_str())
            })
        });
    }

    fn add(&mut self, identity: ScanKey, rect: NormalizedRect, now: Instant) {
        self.targets.push(Target {
            identity,
            rect,
            last_seen: now,
            last_decoded: now,
            // 本帧刚被解码结果创建，同帧的 ROI 不应再覆盖它的框。
            touched: true,
        });
    }

    /// 用未解码候选（黄框）续命已有目标；按得分从高到低一对一分配，永不写日志。
    fn refresh_with_rois(&mut self, camera: &CameraId, detections: &[Detection], now: Instant) {
        if !self
            .targets
            .iter()
            .any(|target| &target.identity.camera == camera)
        {
            return;
        }
        let rois: Vec<NormalizedRect> = detections
            .iter()
            .filter(|detection| detection.kind == DetectionKind::Roi)
            .map(|detection| detection.rect)
            .collect();
        if rois.is_empty() {
            return;
        }

        // 收集所有候选并全局按得分降序分配，避免检测顺序导致 ROI 抢走别的目标。
        let mut candidates: Vec<(f32, Instant, usize, usize)> = Vec::new();
        for (roi_index, roi) in rois.iter().enumerate() {
            for (target_index, target) in self.targets.iter().enumerate() {
                if &target.identity.camera != camera || target.touched {
                    continue;
                }
                if let Some(score) = match_score(target.rect, *roi) {
                    candidates.push((score, target.last_decoded, roi_index, target_index));
                }
            }
        }
        candidates.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| right.1.cmp(&left.1))
        });

        let mut used_rois = vec![false; rois.len()];
        let mut used_targets = vec![false; self.targets.len()];
        for (_, _, roi_index, target_index) in candidates {
            if used_rois[roi_index] || used_targets[target_index] {
                continue;
            }
            used_rois[roi_index] = true;
            used_targets[target_index] = true;
            let target = &mut self.targets[target_index];
            target.rect = rois[roi_index];
            target.last_seen = now;
        }
    }

    /// 当前仍可能持续可见的目标数量；用于验证过期清理。
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.targets.len()
    }
}

/// 追加写入 JSONL 的扫码日志。
pub struct ScanLog {
    path: PathBuf,
    file: Option<File>,
    deduper: ScanDeduper,
    /// 上次写盘失败后的最早重试时间；之前不再尝试打开/写入。
    retry_at: Option<Instant>,
}

impl ScanLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            deduper: ScanDeduper::new(DEDUP_WINDOW),
            retry_at: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 清空去重状态；重新打开开关时让当前画面里的码立即记录。
    pub fn reset(&mut self) {
        self.deduper = ScanDeduper::new(self.deduper.window);
        self.retry_at = None;
    }

    /// 关闭文件句柄；关闭日志开关时调用，避免长期占用已删除/已轮转的文件。
    pub fn close(&mut self) {
        self.file = None;
        self.retry_at = None;
    }

    /// 观察一帧快照里的全部检测；返回本次写入的记录条数。
    ///
    /// 必须先处理已解码结果再处理黄框：已解码结果负责新建/刷新目标并写日志，
    /// 黄框只续命已有目标。空切片只做过期清理。
    pub fn observe(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detections: &[Detection],
        now: Instant,
    ) -> io::Result<usize> {
        self.observe_at(camera, camera_name, detections, now, Local::now())
    }

    pub fn observe_at(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detections: &[Detection],
        now: Instant,
        at: DateTime<Local>,
    ) -> io::Result<usize> {
        self.deduper.begin_snapshot(now);

        let mut written = 0;
        let mut first_error: Option<io::Error> = None;

        for detection in detections {
            let Some(payload) = detection.payload.as_deref() else {
                continue;
            };
            // 只把 trim 用于过滤空内容；原始内容（可能带对业务有意义的空格/换行）
            // 原样写入并参与去重。
            if payload.trim().is_empty() || detection.kind == DetectionKind::Roi {
                continue;
            }
            let format = detection.format;
            let key = ScanKey::new(camera, detection, payload);
            // 同一物理目标（相同身份 + 空间匹配）持续可见：只刷新位置/时间。
            if self.deduper.refresh_decoded(&key, detection.rect, now) {
                continue;
            }
            // 上一个写入还在退避期内或本帧已失败：跳过，等窗口结束再试。
            if first_error.is_some() || self.retry_at.is_some_and(|retry_at| now < retry_at) {
                continue;
            }

            let line = json!({
                "v": 1,
                "time": at.to_rfc3339_opts(SecondsFormat::Millis, false),
                "camera_id": camera.as_str(),
                "camera": camera_name,
                "format": format.map_or_else(
                    || if detection.kind == DetectionKind::QrCode { "qr" } else { "barcode" },
                    ScanFormat::key,
                ),
                "payload": payload,
            })
            .to_string();

            if let Err(error) = self.write_line(&line) {
                // 失败后关闭句柄并退避：目录不可写/磁盘满时不再每帧重试。
                self.file = None;
                self.retry_at = now.checked_add(WRITE_RETRY_DELAY);
                first_error = Some(error);
                continue;
            }
            self.retry_at = None;
            // 写盘成功后才登记目标；同位置的不同身份旧目标会被替换掉。
            self.deduper
                .retire_conflicting(&key, detection.rect, detections);
            self.deduper.add(key, detection.rect, now);
            written += 1;
        }

        // 黄框不写日志，只按空间一对一刷新已有目标，避免黄框期间目标超时。
        self.deduper.refresh_with_rois(camera, detections, now);

        match first_error {
            Some(error) => Err(error),
            None => Ok(written),
        }
    }

    /// 单个检测的测试便捷入口；与逐帧批量观察走同一套目标跟踪逻辑。
    #[cfg(test)]
    fn record_at(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detection: &Detection,
        now: Instant,
        at: DateTime<Local>,
    ) -> io::Result<bool> {
        self.observe_at(
            camera,
            camera_name,
            std::slice::from_ref(detection),
            now,
            at,
        )
        .map(|written| written > 0)
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => {
                // 目录只需要在首次打开文件时创建；已有句柄时不再重复 syscall。
                if let Some(parent) = self
                    .path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    fs::create_dir_all(parent)?;
                }
                self.file.insert(open_append(&self.path)?)
            }
        };
        writeln!(file, "{line}")?;
        file.flush()
    }
}

/// 以仅当前用户可读写的权限追加打开日志。
fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `mode` 只对新建文件生效；旧版本创建的文件也要收紧权限。
        // 某些文件系统（FAT/FUSE）不支持 chmod，此时不应让整个日志写入失败。
        if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
            log::debug!("scan log: could not tighten file permissions: {error}");
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use chrono::TimeZone;

    use crate::domain::detection::{
        Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect,
    };

    fn detection(format: ScanFormat, payload: &str) -> Detection {
        let quad = NormalizedQuad {
            top_left: NormalizedPoint::new(0.1, 0.1),
            top_right: NormalizedPoint::new(0.9, 0.1),
            bottom_right: NormalizedPoint::new(0.9, 0.9),
            bottom_left: NormalizedPoint::new(0.1, 0.9),
        };
        Detection {
            rect: NormalizedRect {
                x: 0.1,
                y: 0.1,
                width: 0.8,
                height: 0.8,
            },
            quad: Some(quad),
            kind: if format == ScanFormat::QrCode {
                DetectionKind::QrCode
            } else {
                DetectionKind::Barcode
            },
            format: Some(format),
            payload: Some(payload.to_string()),
        }
    }

    fn camera() -> CameraId {
        CameraId::from("cam0")
    }

    fn stamp() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
            .single()
            .expect("valid local time")
    }

    fn lines(path: &Path) -> Vec<serde_json::Value> {
        let text = fs::read_to_string(path).expect("read scan log");
        text.lines()
            .map(|line| serde_json::from_str(line).expect("valid JSONL line"))
            .collect()
    }

    fn temp_log() -> (tempfile::TempDir, ScanLog) {
        let directory = tempfile::tempdir().expect("temp dir");
        let log = ScanLog::new(directory.path().join("scan-events.jsonl"));
        (directory, log)
    }

    #[test]
    fn first_sighting_writes_one_json_line() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();

        let written = log
            .record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::Ean13, "6901234567892"),
                now,
                stamp(),
            )
            .expect("write");

        assert!(written);
        let lines = lines(log.path());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["camera_id"], "cam0");
        assert_eq!(lines[0]["camera"], "Camera 0");
        assert_eq!(lines[0]["format"], "ean13");
        assert_eq!(lines[0]["payload"], "6901234567892");
        assert!(
            lines[0]["time"]
                .as_str()
                .expect("time string")
                .starts_with("2026-12-18T09:15:04.000")
        );
    }

    #[test]
    fn continuous_presence_is_written_once() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let barcode = detection(ScanFormat::QrCode, "https://example.com/a");

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, start, stamp())
                .expect("first")
        );
        for offset in [100, 500, 1_000, 1_900, 3_000, 4_000] {
            assert!(
                !log.record_at(
                    &camera(),
                    "Camera 0",
                    &barcode,
                    start + Duration::from_millis(offset),
                    stamp(),
                )
                .expect("deduped"),
                "still visible at {offset}ms must not be written again"
            );
        }

        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn reappearance_after_the_window_writes_again() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let barcode = detection(ScanFormat::Code128, "CAM4U-123456");

        log.record_at(&camera(), "Camera 0", &barcode, start, stamp())
            .expect("first");
        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &barcode,
                // 窗口边界本身就算“已经离开”，因为保留条件是严格小于窗口。
                start + DEDUP_WINDOW,
                stamp(),
            )
            .expect("reappeared")
        );

        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn two_identical_detections_in_one_snapshot_write_once() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();
        let barcode = detection(ScanFormat::QrCode, "same-frame");

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[barcode.clone(), barcode],
                now,
            )
            .expect("one snapshot with duplicates"),
            1
        );

        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn stale_identity_is_replaced_when_another_code_decodes_at_the_same_spot() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let first = rect_detection(ScanFormat::Code128, "A", 0.3, 0.3, 0.2, 0.2);
        let second = rect_detection(ScanFormat::Code128, "B", 0.3, 0.3, 0.2, 0.2);
        let yellow = roi_at(0.3, 0.3, 0.2, 0.2);

        assert_eq!(
            observe_at(&mut log, &camera(), "Camera 0", &[first], start).expect("A"),
            1
        );
        // A 离开后，同位置只剩 B 的黄框（此时无法区分，先续命 A）。
        for offset in [1_500, 2_500, 3_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    std::slice::from_ref(&yellow),
                    start + Duration::from_millis(offset),
                )
                .expect("yellow"),
                0
            );
        }
        // B 解码成功：应写 B 并把同位置的旧身份 A 替换掉。
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&second),
                start + Duration::from_millis(4_000),
            )
            .expect("B"),
            1
        );
        assert_eq!(log.deduper.len(), 1, "stale identity A must be retired");

        // 之后 B 一直以黄框存在，再次解码不能重复写。
        for offset in [5_500, 6_500, 7_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    std::slice::from_ref(&yellow),
                    start + Duration::from_millis(offset),
                )
                .expect("yellow B"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[second],
                start + Duration::from_millis(8_500),
            )
            .expect("B decoded again"),
            0
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn same_snapshot_duplicate_of_an_existing_target_writes_nothing() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let barcode = rect_detection(ScanFormat::QrCode, "existing", 0.3, 0.3, 0.2, 0.2);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&barcode),
                start,
            )
            .expect("first"),
            1
        );
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[barcode.clone(), barcode],
                start + Duration::from_millis(500),
            )
            .expect("same snapshot duplicate on existing target"),
            0
        );
        assert_eq!(log.deduper.len(), 1);
        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn adjacent_decoded_code_keeps_target_still_visible_as_roi() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let a = rect_detection(ScanFormat::QrCode, "A", 0.25, 0.3, 0.1, 0.4);
        let b = rect_detection(ScanFormat::QrCode, "B", 0.40, 0.3, 0.1, 0.4);
        let a_roi = roi_at(0.25, 0.3, 0.1, 0.4);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&a),
                start,
            )
            .expect("A"),
            1
        );
        // B 在 A 旁边 0.15 处首次解码，A 本帧只以黄框出现：不能把 A 退役掉。
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[b.clone(), a_roi],
                start + Duration::from_millis(1_000),
            )
            .expect("B plus A's ROI"),
            1
        );
        assert_eq!(log.deduper.len(), 2);
        let b_target = log
            .deduper
            .targets
            .iter()
            .find(|target| target.identity.payload == "B")
            .expect("B target");
        assert!(
            (b_target.rect.x - 0.40).abs() < 1e-6,
            "A's ROI must not overwrite B's rect"
        );

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[a, b],
                start + Duration::from_millis(1_600),
            )
            .expect("both still alive"),
            0
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn adjacent_neighbor_without_a_detection_is_not_retired() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let a = rect_detection(ScanFormat::QrCode, "A", 0.25, 0.3, 0.1, 0.4);
        let b = rect_detection(ScanFormat::QrCode, "B", 0.40, 0.3, 0.1, 0.4);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&a),
                start,
            )
            .expect("A"),
            1
        );
        // B 在 A 旁边首次解码；A 本帧恰好完全没框（短暂丢框），不能被误判成旧身份替换。
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&b),
                start + Duration::from_millis(1_000),
            )
            .expect("B"),
            1
        );
        assert_eq!(log.deduper.len(), 2);
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[a, b],
                start + Duration::from_millis(1_600),
            )
            .expect("A is still within the window"),
            0
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn roi_without_overlap_beyond_distance_threshold_does_not_keep_alive() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let decoded = rect_detection(ScanFormat::QrCode, "center", 0.1, 0.1, 0.1, 0.1);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&decoded),
                start,
            )
            .expect("decoded"),
            1
        );
        // 中心距离 0.30：旧阈值 0.35 会续命，收紧到 0.25 后必须视为无关目标。
        let far_roi = roi_at(0.40, 0.10, 0.10, 0.10);
        for offset in [1_500, 2_500, 3_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    std::slice::from_ref(&far_roi),
                    start + Duration::from_millis(offset),
                )
                .expect("far roi"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[decoded],
                start + Duration::from_millis(4_000),
            )
            .expect("reappeared"),
            1
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn roi_assignment_is_independent_of_detection_order() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let a = rect_detection(ScanFormat::QrCode, "A", 0.00, 0.45, 0.10, 0.10);
        let b = rect_detection(ScanFormat::QrCode, "B", 0.37, 0.45, 0.10, 0.10);
        // ROI1 离 B 略近（0.18）但离 A 也不远（0.19）；ROI2 只匹配 B。
        let roi1 = roi_at(0.19, 0.45, 0.10, 0.10);
        let roi2 = roi_at(0.37, 0.45, 0.10, 0.10);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[a.clone(), b.clone()],
                start,
            )
            .expect("two targets"),
            2
        );
        for (offset, rois) in [
            (1_500, [roi1.clone(), roi2.clone()]),
            (2_500, [roi2.clone(), roi1.clone()]),
            (3_500, [roi1, roi2]),
        ] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &rois,
                    start + Duration::from_millis(offset),
                )
                .expect("rois"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[a, b],
                start + Duration::from_millis(3_600),
            )
            .expect("both still alive"),
            0
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn whitespace_only_payload_is_ignored() {
        let (_directory, mut log) = temp_log();
        let blank = detection(ScanFormat::Code128, " \t\n");

        assert!(
            !log.record_at(&camera(), "Camera 0", &blank, Instant::now(), stamp())
                .expect("blank")
        );
        assert!(!log.path().exists());
    }

    #[test]
    fn missing_format_falls_back_to_the_detection_kind() {
        let (_directory, mut log) = temp_log();
        let mut barcode = detection(ScanFormat::QrCode, "unmapped-format");
        barcode.format = None;

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, Instant::now(), stamp())
                .expect("fallback")
        );
        assert_eq!(lines(log.path())[0]["format"], "qr");
    }

    #[test]
    fn failed_write_is_retried_after_the_path_is_fixed() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("scan-events.jsonl");
        // 先让目标路径是一个目录，确保 open 失败。
        fs::create_dir(&path).expect("create conflicting dir");
        let mut log = ScanLog::new(path.clone());
        let barcode = detection(ScanFormat::QrCode, "retry-me");
        let now = Instant::now();

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .is_err()
        );
        // 退避窗口内直接跳过，既不报错也不再产生 syscall。
        assert!(
            !log.record_at(
                &camera(),
                "Camera 0",
                &barcode,
                now + Duration::from_secs(1),
                stamp()
            )
            .expect("backoff skips without error")
        );
        fs::remove_dir(&path).expect("remove conflicting dir");

        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &barcode,
                now + WRITE_RETRY_DELAY,
                stamp()
            )
            .expect("retry after the backoff window")
        );
        assert_eq!(lines(&path).len(), 1);
    }

    #[test]
    fn a_persistent_failure_keeps_failing_after_each_backoff() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("scan-events.jsonl");
        fs::create_dir(&path).expect("create conflicting dir");
        let mut log = ScanLog::new(path);
        let barcode = detection(ScanFormat::QrCode, "still-broken");
        let now = Instant::now();

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .is_err()
        );
        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &barcode,
                now + WRITE_RETRY_DELAY,
                stamp()
            )
            .is_err(),
            "the error must reappear after the cooldown instead of being suppressed forever"
        );
    }

    #[test]
    fn closing_the_log_reopens_it_on_the_next_sighting() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();

        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::Ean13, "first"),
                now,
                stamp()
            )
            .expect("first")
        );
        log.close();
        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::Ean13, "second"),
                now,
                stamp()
            )
            .expect("after close")
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn existing_log_with_loose_permissions_is_tightened() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("scan-events.jsonl");
        fs::write(&path, "").expect("seed file");
        fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("loosen");

        let mut log = ScanLog::new(path.clone());
        log.record_at(
            &camera(),
            "Camera 0",
            &detection(ScanFormat::Ean13, "tighten"),
            Instant::now(),
            stamp(),
        )
        .expect("write");

        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn log_file_is_private_to_the_current_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let (_directory, mut log) = temp_log();
        log.record_at(
            &camera(),
            "Camera 0",
            &detection(ScanFormat::Ean13, "private"),
            Instant::now(),
            stamp(),
        )
        .expect("write");

        let mode = fs::metadata(log.path())
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "scan payloads may contain sensitive data");
    }

    #[test]
    fn cameras_are_deduplicated_independently() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();
        let barcode = detection(ScanFormat::QrCode, "same-content");
        let other = CameraId::from("cam1");

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("camera 0")
        );
        assert!(
            log.record_at(&other, "Camera 1", &barcode, now, stamp())
                .expect("camera 1")
        );
        assert!(
            !log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("dedup")
        );

        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn format_and_payload_are_part_of_the_key() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();

        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::Ean13, "1234567890128"),
                now,
                stamp(),
            )
            .expect("ean")
        );
        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::QrCode, "1234567890128"),
                now,
                stamp(),
            )
            .expect("qr with the same payload")
        );
        assert!(
            log.record_at(
                &camera(),
                "Camera 0",
                &detection(ScanFormat::Ean13, "9999999999999"),
                now,
                stamp(),
            )
            .expect("another payload")
        );

        assert_eq!(lines(log.path()).len(), 3);
    }

    #[test]
    fn stale_entries_are_pruned() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();

        log.record_at(
            &camera(),
            "Camera 0",
            &rect_detection(ScanFormat::QrCode, "a", 0.05, 0.05, 0.2, 0.2),
            start,
            stamp(),
        )
        .expect("first");
        log.record_at(
            &camera(),
            "Camera 0",
            &rect_detection(ScanFormat::QrCode, "b", 0.7, 0.05, 0.2, 0.2),
            start,
            stamp(),
        )
        .expect("second");
        assert_eq!(log.deduper.len(), 2);

        log.record_at(
            &camera(),
            "Camera 0",
            &rect_detection(ScanFormat::QrCode, "c", 0.4, 0.4, 0.2, 0.2),
            start + DEDUP_WINDOW + Duration::from_millis(1),
            stamp(),
        )
        .expect("third");

        assert_eq!(log.deduper.len(), 1, "only the newest key stays active");
    }

    #[test]
    fn reset_clears_dedup_state() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();
        let barcode = detection(ScanFormat::QrCode, "same");

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("first")
        );
        assert!(
            !log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("dedup")
        );

        log.reset();

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("after reset")
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn detections_without_payload_are_ignored() {
        let (_directory, mut log) = temp_log();
        let now = Instant::now();
        let roi = Detection {
            rect: NormalizedRect {
                x: 0.1,
                y: 0.1,
                width: 0.2,
                height: 0.2,
            },
            quad: None,
            kind: DetectionKind::Roi,
            format: None,
            payload: None,
        };

        assert!(
            !log.record_at(&camera(), "Camera 0", &roi, now, stamp())
                .expect("roi")
        );
        assert!(!log.path().exists());
    }

    #[test]
    fn jsonl_escapes_quotes_newlines_and_unicode() {
        let (_directory, mut log) = temp_log();
        let payload = "line1 \"quoted\"\nline2 中文";
        let barcode = detection(ScanFormat::QrCode, payload);

        log.record_at(&camera(), "Camera 0", &barcode, Instant::now(), stamp())
            .expect("write");

        let lines = lines(log.path());
        assert_eq!(lines[0]["payload"], payload);
    }

    #[test]
    fn explicit_path_override_wins_over_the_default_directory() {
        let override_path = std::ffi::OsString::from("/tmp/cam4u-test/scan.jsonl");
        assert_eq!(
            resolve_log_path(Some(override_path)).expect("override"),
            PathBuf::from("/tmp/cam4u-test/scan.jsonl")
        );
        assert!(resolve_log_path(None).is_none());
        assert_eq!(
            default_log_path()
                .file_name()
                .and_then(|name| name.to_str()),
            Some("scan-events.jsonl")
        );
        assert_eq!(
            default_log_path()
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("cam4u")
        );
    }

    #[test]
    fn analyzed_fixture_keeps_its_format_and_is_logged_once() {
        let image = image::load_from_memory(include_bytes!("../../tests/fixtures/code128.png"))
            .expect("barcode fixture")
            .to_rgba8();
        let (width, height) = image.dimensions();
        let frame = crate::domain::frame::Frame::from_rgba(width, height, image.into_raw(), 30.0);
        let detections = crate::vision::analyze(&frame);
        let barcode = detections
            .iter()
            .find(|detection| detection.payload.is_some())
            .expect("fixture decodes");

        assert_eq!(barcode.format, Some(ScanFormat::Code128));

        let (_directory, mut log) = temp_log();
        let now = Instant::now();
        assert!(
            log.record_at(&camera(), "Camera 0", barcode, now, stamp())
                .expect("first")
        );
        assert!(
            !log.record_at(
                &camera(),
                "Camera 0",
                barcode,
                now + Duration::from_millis(100),
                stamp(),
            )
            .expect("deduped")
        );
        assert_eq!(lines(log.path()).len(), 1);
        assert_eq!(lines(log.path())[0]["format"], "code128");
    }

    fn rect_detection(
        format: ScanFormat,
        payload: &str,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Detection {
        Detection {
            rect: NormalizedRect {
                x,
                y,
                width,
                height,
            },
            quad: None,
            kind: if format == ScanFormat::QrCode {
                DetectionKind::QrCode
            } else {
                DetectionKind::Barcode
            },
            format: Some(format),
            payload: Some(payload.to_string()),
        }
    }

    fn roi_at(x: f32, y: f32, width: f32, height: f32) -> Detection {
        Detection {
            rect: NormalizedRect {
                x,
                y,
                width,
                height,
            },
            quad: None,
            kind: DetectionKind::Roi,
            format: None,
            payload: None,
        }
    }

    fn observe_at(
        log: &mut ScanLog,
        camera: &CameraId,
        camera_name: &str,
        detections: &[Detection],
        now: Instant,
    ) -> io::Result<usize> {
        log.observe_at(camera, camera_name, detections, now, stamp())
    }

    #[test]
    fn roi_keeps_a_target_alive_between_decodes() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let decoded = rect_detection(ScanFormat::QrCode, "qr-a", 0.2, 0.2, 0.2, 0.2);
        let yellow = roi_at(0.21, 0.21, 0.2, 0.2);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&decoded),
                start,
            )
            .expect("decoded"),
            1
        );
        for offset in [800, 1_600, 2_400, 3_200, 4_000] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    std::slice::from_ref(&yellow),
                    start + Duration::from_millis(offset),
                )
                .expect("yellow"),
                0,
                "ROI must not write a log line"
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[decoded],
                start + Duration::from_millis(4_400),
            )
            .expect("decoded again"),
            0,
            "decoding again after a yellow phase is the same sighting"
        );
        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn roi_follows_a_moving_target() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let decoded = rect_detection(ScanFormat::QrCode, "moving", 0.10, 0.30, 0.10, 0.10);

        assert_eq!(
            observe_at(&mut log, &camera(), "Camera 0", &[decoded], start).expect("decoded"),
            1
        );
        for (offset, x) in [800, 1_600, 2_400, 3_200]
            .into_iter()
            .zip([0.25, 0.40, 0.55, 0.70])
        {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &[roi_at(x, 0.30, 0.10, 0.10)],
                    start + Duration::from_millis(offset),
                )
                .expect("moving roi"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[rect_detection(
                    ScanFormat::QrCode,
                    "moving",
                    0.70,
                    0.30,
                    0.10,
                    0.10
                )],
                start + Duration::from_millis(3_600),
            )
            .expect("decoded at new position"),
            0
        );
        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn roi_far_from_the_target_does_not_keep_it_alive() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let decoded = rect_detection(ScanFormat::Code128, "left", 0.05, 0.05, 0.2, 0.2);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&decoded),
                start,
            )
            .expect("decoded"),
            1
        );
        for offset in [1_500, 2_500, 3_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &[roi_at(0.7, 0.7, 0.2, 0.2)],
                    start + Duration::from_millis(offset),
                )
                .expect("far roi"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[decoded],
                start + Duration::from_millis(4_000),
            )
            .expect("reappeared"),
            1
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    #[test]
    fn a_short_gap_without_any_box_still_dedupes() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let decoded = rect_detection(ScanFormat::QrCode, "gap", 0.2, 0.2, 0.2, 0.2);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                std::slice::from_ref(&decoded),
                start,
            )
            .expect("decoded"),
            1
        );
        for offset in [500, 1_000, 1_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &[],
                    start + Duration::from_millis(offset),
                )
                .expect("no detections"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[decoded],
                start + Duration::from_millis(1_900),
            )
            .expect("within window"),
            0
        );
        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn two_targets_in_one_camera_are_tracked_independently() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let left = rect_detection(ScanFormat::QrCode, "left-code", 0.05, 0.3, 0.2, 0.4);
        let right = rect_detection(ScanFormat::QrCode, "right-code", 0.7, 0.3, 0.2, 0.4);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[left.clone(), right.clone()],
                start,
            )
            .expect("two codes"),
            2
        );
        for offset in [1_500, 2_500, 3_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &[roi_at(0.06, 0.3, 0.2, 0.4)],
                    start + Duration::from_millis(offset),
                )
                .expect("roi on left only"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[left, right],
                start + Duration::from_millis(4_000),
            )
            .expect("left kept alive, right reappeared"),
            1
        );
        let lines = lines(log.path());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[2]["payload"], "right-code");
    }

    #[test]
    fn one_roi_refreshes_only_one_of_two_identical_targets() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let left = rect_detection(ScanFormat::QrCode, "duplicate", 0.05, 0.3, 0.2, 0.4);
        let right = rect_detection(ScanFormat::QrCode, "duplicate", 0.7, 0.3, 0.2, 0.4);

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[left.clone(), right.clone()],
                start,
            )
            .expect("two identical codes at different positions"),
            2
        );
        for offset in [1_500, 2_500, 3_500] {
            assert_eq!(
                observe_at(
                    &mut log,
                    &camera(),
                    "Camera 0",
                    &[roi_at(0.06, 0.3, 0.2, 0.4)],
                    start + Duration::from_millis(offset),
                )
                .expect("roi on left only"),
                0
            );
        }
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[left, right],
                start + Duration::from_millis(4_000),
            )
            .expect("only the right target reappeared"),
            1
        );
        let lines = lines(log.path());
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|line| line["payload"] == "duplicate"));
    }

    #[test]
    fn decoded_boxes_that_move_are_still_deduped() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[rect_detection(
                    ScanFormat::QrCode,
                    "moving-decoded",
                    0.1,
                    0.3,
                    0.1,
                    0.1
                )],
                start,
            )
            .expect("first"),
            1
        );
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[rect_detection(
                    ScanFormat::QrCode,
                    "moving-decoded",
                    0.2,
                    0.3,
                    0.1,
                    0.1
                )],
                start + Duration::from_millis(1_000),
            )
            .expect("moved"),
            0
        );
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[rect_detection(
                    ScanFormat::QrCode,
                    "moving-decoded",
                    0.3,
                    0.3,
                    0.1,
                    0.1
                )],
                start + Duration::from_millis(2_000),
            )
            .expect("moved again"),
            0
        );
        assert_eq!(lines(log.path()).len(), 1);
    }

    #[test]
    fn overlapping_different_payloads_each_get_a_target() {
        let (_directory, mut log) = temp_log();
        let start = Instant::now();
        let first = rect_detection(ScanFormat::Ean13, "0012345678905", 0.2, 0.2, 0.3, 0.3);
        let second = rect_detection(
            ScanFormat::QrCode,
            "https://example.com",
            0.2,
            0.2,
            0.3,
            0.3,
        );

        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[first.clone(), second.clone()],
                start,
            )
            .expect("two payloads"),
            2
        );
        assert_eq!(
            observe_at(
                &mut log,
                &camera(),
                "Camera 0",
                &[first, second],
                start + Duration::from_millis(500),
            )
            .expect("still deduped"),
            0
        );
        assert_eq!(lines(log.path()).len(), 2);
    }

    /// 真实相机冒烟：多台相机同时观察视野里的码，验证去重与按相机隔离。
    ///
    /// 默认忽略；需要硬件时运行：
    /// `cargo test --lib app::scan_log::tests::real_cameras -- --ignored --nocapture`
    #[test]
    #[ignore = "requires real cameras"]
    fn real_cameras_log_visible_codes_once() {
        use std::collections::BTreeSet;

        use crate::capture::{CaptureSession, initialize, list_cameras};
        use crate::domain::detection::ScanFormats;

        initialize();
        let cameras = list_cameras().expect("enumerate cameras");
        let (_directory, mut log) = temp_log();
        let mut sessions = Vec::new();
        for info in cameras.into_iter().take(4) {
            match CaptureSession::start(info.clone(), ScanFormats::ALL) {
                Ok((session, _wake)) => sessions.push((info, session)),
                Err(error) => println!("skip {}: {error}", info.name),
            }
        }
        assert!(!sessions.is_empty(), "no camera could be started");

        let deadline = Instant::now() + Duration::from_secs(8);
        let mut seen = BTreeSet::new();
        while Instant::now() < deadline {
            for (info, session) in &sessions {
                let snapshot = session.mailbox().take();
                let written = log
                    .observe(&info.id, &info.name, &snapshot.detections, Instant::now())
                    .expect("observe");
                if written > 0 {
                    for detection in snapshot
                        .detections
                        .iter()
                        .filter(|detection| detection.payload.is_some())
                    {
                        seen.insert((info.id.clone(), detection.payload.clone()));
                        println!(
                            "camera {} format {:?} payload {:?}: logged",
                            info.name, detection.format, detection.payload
                        );
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        println!("unique visible codes: {}", seen.len());
        if log.path().exists() {
            println!("{}", fs::read_to_string(log.path()).expect("read log"));
        }
    }
}
