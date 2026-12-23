use super::*;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use chrono::{SecondsFormat, TimeZone};
use serde_json::Value;

use crate::domain::detection::{
    DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
};
use crate::domain::frame::Frame;
use crate::test_service::TestService;

fn camera() -> CameraId {
    CameraId::from("cam0")
}

fn cameras(ids: &[&CameraId]) -> BTreeSet<CameraId> {
    ids.iter().map(|id| (*id).clone()).collect()
}

fn detection(format: ScanFormat, payload: &str) -> Detection {
    Detection {
        rect: NormalizedRect {
            x: 0.1,
            y: 0.1,
            width: 0.6,
            height: 0.6,
        },
        quad: Some(NormalizedQuad {
            top_left: NormalizedPoint::new(0.1, 0.1),
            top_right: NormalizedPoint::new(0.7, 0.1),
            bottom_right: NormalizedPoint::new(0.7, 0.7),
            bottom_left: NormalizedPoint::new(0.1, 0.7),
        }),
        kind: if format == ScanFormat::QrCode {
            DetectionKind::QrCode
        } else {
            DetectionKind::Barcode
        },
        format: Some(format),
        payload: Some(payload.to_string()),
    }
}

fn stamp() -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
        .single()
        .expect("valid local time")
}

fn http_get(addr: &str, path: &str) -> (u16, Vec<u8>) {
    let mut stream = TcpStream::connect(addr).expect("connect test service");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .expect("write request");
    stream.flush().expect("flush");
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("status");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status code");
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).expect("header") == 0 || header == "\r\n" {
            break;
        }
    }
    let mut body = Vec::new();
    reader.read_to_end(&mut body).expect("body");
    (status, body)
}

fn service_addr(service: &TestService) -> String {
    service
        .base_url()
        .strip_prefix("http://")
        .expect("base url")
        .to_string()
}

fn service_events(service: &TestService) -> Vec<Value> {
    let addr = service_addr(service);
    let (status, body) = http_get(&addr, "/events");
    assert_eq!(status, 200);
    let parsed: Value = serde_json::from_slice(&body).expect("events json");
    parsed["events"].as_array().cloned().unwrap_or_default()
}

fn wait_for_events(service: &TestService, expected: usize) -> Vec<Value> {
    // 并行测试下首次系统字体加载 + PNG 编码可能短暂排队，给后台发送线程留出余量。
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let events = service_events(service);
        if events.len() >= expected {
            return events;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected} webhook event(s), got {}",
            events.len()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn log_events(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("read scan log")
        .lines()
        .map(|line| serde_json::from_str(line).expect("valid JSONL line"))
        .collect()
}

fn sample_detections(payload: &str) -> Arc<Vec<Detection>> {
    Arc::new(vec![detection(ScanFormat::QrCode, payload)])
}

fn gray_frame(width: u32, height: u32) -> Frame {
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let (chunks, _) = pixels.as_chunks_mut::<4>();
    for pixel in chunks {
        pixel.copy_from_slice(&[120, 130, 140, 255]);
    }
    Frame::from_bgra(width, height, pixels, 30.0)
}

fn wait_webhook_idle(pipeline: &ScanPipeline) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pipeline.webhook.is_idle() {
        assert!(
            Instant::now() < deadline,
            "pipeline webhook did not become idle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn observe_once_fans_out_same_event_to_log_and_webhook() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) =
        ScanPipeline::new(log_path.clone(), &service.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    pipeline.set_logging(true, &known, stamp());

    let detections = sample_detections("fanout");
    let now = Instant::now();
    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    assert_eq!(outcome.log.expect("log result").expect("write"), 1);

    let webhook_event = wait_for_events(&service, 1).remove(0);
    let log_event = log_events(&log_path).remove(0);
    for key in ["v", "time", "camera_id", "camera", "format", "payload"] {
        assert_eq!(log_event[key], webhook_event[key], "field {key} must match");
    }
    assert_eq!(log_event["payload"], "fanout");

    // 持续可见的同一目标不应再次写入或推送。
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp(),
    );
    assert_eq!(outcome.log.expect("log result").expect("noop"), 0);
    assert_eq!(log_events(&log_path).len(), 1);
    assert_eq!(service_events(&service).len(), 1);
}

#[test]
fn enabling_log_replays_active_targets_only_to_log() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) =
        ScanPipeline::new(log_path.clone(), &service.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let detections = sample_detections("already-visible");
    let now = Instant::now();

    // Webhook 已在跟踪该目标并发送过一次。
    pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    wait_for_events(&service, 1);

    let known = cameras(&[&cam]);
    let opened_at = stamp();
    pipeline.set_logging(true, &known, opened_at);
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp() + chrono::Duration::seconds(5),
    );
    assert_eq!(outcome.log.expect("log result").expect("replay"), 1);
    let logs = log_events(&log_path);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["payload"], "already-visible");
    assert_eq!(
        logs[0]["time"],
        opened_at.to_rfc3339_opts(SecondsFormat::Millis, false),
        "replay event time must be the log-open moment"
    );
    // 日志开启后重放不应再次触发 Webhook。
    wait_webhook_idle(&pipeline);
    assert_eq!(service_events(&service).len(), 1);
}

