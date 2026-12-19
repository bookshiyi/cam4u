//! Webhook → 本机测试服务的端到端测试：验证共享 `ScanEvent` schema 与图片端点。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Local, SecondsFormat, TimeZone};

use cam4u::app::scan_events::ScanProducer;
use cam4u::domain::camera::CameraId;
use cam4u::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
};
use cam4u::domain::frame::Frame;
use cam4u::test_service::TestService;
use cam4u::webhook::Webhook;
use serde_json::Value;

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

fn sample_detection(payload: &str) -> Detection {
    Detection {
        rect: NormalizedRect {
            x: 0.1,
            y: 0.2,
            width: 0.3,
            height: 0.2,
        },
        quad: Some(NormalizedQuad {
            top_left: NormalizedPoint::new(0.1, 0.2),
            top_right: NormalizedPoint::new(0.4, 0.2),
            bottom_right: NormalizedPoint::new(0.4, 0.4),
            bottom_left: NormalizedPoint::new(0.1, 0.4),
        }),
        kind: DetectionKind::QrCode,
        format: Some(ScanFormat::QrCode),
        payload: Some(payload.to_string()),
    }
}

fn gray_frame(width: u32, height: u32) -> Frame {
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let (chunks, _) = pixels.as_chunks_mut::<4>();
    for pixel in chunks {
        pixel.copy_from_slice(&[110, 120, 130, 255]);
    }
    Frame {
        width,
        height,
        pixels,
        capture_fps: 30.0,
    }
}

#[test]
fn webhook_event_and_annotated_image_reach_test_service() {
    let service = TestService::start_at("127.0.0.1:0").expect("start test service");
    let addr = service
        .base_url()
        .strip_prefix("http://")
        .expect("base url")
        .to_string();
    let mut webhook = Webhook::new(&service.hook_url()).expect("start webhook");
    let camera = CameraId::from("cam0");
    let detection = sample_detection("end-to-end");
    let detections = Arc::new(vec![detection]);
    let frame = gray_frame(120, 80);
    let now = Instant::now();
    let at = Local
        .with_ymd_and_hms(2026, 12, 18, 9, 15, 4)
        .single()
        .expect("valid local time");
    let mut producer = ScanProducer::new();
    let expected_time = at.to_rfc3339_opts(SecondsFormat::Millis, false);
    let events = producer.observe(&camera, "Camera 0", &detections, now, at);
    assert_eq!(events.len(), 1);
    assert!(
        producer
            .observe(
                &camera,
                "Camera 0",
                &detections,
                now + Duration::from_millis(100),
                at + chrono::Duration::seconds(1),
            )
            .is_empty(),
        "continuously visible target must not emit a second event"
    );

    assert_eq!(
        webhook.publish_events(&events, &detections, Some(&frame)),
        1
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let events = loop {
        let (status, body) = http_get(&addr, "/events");
        assert_eq!(status, 200);
        let parsed: Value = serde_json::from_slice(&body).expect("events json");
        if parsed["events"]
            .as_array()
            .is_some_and(|events| !events.is_empty())
        {
            break parsed;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for webhook event"
        );
        std::thread::sleep(Duration::from_millis(20));
    };

    let event = &events["events"][0];
    assert_eq!(event["camera_id"], "cam0");
    assert_eq!(event["camera"], "Camera 0");
    assert_eq!(event["format"], "qr");
    assert_eq!(event["payload"], "end-to-end");
    assert_eq!(event["time"], expected_time);
    assert_eq!(event["image"]["mime"], "image/png");
    assert_eq!(event["image"]["width"], 120);
    assert_eq!(event["image"]["height"], 80);
    let image_url = event["image"]["url"].as_str().expect("image url");
    let (status, png) = http_get(&addr, image_url);
    assert_eq!(status, 200);
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoded = image::load_from_memory(&png)
        .expect("decode pushed image")
        .to_rgba8();
    assert_eq!(decoded.dimensions(), (120, 80));
    let has_green = decoded.pixels().any(|pixel| {
        let [r, g, b, _] = pixel.0;
        g > r.saturating_add(15) && g > b.saturating_add(15)
    });
    assert!(
        has_green,
        "pushed image should contain green decoded ROI overlay"
    );
}
