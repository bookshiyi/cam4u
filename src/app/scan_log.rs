//! 扫码日志：按相机记录识别到的条码/二维码，并对持续可见的同一目标去重。
//!
//! 日志为 JSON Lines，每条一行，追加写入系统数据目录下的 `cam4u/scan-events.jsonl`。
//! 去重键是 `(相机, 码制, 内容)`：同一目标持续出现时只写一条；离开超过窗口后
//! 再次出现才视为新的一次扫码。规则与取舍见 `docs/scan-log-plan.md`。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, SecondsFormat};
use serde_json::json;

use crate::domain::camera::CameraId;
use crate::domain::detection::{Detection, ScanFormat};

/// 同一目标离开画面多久后再次出现才记为新的一条。
pub const DEDUP_WINDOW: Duration = Duration::from_secs(2);

/// 日志位置：`CAM4U_SCAN_LOG` 优先，否则使用系统数据目录下的 `cam4u/scan-events.jsonl`。
pub fn scan_log_path() -> PathBuf {
    let override_path = std::env::var_os("CAM4U_SCAN_LOG").filter(|value| !value.is_empty());
    resolve_log_path(override_path).unwrap_or_else(default_log_path)
}

fn resolve_log_path(override_path: Option<std::ffi::OsString>) -> Option<PathBuf> {
    override_path.map(PathBuf::from)
}

fn default_log_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cam4u")
        .join("scan-events.jsonl")
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ScanKey {
    camera: CameraId,
    format: ScanFormat,
    payload: String,
}

/// 按 `(相机, 码制, 内容)` 去重。
///
/// 每次观察先清掉超过窗口没有再次出现的键，再更新时间戳：
/// 插入返回 `None` 说明这是首次出现或离开足够久，需要写一条新日志；
/// 返回 `Some` 说明该目标仍在持续可见，只刷新时间。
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

    pub fn observe(
        &mut self,
        camera: &CameraId,
        format: ScanFormat,
        payload: &str,
        now: Instant,
    ) -> bool {
        let key = ScanKey {
            camera: camera.clone(),
            format,
            payload: payload.to_string(),
        };
        self.last_seen
            .retain(|_, last_seen| now.saturating_duration_since(*last_seen) < self.window);
        self.last_seen.insert(key, now).is_none()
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
}

impl ScanLog {
    pub fn new(path: PathBuf) -> Self {
        Self::with_window(path, DEDUP_WINDOW)
    }

    pub fn with_window(path: PathBuf, window: Duration) -> Self {
        Self {
            path,
            file: None,
            deduper: ScanDeduper::new(window),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 清空去重状态；重新打开开关时让当前画面里的码立即记录。
    pub fn reset(&mut self) {
        self.deduper = ScanDeduper::new(self.deduper.window);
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
        let (Some(format), Some(payload)) = (detection.format, detection.payload.as_deref()) else {
            return Ok(false);
        };
        let payload = payload.trim();
        if payload.is_empty() || !self.deduper.observe(camera, format, payload, now) {
            return Ok(false);
        }

        let line = json!({
            "time": at.to_rfc3339_opts(SecondsFormat::Millis, false),
            "camera_id": camera.as_str(),
            "camera": camera_name,
            "format": format.key(),
            "format_label": format.label().to_string(),
            "payload": payload,
        })
        .to_string();

        if let Some(parent) = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => self.file.insert(
                OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.path)?,
            ),
        };
        writeln!(file, "{line}")?;
        file.flush()?;
        Ok(true)
    }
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
        for offset in [100, 500, 1_000, 1_900] {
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
                start + DEDUP_WINDOW + Duration::from_millis(1),
                stamp(),
            )
            .expect("reappeared")
        );

        assert_eq!(lines(log.path()).len(), 2);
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
    fn detections_without_payload_or_format_are_ignored() {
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