#[test]
fn switching_webhook_url_replays_active_targets_only_to_webhook() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let first = TestService::start_at("127.0.0.1:0").expect("start first service");
    let second = TestService::start_at("127.0.0.1:0").expect("start second service");
    let (mut pipeline, error) = ScanPipeline::new(log_path.clone(), &first.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    pipeline.set_logging(true, &known, stamp());
    let detections = sample_detections("switched");
    let now = Instant::now();

    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    assert_eq!(outcome.log.expect("log").expect("write"), 1);
    wait_for_events(&first, 1);
    assert_eq!(log_events(&log_path).len(), 1);

    let switched_at = stamp() + chrono::Duration::seconds(10);
    let change = pipeline
        .configure_webhook(&second.hook_url(), true, false, &known, switched_at)
        .expect("switch webhook");
    assert!(change.url_changed);
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp() + chrono::Duration::seconds(20),
    );
    assert_eq!(
        outcome.log.expect("log").expect("no duplicate"),
        0,
        "switching Webhook must not replay into the log"
    );
    assert_eq!(log_events(&log_path).len(), 1);
    let events = wait_for_events(&second, 1);
    assert_eq!(events[0]["payload"], "switched");
    assert_eq!(
        events[0]["time"],
        switched_at.to_rfc3339_opts(SecondsFormat::Millis, false),
        "replay event time must be the URL-switch moment"
    );
    assert_eq!(service_events(&first).len(), 1);
}

#[test]
fn disabling_both_consumers_clears_tracker_and_allows_same_target_again() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let (mut pipeline, error) = ScanPipeline::new(log_path.clone(), "", false, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    pipeline.set_logging(true, &known, stamp());
    let detections = sample_detections("repeat-after-idle");
    let now = Instant::now();

    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    assert_eq!(outcome.log.expect("log").expect("write"), 1);

    pipeline.set_logging(false, &known, stamp());
    // 重新开启但不登记 replay：只有 producer 真被清空才会重新产出事件。
    pipeline.set_logging(true, &BTreeSet::new(), stamp());
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp(),
    );
    assert_eq!(outcome.log.expect("log").expect("write again"), 1);
    assert_eq!(log_events(&log_path).len(), 2);
}

#[test]
fn disabled_webhook_recovers_on_same_url_with_replay() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, _) = ScanPipeline::new(log_path, "", false, false);
    // 模拟启动时发送线程失败：配置 URL 仍存在且总开关开启，但 Webhook 处于 disabled。
    pipeline.webhook = Webhook::disabled();
    pipeline.webhook_enabled = true;
    pipeline.webhook_url = service.hook_url();
    assert!(pipeline.webhook_configured());
    assert!(!pipeline.webhook_running());

    let cam = camera();
    let detections = sample_detections("recovered-without-url-change");
    let now = Instant::now();
    // 生产者已在跟踪当前目标，但 disabled Webhook 无法发送。
    let original_at = stamp();
    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, original_at);
    assert!(outcome.log.is_none());
    assert!(service_events(&service).is_empty());

    let known = cameras(&[&cam]);
    let recovered_at = original_at + chrono::Duration::seconds(15);
    let change = pipeline
        .configure_webhook(&service.hook_url(), true, false, &known, recovered_at)
        .expect("recover worker with same URL");
    assert!(!change.url_changed);
    assert!(change.activated);
    assert!(pipeline.webhook_running());

    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        original_at + chrono::Duration::seconds(30),
    );
    let events = wait_for_events(&service, 1);
    assert_eq!(events[0]["payload"], "recovered-without-url-change");
    assert_eq!(
        events[0]["time"],
        recovered_at.to_rfc3339_opts(SecondsFormat::Millis, false),
        "replay event time must be the recovery moment"
    );
}

#[test]
fn failed_webhook_config_keeps_previous_runtime_state() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path, &service.hook_url(), true, true);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    let error = pipeline
        .configure_webhook("ftp://invalid.test/hook", true, false, &known, stamp())
        .expect_err("invalid URL must fail");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(pipeline.webhook_url(), service.hook_url());
    assert!(pipeline.include_scan_image());

    // 旧 Webhook 仍能正常投递。
    let detections = sample_detections("still-old-target");
    pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, Instant::now(), stamp());
    let events = wait_for_events(&service, 1);
    assert_eq!(events[0]["payload"], "still-old-target");
}

