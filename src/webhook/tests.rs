use super::*;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use chrono::{DateTime, Local, SecondsFormat, TimeZone};

use crate::domain::camera::CameraId;
use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
};
use crate::domain::frame::Frame;
use crate::domain::scan::ScanKey;

fn detection(format: ScanFormat, payload: &str) -> Detection {
    Detection {
        rect: NormalizedRect {
            x: 0.1,
            y: 0.1,
            width: 0.8,
            height: 0.8,
        },
        quad: Some(NormalizedQuad {
            top_left: NormalizedPoint::new(0.1, 0.1),
            top_right: NormalizedPoint::new(0.9, 0.1),
            bottom_right: NormalizedPoint::new(0.9, 0.9),
            bottom_left: NormalizedPoint::new(0.1, 0.9),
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

fn event(format: ScanFormat, payload: &str) -> ScanEvent {
    ScanKey::from_detection(&camera(), &detection(format, payload))
        .expect("decoded detection")
        .event(
            "Camera 0",
            stamp().to_rfc3339_opts(SecondsFormat::Millis, false),
        )
}

fn publish_one(
    webhook: &mut Webhook,
    event: &ScanEvent,
    detections: &Arc<Vec<Detection>>,
    frame: Option<&Frame>,
) -> usize {
    webhook.publish_events(std::slice::from_ref(event), detections, frame)
}

#[derive(Debug)]
struct CapturedRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

struct MockServer {
    addr: SocketAddr,
    requests: Receiver<CapturedRequest>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(status: u16) -> Self {
        Self::start_with(status, Duration::ZERO, false)
    }

    fn start_fail_then_ok() -> Self {
        Self::start_with(204, Duration::ZERO, true)
    }

    /// 收到请求后阻塞写响应，直到测试调用返回的 `Sender` 放行。
    fn start_gated(status: u16) -> (Self, Sender<()>) {
        let (release_tx, release_rx) = mpsc::channel();
        let server = Self::start_with_gate(status, Duration::ZERO, false, Some(release_rx));
        (server, release_tx)
    }

    fn start_with(status: u16, delay: Duration, close_first: bool) -> Self {
        Self::start_with_gate(status, delay, close_first, None)
    }

    fn start_with_gate(
        status: u16,
        delay: Duration,
        close_first: bool,
        gate: Option<Receiver<()>>,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let addr = listener.local_addr().expect("local addr");
        let (tx, requests) = mpsc::channel();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let counter = Arc::clone(&connections);
        let handle = thread::spawn(move || {
            while !stop_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let index = counter.fetch_add(1, Ordering::Relaxed);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        if let Some(reader) = stream.try_clone().ok()
                            && let Ok(request) = read_request(reader)
                        {
                            let _ = tx.send(request);
                        }
                        if close_first && index == 0 {
                            drop(stream);
                            continue;
                        }
                        if let Some(gate) = &gate {
                            let _ = gate.recv();
                        }
                        if !delay.is_zero() {
                            thread::sleep(delay);
                        }
                        let response = format!(
                            "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            requests,
            connections,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn recv(&self) -> CapturedRequest {
        self.requests
            .recv_timeout(Duration::from_secs(10))
            .expect("expected webhook request")
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn wait_idle(webhook: &Webhook) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !webhook.is_idle() {
        assert!(Instant::now() < deadline, "webhook did not become idle");
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_until_in_flight(webhook: &Webhook) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let shared = webhook.shared.as_ref().expect("worker");
        let in_flight = shared.lock().in_flight;
        if in_flight {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "webhook worker did not pick up job"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_until_worker_dead(webhook: &Webhook) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let dead = webhook
            .shared
            .as_ref()
            .is_some_and(|shared| shared.lock().worker_dead);
        if dead {
            return;
        }
        assert!(Instant::now() < deadline, "webhook worker did not exit");
        thread::sleep(Duration::from_millis(5));
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn read_request(mut stream: TcpStream) -> io::Result<CapturedRequest> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        if let Some(position) = find_header_end(&buffer) {
            break position + 4;
        }
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Ok(CapturedRequest {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn gray_frame(width: u32, height: u32) -> Frame {
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let (pixel_chunks, _) = pixels.as_chunks_mut::<4>();
    for pixel in pixel_chunks {
        pixel.copy_from_slice(&[128, 128, 128, 255]);
    }
    Frame {
        width,
        height,
        pixels,
        capture_fps: 30.0,
    }
}

#[test]
fn posts_event_json_to_configured_url() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let event = event(ScanFormat::QrCode, "https://example.com/a?b=1");
    let detections = Arc::new(Vec::new());

    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 1);

    let request = server.recv();
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/hook");
    assert_eq!(
        request.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        request.headers.get("x-cam4u-event").map(String::as_str),
        Some("scan")
    );
    assert!(
        request
            .headers
            .get("user-agent")
            .is_some_and(|value| value.starts_with("cam4u/"))
    );
    let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("valid json");
    assert_eq!(parsed["v"], 1);
    assert_eq!(parsed["camera_id"], "cam0");
    assert_eq!(parsed["camera"], "Camera 0");
    assert_eq!(parsed["format"], "qr");
    assert_eq!(parsed["payload"], "https://example.com/a?b=1");
    assert_eq!(parsed["time"], event.time);
    assert!(parsed.get("image").is_none());
    webhook.shutdown();
}

#[test]
fn includes_annotated_full_frame_png_when_frame_is_provided() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let event = event(ScanFormat::QrCode, "with-image");
    let detections = Arc::new(vec![detection(ScanFormat::QrCode, "with-image")]);
    let frame = gray_frame(200, 120);

    assert_eq!(
        publish_one(&mut webhook, &event, &detections, Some(&frame)),
        1
    );

    let request = server.recv();
    let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("valid json");
    assert_eq!(parsed["payload"], "with-image");
    let image = &parsed["image"];
    assert_eq!(image["mime"], "image/png");
    assert_eq!(image["width"], 200);
    assert_eq!(image["height"], 120);
    let data = image["data_base64"].as_str().expect("base64 data");
    let decoded = STANDARD.decode(data).expect("valid base64");
    assert!(decoded.starts_with(b"\x89PNG\r\n\x1a\n"));
    let decoded_image = image::load_from_memory(&decoded)
        .expect("valid png")
        .to_rgba8();
    assert_eq!(decoded_image.dimensions(), (200, 120));
    let colored = decoded_image.pixels().any(|pixel| {
        let [r, g, b, _] = pixel.0;
        g > r.saturating_add(20) || (r > b.saturating_add(20) && g > b.saturating_add(20))
    });
    assert!(colored, "expected ROI/label overlay in pushed image");
    webhook.shutdown();
}

#[test]
fn batch_events_include_frame_in_each_event() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let events = vec![
        event(ScanFormat::QrCode, "first-batch"),
        event(ScanFormat::Code128, "second-batch"),
    ];
    let detections = Arc::new(vec![
        detection(ScanFormat::QrCode, "first-batch"),
        detection(ScanFormat::Code128, "second-batch"),
    ]);
    let frame = gray_frame(80, 60);

    assert_eq!(
        webhook.publish_events(&events, &detections, Some(&frame)),
        2
    );

    for expected in ["first-batch", "second-batch"] {
        let request = server.recv();
        let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("valid json");
        assert_eq!(parsed["payload"], expected);
        assert_eq!(parsed["image"]["width"], 80);
        assert_eq!(parsed["image"]["height"], 60);
    }
    webhook.shutdown();
}

#[test]
fn image_budget_degrades_to_event_without_image() {
    let server = MockServer::start(204);
    let limits = Limits {
        queue_capacity: 8,
        max_image_bytes: 4,
    };
    let mut webhook =
        Webhook::start_with_limits(&server.url("/hook"), Duration::from_secs(2), limits)
            .expect("start webhook");
    let event = event(ScanFormat::QrCode, "no-budget");
    let detections = Arc::new(vec![detection(ScanFormat::QrCode, "no-budget")]);
    let frame = gray_frame(10, 10);

    assert_eq!(
        publish_one(&mut webhook, &event, &detections, Some(&frame)),
        1
    );
    let request = server.recv();
    let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("valid json");
    assert_eq!(parsed["payload"], "no-budget");
    assert!(parsed.get("image").is_none());
    webhook.shutdown();
}

#[test]
fn shared_batch_image_counts_once_against_budget() {
    let server = MockServer::start(204);
    let limits = Limits {
        queue_capacity: 8,
        max_image_bytes: 100 * 4, // 恰好够 100 像素的帧，4 个检测共享一份
    };
    let mut webhook =
        Webhook::start_with_limits(&server.url("/hook"), Duration::from_secs(2), limits)
            .expect("start webhook");
    let detections = Arc::new(vec![
        detection(ScanFormat::QrCode, "one"),
        detection(ScanFormat::QrCode, "two"),
        detection(ScanFormat::QrCode, "three"),
        detection(ScanFormat::QrCode, "four"),
    ]);
    let events: Vec<ScanEvent> = ["one", "two", "three", "four"]
        .into_iter()
        .map(|payload| event(ScanFormat::QrCode, payload))
        .collect();
    let frame = gray_frame(10, 10);

    assert_eq!(
        webhook.publish_events(&events, &detections, Some(&frame)),
        4
    );
    for index in 0..4 {
        let request = server.recv();
        let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("json");
        assert_eq!(parsed["payload"], ["one", "two", "three", "four"][index]);
        assert_eq!(parsed["image"]["width"], 10);
    }
    webhook.shutdown();
}

#[test]
fn invalid_frame_is_omitted_but_event_is_still_sent() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let event = event(ScanFormat::QrCode, "bad-frame");
    let detections = Arc::new(vec![detection(ScanFormat::QrCode, "bad-frame")]);
    let frame = Frame {
        width: 2,
        height: 2,
        pixels: vec![0; 4],
        capture_fps: 30.0,
    };

    assert_eq!(
        publish_one(&mut webhook, &event, &detections, Some(&frame)),
        1
    );

    let request = server.recv();
    let parsed: serde_json::Value = serde_json::from_str(&request.body).expect("valid json");
    assert_eq!(parsed["payload"], "bad-frame");
    assert!(parsed.get("image").is_none());
    webhook.shutdown();
}

#[test]
fn empty_url_does_not_send() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new("").expect("start webhook");
    let event = event(ScanFormat::QrCode, "hello");
    let detections = Arc::new(Vec::new());

    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 0);

    webhook.set_url(&server.url("/hook")).expect("set url");
    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 1);
    let request = server.recv();
    assert_eq!(request.path, "/hook");
    webhook.shutdown();
}

#[test]
fn disabled_webhook_recovers_after_saving_url() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::disabled();
    let event = event(ScanFormat::QrCode, "recovered");
    let detections = Arc::new(Vec::new());
    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 0);

    webhook
        .set_url(&server.url("/hook"))
        .expect("restart worker");
    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 1);
    assert_eq!(server.recv().path, "/hook");
    webhook.shutdown();
}

#[test]
fn empty_event_batch_is_not_sent() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    assert_eq!(webhook.publish_events(&[], &Arc::new(Vec::new()), None), 0);
    wait_idle(&webhook);
    assert!(server.requests.try_recv().is_err());
    webhook.shutdown();
}

#[test]
fn failed_delivery_does_not_retry_or_stop_later_events() {
    let server = MockServer::start(500);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let detections = Arc::new(Vec::new());

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "first"),
            &detections,
            None,
        ),
        1
    );
    let first = server.recv();
    assert!(first.body.contains("\"first\""));
    wait_idle(&webhook);
    assert!(
        server.requests.try_recv().is_err(),
        "v1 webhook should not retry failed deliveries"
    );

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "second"),
            &detections,
            None,
        ),
        1
    );
    let second = server.recv();
    assert!(second.body.contains("\"second\""));
    webhook.shutdown();
}

