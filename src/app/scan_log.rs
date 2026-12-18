//! 扫码日志：按相机记录识别到的条码/二维码，并对持续可见的同一目标去重。
//!
//! 日志为 JSON Lines，每条一行，追加写入系统数据目录下的 `cam4u/scan-events.jsonl`。
//! 去重键是 `(相机, 码制, 内容)`：同一目标持续出现时只写一条；离开超过窗口后
//! 再次出现才视为新的一次扫码。规则与取舍见
//! `docs/plans/2026-12-18-scan-event-log.md`。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, SecondsFormat};
use serde_json::json;

use crate::domain::camera::CameraId;
use crate::domain::detection::{Detection, DetectionKind, ScanFormat};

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

/// 按 `(相机, 类型, 码制, 内容)` 去重。
///
/// 持续可见时刷新 `last_seen` 但不写新记录；离开窗口后再次出现才写。
/// 首次记录先检查、写盘成功后才调用 [`ScanDeduper::mark`]，
/// 这样一次写失败不会把该目标压制到窗口过期之后。
pub struct ScanDeduper {
    window: Duration,
    last_seen: HashMap<ScanKey, Instant>,
}

impl ScanDeduper {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            last_seen: HashMap::new(),
        }
    }

    fn is_new(&mut self, key: &ScanKey, now: Instant) -> bool {
        self.last_seen
            .retain(|_, last_seen| now.saturating_duration_since(*last_seen) < self.window);
        match self.last_seen.get_mut(key) {
            Some(last_seen) => {
                // 仍在持续可见：刷新时间，但不写新记录。
                *last_seen = now;
                false
            }
            None => true,
        }
    }

    fn mark(&mut self, key: ScanKey, now: Instant) {
        self.last_seen.insert(key, now);
    }

    /// 当前仍可能持续可见的键数量；用于验证过期清理。
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.last_seen.len()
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

    /// 观察一帧中的单个检测；返回是否写入了新记录。
    pub fn record(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detection: &Detection,
        now: Instant,
    ) -> io::Result<bool> {
        self.record_at(camera, camera_name, detection, now, Local::now())
    }

    pub fn record_at(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detection: &Detection,
        now: Instant,
        at: DateTime<Local>,
    ) -> io::Result<bool> {
        let Some(payload) = detection.payload.as_deref() else {
            return Ok(false);
        };
        // 只把 trim 用于过滤空内容；原始内容（可能带对业务有意义的空格/换行）
        // 原样写入并参与去重。
        if payload.trim().is_empty() {
            return Ok(false);
        }
        // 极端情况下上游返回未映射的格式时仍按检测类型落一条，避免日志悄悄丢数据。
        if detection.kind == DetectionKind::Roi {
            return Ok(false);
        }
        let format = detection.format;
        let key = ScanKey::new(camera, detection, payload);
        if !self.deduper.is_new(&key, now) {
            return Ok(false);
        }
        // 上一个写入还在退避期内：跳过，等窗口结束再试。
        if self.retry_at.is_some_and(|retry_at| now < retry_at) {
            return Ok(false);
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
            return Err(error);
        }
        self.retry_at = None;
        // 写盘成功后才标记已记录；失败时下一帧会重试同一目标。
        self.deduper.mark(key, now);
        Ok(true)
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

        assert!(
            log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("first")
        );
        assert!(
            !log.record_at(&camera(), "Camera 0", &barcode, now, stamp())
                .expect("duplicate")
        );

        assert_eq!(lines(log.path()).len(), 1);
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
            &detection(ScanFormat::QrCode, "a"),
            start,
            stamp(),
        )
        .expect("first");
        log.record_at(
            &camera(),
            "Camera 0",
            &detection(ScanFormat::QrCode, "b"),
            start,
            stamp(),
        )
        .expect("second");
        assert_eq!(log.deduper.len(), 2);

        log.record_at(
            &camera(),
            "Camera 0",
            &detection(ScanFormat::QrCode, "c"),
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
                for detection in snapshot.detections.iter() {
                    if detection.payload.is_some() {
                        seen.insert((info.id.clone(), detection.payload.clone()));
                        let written = log
                            .record(&info.id, &info.name, detection, Instant::now())
                            .expect("record");
                        println!(
                            "camera {} format {:?} payload {:?}: {}",
                            info.name,
                            detection.format,
                            detection.payload,
                            if written { "logged" } else { "deduped" }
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