#[test]
fn remove_camera_clears_targets_and_replay_flags() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path.clone(), "", false, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    let detections = sample_detections("replugged");
    let now = Instant::now();
    pipeline.set_logging(true, &known, stamp());
    assert!(pipeline.log_replay.contains(&cam));
    pipeline.remove_camera(&cam);
    assert!(pipeline.log_replay.is_empty());
    assert!(pipeline.log_replay_at.is_none());

    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    assert_eq!(outcome.log.expect("log").expect("write"), 1);

    pipeline
        .configure_webhook(&service.hook_url(), true, false, &known, stamp())
        .expect("configure webhook for replay test");
    assert!(pipeline.webhook_replay.contains(&cam));
    pipeline.remove_camera(&cam);
    assert!(pipeline.webhook_replay.is_empty());
    assert!(pipeline.webhook_replay_at.is_none());

    // 目标也已随之清理：同一码应作为新会话目标写入。
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp(),
    );
    assert_eq!(
        outcome.log.expect("log").expect("new session target"),
        1,
        "removed camera's old target must not suppress a new session"
    );
    assert_eq!(log_events(&log_path).len(), 2);
}

#[test]
fn replay_events_use_recorded_operation_timestamp() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path, &service.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let detections = sample_detections("time-check");
    let now = Instant::now();
    let original_at = stamp();
    pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, original_at);
    let first = wait_for_events(&service, 1).remove(0);
    assert_eq!(
        first["time"],
        original_at.to_rfc3339_opts(SecondsFormat::Millis, false)
    );

    let known = cameras(&[&cam]);
    let second = TestService::start_at("127.0.0.1:0").expect("start second service");
    let switched_at = original_at + chrono::Duration::seconds(30);
    pipeline
        .configure_webhook(&second.hook_url(), true, false, &known, switched_at)
        .expect("switch");
    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        original_at + chrono::Duration::seconds(60),
    );
    let replay = wait_for_events(&second, 1).remove(0);
    assert_eq!(replay["payload"], "time-check");
    assert_eq!(
        replay["time"],
        switched_at.to_rfc3339_opts(SecondsFormat::Millis, false)
    );
}

#[test]
fn configure_webhook_normalizes_url_and_tracks_image_changes() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let (mut pipeline, error) = ScanPipeline::new(log_path, "", false, false);
    assert!(error.is_none());
    let known = BTreeSet::new();

    let change = pipeline
        .configure_webhook(" HTTP://127.0.0.1:8765/hook ", true, true, &known, stamp())
        .expect("configure");
    assert!(change.url_changed);
    assert!(change.image_changed);
    assert_eq!(pipeline.webhook_url(), "http://127.0.0.1:8765/hook");
    assert!(pipeline.include_scan_image());

    let change = pipeline
        .configure_webhook("http://127.0.0.1:8765/hook", true, true, &known, stamp())
        .expect("same config");
    assert!(!change.url_changed);
    assert!(!change.image_changed);
    assert!(!change.activated);
}

#[test]
fn pipeline_forwards_frame_only_when_include_scan_image_enabled() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path, &service.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    let frame = gray_frame(80, 60);

    let detections = sample_detections("without-image");
    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        Some(&frame),
        Instant::now(),
        stamp(),
    );
    let first = wait_for_events(&service, 1).remove(0);
    assert!(first.get("image").is_none());

    let change = pipeline
        .configure_webhook(&service.hook_url(), true, true, &known, stamp())
        .expect("enable image");
    assert!(change.image_changed);
    let detections = sample_detections("with-image");
    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        Some(&frame),
        Instant::now() + Duration::from_millis(200),
        stamp(),
    );
    let events = wait_for_events(&service, 2);
    let second = &events[1];
    assert_eq!(second["payload"], "with-image");
    assert_eq!(second["image"]["mime"], "image/png");
    assert_eq!(second["image"]["width"], 80);
    assert_eq!(second["image"]["height"], 60);
}