#[test]
fn connection_failure_does_not_stop_later_events() {
    let server = MockServer::start_fail_then_ok();
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let detections = Arc::new(Vec::new());

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "unreachable"),
            &detections,
            None,
        ),
        1
    );
    let _first = server.recv();
    assert_eq!(server.connections.load(Ordering::Relaxed), 1);

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "after-failure"),
            &detections,
            None,
        ),
        1
    );
    let request = server.recv();
    assert!(request.body.contains("\"after-failure\""));
    wait_idle(&webhook);
    assert_eq!(server.connections.load(Ordering::Relaxed), 2);
    webhook.shutdown();
}

#[test]
fn set_url_switches_target() {
    let first_server = MockServer::start(204);
    let second_server = MockServer::start(204);
    let mut webhook = Webhook::new(&first_server.url("/first")).expect("start webhook");
    let event = event(ScanFormat::QrCode, "switch-me");
    let detections = Arc::new(Vec::new());

    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 1);
    assert_eq!(first_server.recv().path, "/first");

    webhook
        .set_url(&second_server.url("/second"))
        .expect("switch");
    assert_eq!(publish_one(&mut webhook, &event, &detections, None), 1);
    assert_eq!(second_server.recv().path, "/second");
    webhook.shutdown();
}

#[test]
fn set_url_empty_stops_delivery() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    let before = event(ScanFormat::QrCode, "before-close");
    let detections = Arc::new(Vec::new());
    assert_eq!(publish_one(&mut webhook, &before, &detections, None), 1);
    assert_eq!(server.recv().path, "/hook");
    wait_idle(&webhook);

    webhook.set_url("").expect("disable webhook");
    assert!(!webhook.is_active());
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "after-close"),
            &detections,
            None,
        ),
        0
    );
    wait_idle(&webhook);
    assert!(
        server.requests.try_recv().is_err(),
        "disabled webhook must not send new events"
    );
    webhook.shutdown();
}

