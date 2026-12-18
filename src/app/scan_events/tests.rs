use super::*;
use chrono::TimeZone;

use crate::domain::detection::{
    DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
};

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

fn camera() -> CameraId {
    CameraId::from("cam0")
}

fn stamp() -> DateTime<Local> {
    Local
        .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
        .single()
        .expect("valid local time")
}

#[test]
fn emits_one_event_per_new_target_with_shared_timestamp() {
    let mut producer = ScanProducer::new();
    let now = Instant::now();
    let events = producer.observe(
        &camera(),
        "Camera 0",
        &[
            detection(ScanFormat::QrCode, "first"),
            detection(ScanFormat::Code128, "second"),
            detection(ScanFormat::QrCode, "first"),
        ],
        now,
        stamp(),
    );

    assert_eq!(events.len(), 2);
    assert_eq!(events[0].payload, "first");
    assert_eq!(events[1].payload, "second");
    assert_eq!(events[0].time, events[1].time);
    assert!(
        events[0].time.starts_with("2026-12-18T09:15:04.000"),
        "unexpected timestamp: {}",
        events[0].time
    );

    assert!(
        producer
            .observe(
                &camera(),
                "Camera 0",
                &[detection(ScanFormat::QrCode, "first")],
                now + std::time::Duration::from_millis(500),
                stamp(),
            )
            .is_empty()
    );
}

#[test]
fn roi_alone_emits_no_event() {
    let mut producer = ScanProducer::new();
    let roi = Detection {
        rect: NormalizedRect {
            x: 0.2,
            y: 0.2,
            width: 0.1,
            height: 0.1,
        },
        quad: None,
        kind: DetectionKind::Roi,
        format: None,
        payload: None,
    };
    assert!(
        producer
            .observe(&camera(), "Camera 0", &[roi], Instant::now(), stamp())
            .is_empty()
    );
}

#[test]
fn active_events_replays_current_decoded_targets_with_replay_timestamp() {
    let mut producer = ScanProducer::new();
    let now = Instant::now();
    let original = producer.observe(
        &camera(),
        "Camera 0",
        &[
            detection(ScanFormat::QrCode, "visible"),
            Detection {
                rect: NormalizedRect {
                    x: 0.2,
                    y: 0.2,
                    width: 0.1,
                    height: 0.1,
                },
                quad: None,
                kind: DetectionKind::Roi,
                format: None,
                payload: None,
            },
        ],
        now,
        stamp(),
    );
    assert_eq!(original.len(), 1, "only the decoded target emits an event");

    // 用不同的重放时刻，确保重放事件按约定使用本次重放时间而非旧时间。
    let replay_at = stamp() + chrono::Duration::seconds(30);
    let replay = producer.active_events(&camera(), "Camera 0", now, replay_at);
    assert_eq!(replay.len(), 1);
    let event = &replay[0];
    assert_eq!(event.v, original[0].v);
    assert_eq!(event.camera_id, original[0].camera_id);
    assert_eq!(event.camera, original[0].camera);
    assert_eq!(event.format, original[0].format);
    assert_eq!(event.payload, original[0].payload);
    assert_ne!(event.time, original[0].time);
    assert_eq!(
        event.time,
        replay_at.to_rfc3339_opts(SecondsFormat::Millis, false)
    );
}

#[test]
fn active_events_excludes_expired_targets() {
    let mut producer = ScanProducer::new();
    let now = Instant::now();
    producer.observe(
        &camera(),
        "Camera 0",
        &[detection(ScanFormat::QrCode, "expired")],
        now,
        stamp(),
    );
    assert!(
        producer
            .active_events(
                &camera(),
                "Camera 0",
                now + crate::domain::scan::DEDUP_WINDOW,
                stamp(),
            )
            .is_empty()
    );
}

#[test]
fn remove_camera_forgets_targets_so_same_code_emits_again() {
    let mut producer = ScanProducer::new();
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "replugged");
    assert_eq!(
        producer
            .observe(
                &camera(),
                "Camera 0",
                std::slice::from_ref(&barcode),
                now,
                stamp(),
            )
            .len(),
        1
    );
    producer.remove_camera(&camera());
    assert_eq!(
        producer
            .observe(&camera(), "Camera 0", &[barcode], now, stamp())
            .len(),
        1
    );
}

#[test]
fn clear_lets_current_target_emit_again() {
    let mut producer = ScanProducer::new();
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "again");
    assert_eq!(
        producer
            .observe(
                &camera(),
                "Camera 0",
                std::slice::from_ref(&barcode),
                now,
                stamp(),
            )
            .len(),
        1
    );
    producer.clear();
    assert_eq!(
        producer
            .observe(
                &camera(),
                "Camera 0",
                std::slice::from_ref(&barcode),
                now,
                stamp(),
            )
            .len(),
        1
    );
}