#[test]
fn pipeline_log_write_failure_keeps_tracking_and_flushes_after_recovery() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    fs::create_dir(&log_path).expect("conflicting dir");
    let (mut pipeline, error) = ScanPipeline::new(log_path.clone(), "", false, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    pipeline.set_logging(true, &known, stamp());
    let detections = sample_detections("log-recovery");
    let now = Instant::now();

    let outcome = pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    assert!(outcome.log.expect("log result").is_err());
    // producer 已登记目标：下一帧不应重复产出新事件；退避期内只缓存。
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(200),
        stamp(),
    );
    assert_eq!(outcome.log.expect("log result").expect("backoff"), 0);
    assert!(!log_path.is_file());

    // 退避期内持续刷新同一目标，避免它超过 2 秒窗口被当成重新出现。
    for offset_ms in [1_500, 3_000, 4_000] {
        let outcome = pipeline.observe_snapshot(
            &cam,
            "Camera 0",
            &detections,
            None,
            now + Duration::from_millis(offset_ms),
            stamp(),
        );
        assert_eq!(
            outcome.log.expect("log result").expect("backoff"),
            0,
            "offset {offset_ms}ms"
        );
    }
    fs::remove_dir(&log_path).expect("remove conflicting dir");
    let outcome = pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_secs(5),
        stamp(),
    );
    assert_eq!(outcome.log.expect("log result").expect("flush"), 1);
    let logs = log_events(&log_path);
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["payload"], "log-recovery");
}

#[test]
fn disabled_webhook_keeps_url_without_observing_or_sending() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path, &service.hook_url(), false, false);
    assert!(error.is_none());
    assert!(!pipeline.webhook_enabled());
    assert_eq!(pipeline.webhook_url(), service.hook_url());
    assert!(!pipeline.observing());

    let cam = camera();
    let known = cameras(&[&cam]);
    let detections = sample_detections("while-disabled");
    let now = Instant::now();
    pipeline.observe_snapshot(&cam, "Camera 0", &detections, None, now, stamp());
    std::thread::sleep(Duration::from_millis(80));
    assert!(service_events(&service).is_empty());

    let enabled_at = stamp() + chrono::Duration::seconds(5);
    let change = pipeline
        .configure_webhook(&service.hook_url(), true, false, &known, enabled_at)
        .expect("enable webhook");
    assert!(!change.url_changed);
    assert!(change.enabled_changed);
    assert!(change.activated);
    assert!(pipeline.observing());

    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &detections,
        None,
        now + Duration::from_millis(100),
        enabled_at,
    );
    let events = wait_for_events(&service, 1);
    assert_eq!(events[0]["payload"], "while-disabled");
    assert_eq!(
        events[0]["time"],
        enabled_at.to_rfc3339_opts(SecondsFormat::Millis, false),
        "enabling replay uses the enable moment"
    );
}

#[test]
fn disabling_webhook_stops_sending_but_keeps_url() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let (mut pipeline, error) = ScanPipeline::new(log_path, &service.hook_url(), true, false);
    assert!(error.is_none());
    let cam = camera();
    let known = cameras(&[&cam]);
    let now = Instant::now();
    let first = sample_detections("before-off");
    pipeline.observe_snapshot(&cam, "Camera 0", &first, None, now, stamp());
    wait_for_events(&service, 1);

    let change = pipeline
        .configure_webhook(&service.hook_url(), false, false, &known, stamp())
        .expect("disable webhook");
    assert!(!change.url_changed);
    assert!(change.enabled_changed);
    assert!(!pipeline.webhook_enabled());
    assert_eq!(pipeline.webhook_url(), service.hook_url());
    assert!(!pipeline.observing());
    assert!(pipeline.webhook_replay.is_empty());

    let second = sample_detections("after-off");
    pipeline.observe_snapshot(
        &cam,
        "Camera 0",
        &second,
        None,
        now + Duration::from_millis(200),
        stamp(),
    );
    wait_webhook_idle(&pipeline);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(service_events(&service).len(), 1);
}

#[test]
fn enabled_webhook_rejects_empty_url_on_start_and_configure() {
    let directory = tempfile::tempdir().expect("temp dir");
    let log_path = directory.path().join("scan-events.jsonl");
    let (mut pipeline, error) = ScanPipeline::new(log_path, "", true, false);
    assert!(error.is_some());
    assert!(!pipeline.webhook_enabled());
    assert!(!pipeline.observing());

    let error = pipeline
        .configure_webhook("", true, false, &BTreeSet::new(), stamp())
        .expect_err("enabled webhook without URL must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!pipeline.webhook_enabled());
}

#[test]
fn enabled_invalid_url_start_clears_enabled_state() {
    let directory = tempfile::tempdir().expect("temp dir");
    let (pipeline, error) = ScanPipeline::new(
        directory.path().join("scan-events.jsonl"),
        "ftp://invalid.test/hook",
        true,
        false,
    );
    assert!(error.is_some());
    assert!(!pipeline.webhook_enabled());
    assert!(!pipeline.webhook_configured());
    assert!(!pipeline.webhook_running());
    assert!(!pipeline.observing());
}
