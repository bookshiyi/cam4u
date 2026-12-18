use super::*;
use std::time::Duration;

use chrono::{SecondsFormat, TimeZone};

use crate::domain::camera::CameraId;
use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
};
use crate::domain::scan::ScanKey;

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

fn stamp() -> chrono::DateTime<chrono::Local> {
    chrono::Local
        .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
        .single()
        .expect("valid local time")
}

fn event(format: ScanFormat, payload: &str) -> ScanEvent {
    event_from(&camera(), "Camera 0", &detection(format, payload))
}

fn event_from(camera: &CameraId, name: &str, detection: &Detection) -> ScanEvent {
    ScanKey::from_detection(camera, detection)
        .expect("decoded detection")
        .event(name, stamp().to_rfc3339_opts(SecondsFormat::Millis, false))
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
fn first_event_writes_one_json_line() {
    let (_directory, mut log) = temp_log();
    let now = Instant::now();

    let written = log
        .deliver(&[event(ScanFormat::Ean13, "6901234567892")], now)
        .expect("write");

    assert_eq!(written, 1);
    let lines = lines(log.path());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["v"], 1);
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
fn trailing_partial_line_is_repaired_before_appending() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    let first = event(ScanFormat::QrCode, "valid-before-crash");
    fs::write(&path, format!("{}\n{{\"truncated\":", first.to_json_line()))
        .expect("seed partial line");
    let mut log = ScanLog::new(path.clone());

    assert_eq!(
        log.deliver(&[event(ScanFormat::QrCode, "after-repair")], Instant::now(),)
            .expect("write after repair"),
        1
    );
    let lines = lines(&path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["payload"], "valid-before-crash");
    assert_eq!(lines[1]["payload"], "after-repair");
}

#[test]
fn writes_multiple_events_in_one_batch_in_order() {
    let (_directory, mut log) = temp_log();
    let now = Instant::now();

    let written = log
        .deliver(
            &[
                event(ScanFormat::QrCode, "first"),
                event(ScanFormat::Code128, "second"),
            ],
            now,
        )
        .expect("write");

    assert_eq!(written, 2);
    let lines = lines(log.path());
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["payload"], "first");
    assert_eq!(lines[1]["payload"], "second");
}

#[test]
fn empty_batch_creates_no_file() {
    let (_directory, mut log) = temp_log();
    assert_eq!(log.deliver(&[], Instant::now()).expect("noop"), 0);
    assert!(!log.path().exists());
}

#[test]
fn failed_write_queues_event_and_retries_after_the_path_is_fixed() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    // 先让目标路径是一个目录，确保 open 失败。
    fs::create_dir(&path).expect("create conflicting dir");
    let mut log = ScanLog::new(path.clone());
    let now = Instant::now();
    let scan = event(ScanFormat::QrCode, "retry-me");

    assert!(log.deliver(std::slice::from_ref(&scan), now).is_err());
    // 退避窗口内直接跳过，既不报错也不再产生 syscall；事件仍在 pending。
    assert_eq!(
        log.deliver(&[], now + Duration::from_secs(1))
            .expect("backoff skips without error"),
        0
    );
    fs::remove_dir(&path).expect("remove conflicting dir");

    assert_eq!(
        log.deliver(&[], now + WRITE_RETRY_DELAY)
            .expect("retry after the backoff window"),
        1,
        "the single queued event is flushed once the path recovers"
    );
    let lines = lines(&path);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["payload"], "retry-me");
}

#[test]
fn events_arriving_during_backoff_are_flushed_in_order() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    fs::create_dir(&path).expect("create conflicting dir");
    let mut log = ScanLog::new(path.clone());
    let now = Instant::now();

    assert!(
        log.deliver(&[event(ScanFormat::QrCode, "first")], now)
            .is_err()
    );
    assert_eq!(
        log.deliver(
            &[event(ScanFormat::QrCode, "second")],
            now + Duration::from_secs(1),
        )
        .expect("buffered during backoff"),
        0
    );
    fs::remove_dir(&path).expect("remove conflicting dir");

    assert_eq!(
        log.deliver(&[], now + WRITE_RETRY_DELAY)
            .expect("flush pending"),
        2
    );
    let lines = lines(&path);
    assert_eq!(lines[0]["payload"], "first");
    assert_eq!(lines[1]["payload"], "second");
}

#[test]
fn a_persistent_failure_keeps_failing_after_each_backoff() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    fs::create_dir(&path).expect("create conflicting dir");
    let mut log = ScanLog::new(path);
    let scan = event(ScanFormat::QrCode, "still-broken");
    let now = Instant::now();

    assert!(log.deliver(&[scan], now).is_err());
    assert!(
        log.deliver(&[], now + WRITE_RETRY_DELAY).is_err(),
        "the error must reappear after the cooldown instead of being suppressed forever"
    );
    assert!(
        log.deliver(&[], now + WRITE_RETRY_DELAY * 2).is_err(),
        "persistent failure must keep reporting after every backoff window"
    );
}