#[test]
fn switching_url_discards_remaining_events_from_inflight_batch() {
    let (first_server, release_first) = MockServer::start_gated(204);
    let second_server = MockServer::start(204);
    let mut webhook = Webhook::new(&first_server.url("/first")).expect("start webhook");
    let detections = Arc::new(Vec::new());
    let first_batch = vec![
        event(ScanFormat::QrCode, "old-first"),
        event(ScanFormat::QrCode, "old-second"),
    ];
    assert_eq!(webhook.publish_events(&first_batch, &detections, None), 2);
    let first = first_server.recv();
    assert!(first.body.contains("\"old-first\""));

    webhook
        .set_url(&second_server.url("/second"))
        .expect("switch");
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "new-target"),
            &detections,
            None,
        ),
        1
    );
    release_first.send(()).expect("release old response");
    let second = second_server.recv();
    assert_eq!(second.path, "/second");
    assert!(second.body.contains("\"new-target\""));
    wait_idle(&webhook);
    assert!(
        first_server.requests.try_recv().is_err(),
        "remaining events of the old in-flight batch must not reach the old URL"
    );
    webhook.shutdown();
}

#[test]
fn switching_url_discards_queued_old_jobs() {
    let (first_server, release_first) = MockServer::start_gated(204);
    let second_server = MockServer::start(204);
    let mut webhook = Webhook::new(&first_server.url("/first")).expect("start webhook");
    let detections = Arc::new(Vec::new());
    // 第一个 job 正在发送，第二个 job 还在旧 URL 的队列里等待。
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "in-flight"),
            &detections,
            None,
        ),
        1
    );
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "queued-old"),
            &detections,
            None,
        ),
        1
    );
    let first = first_server.recv();
    assert!(first.body.contains("\"in-flight\""));

    webhook
        .set_url(&second_server.url("/second"))
        .expect("switch");
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "new-target"),
            &detections,
            None,
        ),
        1
    );
    release_first.send(()).expect("release old response");
    let second = second_server.recv();
    assert_eq!(second.path, "/second");
    assert!(second.body.contains("\"new-target\""));
    wait_idle(&webhook);
    assert!(
        first_server.requests.try_recv().is_err(),
        "queued old URL job must be discarded after switching URL"
    );
    webhook.shutdown();
}