#[test]
fn closing_the_log_clears_pending_and_reopens_on_next_event() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    fs::create_dir(&path).expect("conflicting dir");
    let mut log = ScanLog::new(path.clone());
    let now = Instant::now();
    assert!(
        log.deliver(&[event(ScanFormat::Ean13, "dropped")], now)
            .is_err()
    );
    fs::remove_dir(&path).expect("remove conflicting dir");

    log.close();
    // 使用与失败同一时刻：close 必须同时清掉退避时间，才能立即写新事件。
    assert_eq!(
        log.deliver(&[event(ScanFormat::Ean13, "fresh")], now)
            .expect("after close"),
        1
    );
    let lines = lines(&path);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["payload"], "fresh");
}

#[test]
fn close_reopens_a_rotated_file_on_next_delivery() {
    let (_directory, mut log) = temp_log();
    let now = Instant::now();

    assert_eq!(
        log.deliver(&[event(ScanFormat::Ean13, "first")], now)
            .expect("first"),
        1
    );
    log.close();
    // 模拟外部轮转/删除后重新打开：旧句柄必须已释放，新事件写入新文件。
    fs::remove_file(log.path()).expect("rotate log");
    assert_eq!(
        log.deliver(&[event(ScanFormat::Ean13, "second")], now)
            .expect("after close"),
        1
    );
    let lines = lines(log.path());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["payload"], "second");
}

#[test]
fn pending_queue_is_bounded_and_drops_oldest() {
    let directory = tempfile::tempdir().expect("temp dir");
    let path = directory.path().join("scan-events.jsonl");
    fs::create_dir(&path).expect("conflicting dir");
    let mut log = ScanLog::new(path.clone());
    let now = Instant::now();
    assert!(
        log.deliver(&[event(ScanFormat::QrCode, "seed")], now)
            .is_err()
    );

    for index in 0..MAX_PENDING_EVENTS {
        log.deliver(
            &[event(ScanFormat::QrCode, &format!("code-{index}"))],
            now + Duration::from_secs(1),
        )
        .expect("buffered during backoff");
    }
    assert_eq!(log.pending.len(), MAX_PENDING_EVENTS);
    // deliver 内部在溢出时淘汰最旧事件；seed 和 code-0 都应已被淘汰。
    log.deliver(
        &[event(ScanFormat::QrCode, "last")],
        now + Duration::from_secs(1),
    )
    .expect("buffered during backoff");

    fs::remove_dir(&path).expect("remove conflicting dir");
    assert_eq!(
        log.deliver(&[], now + WRITE_RETRY_DELAY)
            .expect("flush pending"),
        MAX_PENDING_EVENTS
    );
    let lines = lines(&path);
    assert_eq!(lines.len(), MAX_PENDING_EVENTS);
    assert_eq!(lines[0]["payload"], "code-1");
    assert_eq!(lines[MAX_PENDING_EVENTS - 1]["payload"], "last");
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
    log.deliver(&[event(ScanFormat::Ean13, "tighten")], Instant::now())
        .expect("write");

    let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[cfg(unix)]
#[test]
fn log_file_is_private_to_the_current_user() {
    use std::os::unix::fs::PermissionsExt as _;

    let (_directory, mut log) = temp_log();
    log.deliver(&[event(ScanFormat::Ean13, "private")], Instant::now())
        .expect("write");

    let mode = fs::metadata(log.path())
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "scan payloads may contain sensitive data");
}

#[test]
fn jsonl_escapes_quotes_newlines_and_unicode() {
    let (_directory, mut log) = temp_log();
    let payload = "line1 \"quoted\"\nline2 中文";

    log.deliver(&[event(ScanFormat::QrCode, payload)], Instant::now())
        .expect("write");

    let lines = lines(log.path());
    assert_eq!(lines[0]["payload"], payload);
}

#[test]
fn analyzed_fixture_keeps_its_format_and_is_logged_once() {
    let image = image::load_from_memory(include_bytes!("../../../tests/fixtures/code128.png"))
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

    let mut producer = crate::app::scan_events::ScanProducer::new();
    let now = Instant::now();
    let events = producer.observe(&camera(), "Camera 0", &detections, now, stamp());
    assert_eq!(events.len(), 1);
    assert!(
        producer
            .observe(
                &camera(),
                "Camera 0",
                &detections,
                now + Duration::from_millis(100),
                stamp()
            )
            .is_empty()
    );

    let (_directory, mut log) = temp_log();
    assert_eq!(log.deliver(&events, now).expect("write"), 1);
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
    let mut producer = crate::app::scan_events::ScanProducer::new();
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
    let mut logged = 0usize;
    while Instant::now() < deadline {
        for (info, session) in &sessions {
            let snapshot = session.mailbox().take();
            for detection in snapshot.detections.iter() {
                if detection.payload.is_some() {
                    seen.insert((info.id.clone(), detection.payload.clone()));
                }
            }
            let now = Instant::now();
            let events = producer.observe(
                &info.id,
                &info.name,
                &snapshot.detections,
                now,
                chrono::Local::now(),
            );
            if !events.is_empty() {
                logged += log.deliver(&events, now).expect("record");
                println!("camera {} produced {} event(s)", info.name, events.len());
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    println!(
        "unique visible codes: {seen_len}, logged events: {logged}",
        seen_len = seen.len()
    );
    if log.path().exists() {
        println!("{}", fs::read_to_string(log.path()).expect("read log"));
    }
}