#[test]
fn image_budget_is_released_after_delivery() {
    let server = MockServer::start(204);
    let limits = Limits {
        queue_capacity: 8,
        max_image_bytes: 10 * 10 * 4,
    };
    let mut webhook =
        Webhook::start_with_limits(&server.url("/hook"), Duration::from_secs(2), limits)
            .expect("start webhook");
    let detections = Arc::new(vec![detection(ScanFormat::QrCode, "with-image")]);
    let frame = gray_frame(10, 10);
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "first-image"),
            &detections,
            Some(&frame),
        ),
        1
    );
    let parsed: serde_json::Value = serde_json::from_str(&server.recv().body).expect("json");
    assert!(parsed.get("image").is_some());
    wait_idle(&webhook);

    // 第一张图已发送完成后，队列图片预算必须释放给第二张图。
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "second-image"),
            &detections,
            Some(&frame),
        ),
        1
    );
    let parsed: serde_json::Value = serde_json::from_str(&server.recv().body).expect("json");
    assert!(
        parsed.get("image").is_some(),
        "image budget should be available again after first delivery"
    );
    webhook.shutdown();
}

#[test]
fn invalid_url_is_rejected_and_keeps_previous_target() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    assert!(webhook.is_active());
    let error = webhook
        .set_url("ftp://example.test/hook")
        .expect_err("non-http URL must be rejected");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(webhook.is_active());
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "still-valid"),
            &Arc::new(Vec::new()),
            None,
        ),
        1
    );
    assert_eq!(server.recv().path, "/hook");
    webhook.shutdown();
}

#[test]
fn full_queue_drops_without_blocking_ui_thread() {
    let (server, release) = MockServer::start_gated(204);
    let limits = Limits {
        queue_capacity: 8,
        max_image_bytes: 1024,
    };
    let mut webhook =
        Webhook::start_with_limits(&server.url("/hook"), Duration::from_secs(5), limits)
            .expect("start webhook");
    let detections = Arc::new(Vec::new());
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "in-flight"),
            &detections,
            None,
        ),
        1
    );
    wait_until_in_flight(&webhook);

    let started = Instant::now();
    let queued = (0..200)
        .filter(|index| {
            publish_one(
                &mut webhook,
                &event(ScanFormat::QrCode, &format!("code-{index}")),
                &detections,
                None,
            ) > 0
        })
        .count();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(2),
        "publish must not block on the network: {elapsed:?}"
    );
    assert_eq!(queued, 8, "queue must hold exactly its bounded capacity");
    release.send(()).expect("release in-flight response");
    webhook.shutdown();
}

#[test]
fn switching_url_releases_image_budget_of_discarded_queued_jobs() {
    let (first_server, release_first) = MockServer::start_gated(204);
    let second_server = MockServer::start(204);
    let limits = Limits {
        queue_capacity: 8,
        // first=1600B, queued second=640B => 2240B; third=1920B only fits if
        // switching URL released the discarded second job's 640B budget.
        max_image_bytes: 2240,
    };
    let mut webhook =
        Webhook::start_with_limits(&first_server.url("/first"), Duration::from_secs(5), limits)
            .expect("start webhook");
    let first_frame = gray_frame(20, 20);
    let second_frame = gray_frame(8, 20);
    let third_frame = gray_frame(24, 20);
    let detections = Arc::new(vec![detection(ScanFormat::QrCode, "budget")]);

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "first"),
            &detections,
            Some(&first_frame),
        ),
        1
    );
    let first = first_server.recv();
    assert!(first.body.contains("\"first\""));
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "discarded"),
            &detections,
            Some(&second_frame),
        ),
        1
    );
    webhook
        .set_url(&second_server.url("/second"))
        .expect("switch url");
    release_first.send(()).expect("release old response");
    wait_idle(&webhook);

    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "third"),
            &detections,
            Some(&third_frame),
        ),
        1
    );
    let parsed: serde_json::Value = serde_json::from_str(&second_server.recv().body).expect("json");
    assert!(
        parsed.get("image").is_some(),
        "discarded queued job's image budget must be released on URL switch"
    );
    webhook.shutdown();
}

#[test]
fn worker_exit_is_detected_and_same_url_restarts() {
    let server = MockServer::start(204);
    let mut webhook = Webhook::new(&server.url("/hook")).expect("start webhook");
    {
        let shared = webhook.shared.as_ref().expect("worker shared");
        let mut state = shared.lock();
        state.closed = true;
        shared.ready.notify_all();
    }
    wait_until_worker_dead(&webhook);
    assert!(!webhook.is_active(), "dead worker must not report active");

    webhook
        .set_url(&server.url("/hook"))
        .expect("restart dead worker");
    assert!(webhook.is_active());
    let detections = Arc::new(Vec::new());
    assert_eq!(
        publish_one(
            &mut webhook,
            &event(ScanFormat::QrCode, "after-restart"),
            &detections,
            None,
        ),
        1
    );
    assert!(server.recv().body.contains("\"after-restart\""));
    webhook.shutdown();
}
