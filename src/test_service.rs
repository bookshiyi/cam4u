//! 本机扫码 Webhook 测试服务：接收 POST /hook、解析事件并保存最近记录，
//! 同时提供 GET / 调试页面、GET /events JSON 和按需图片接口。
//!
//! App 设置对话框的「打开测试服务」按钮和 `examples/webhook-receiver.rs` 共用这里。
//! 仅绑定回环地址，不支持通配 CORS；调试页与接口同源。

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::domain::scan::ScanEvent;

pub const DEFAULT_ADDR: &str = "127.0.0.1:8765";
const FALLBACK_PORTS: std::ops::RangeInclusive<u16> = 8766..=8775;
const MAX_EVENTS: usize = 20;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STORED_BYTES: usize = 32 * 1024 * 1024;
const MAX_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_REQUESTS: usize = 8;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedImage {
    pub(crate) mime: String,
    pub(crate) width: u64,
    pub(crate) height: u64,
    pub(crate) bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedScan {
    pub(crate) time: String,
    pub(crate) camera_id: String,
    pub(crate) camera: String,
    pub(crate) format: String,
    pub(crate) payload: String,
    pub(crate) image: Option<ParsedImage>,
}

impl ParsedScan {
    pub(crate) fn summary(&self) -> String {
        let image = match &self.image {
            Some(image) => format!(
                " image={}x{} {} ({} bytes)",
                image.width, image.height, image.mime, image.bytes
            ),
            None => String::new(),
        };
        format!(
            "camera={} format={} payload_len={}{image}",
            self.camera,
            self.format,
            self.payload.len()
        )
    }
}

/// 解析 Webhook 请求体（与扫码日志 / Webhook 共享 `ScanEvent` schema）。
#[cfg(test)]
pub(crate) fn parse_scan_event(body: &[u8]) -> Result<ParsedScan, String> {
    decode_request(body).map(|(parsed, _, _)| parsed)
}

fn decode_request(body: &[u8]) -> Result<(ParsedScan, ScanEvent, Option<StoredImage>), String> {
    let mut event =
        ScanEvent::from_json_slice(body).map_err(|error| format!("invalid scan event: {error}"))?;
    if event.payload.len() > MAX_PAYLOAD_BYTES {
        return Err("payload is too large".to_string());
    }
    let stored_image = match event.image.take() {
        None => None,
        Some(image) => {
            if image.mime != "image/png" {
                return Err(format!("unsupported image mime: {}", image.mime));
            }
            if image.width == 0 || image.height == 0 {
                return Err("image dimensions must be positive".to_string());
            }
            if image.data_base64.len() > MAX_IMAGE_BYTES * 4 / 3 + 4 {
                return Err("image is too large".to_string());
            }
            let data = STANDARD
                .decode(&image.data_base64)
                .map_err(|error| format!("invalid image.data_base64: {error}"))?;
            if data.len() > MAX_IMAGE_BYTES {
                return Err("image is too large".to_string());
            }
            Some(StoredImage {
                mime: image.mime,
                width: image.width,
                height: image.height,
                data,
            })
        }
    };

    let image = stored_image.as_ref().map(|stored| ParsedImage {
        mime: stored.mime.clone(),
        width: stored.width as u64,
        height: stored.height as u64,
        bytes: stored.data.len(),
    });
    let parsed = ParsedScan {
        time: event.time.clone(),
        camera_id: event.camera_id.clone(),
        camera: event.camera.clone(),
        format: event.format.clone(),
        payload: event.payload.clone(),
        image,
    };
    Ok((parsed, event, stored_image))
}

#[derive(Clone)]
struct StoredImage {
    mime: String,
    width: u32,
    height: u32,
    data: Vec<u8>,
}

struct StoredEvent {
    id: u64,
    event: ScanEvent,
    image: Option<StoredImage>,
    bytes: usize,
}

struct Store {
    events: VecDeque<StoredEvent>,
    total_bytes: usize,
    next_id: u64,
    max_events: usize,
    max_bytes: usize,
}

impl Store {
    fn default_limits() -> Self {
        Self::with_limits(MAX_EVENTS, MAX_STORED_BYTES)
    }

    fn with_limits(max_events: usize, max_bytes: usize) -> Self {
        Self {
            events: VecDeque::new(),
            total_bytes: 0,
            next_id: 0,
            max_events,
            max_bytes,
        }
    }

    fn insert(&mut self, event: ScanEvent, image: Option<StoredImage>) -> Result<u64, String> {
        let image_bytes = image.as_ref().map_or(0, |image| image.data.len());
        let bytes = serde_json::to_vec(&event)
            .map_err(|error| error.to_string())?
            .len()
            + image_bytes;
        if bytes > self.max_bytes {
            return Err("event is too large to store".to_string());
        }
        while self.total_bytes + bytes > self.max_bytes {
            if self.evict_oldest().is_none() {
                break;
            }
        }
        if self.max_events == 0 {
            return Err("event store capacity is zero".to_string());
        }
        while self.events.len() >= self.max_events {
            if self.evict_oldest().is_none() {
                break;
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        self.events.push_back(StoredEvent {
            id,
            event,
            image,
            bytes,
        });
        self.total_bytes += bytes;
        Ok(id)
    }

    fn evict_oldest(&mut self) -> Option<()> {
        let removed = self.events.pop_front()?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        Some(())
    }

    fn summaries(&self) -> Vec<Value> {
        self.events
            .iter()
            .map(|stored| {
                let mut value = serde_json::to_value(&stored.event).unwrap_or(Value::Null);
                if let Some(object) = value.as_object_mut() {
                    object.insert("id".to_string(), json!(stored.id));
                    if let Some(image) = &stored.image {
                        object.insert(
                            "image".to_string(),
                            json!({
                                "mime": image.mime,
                                "width": image.width,
                                "height": image.height,
                                "bytes": image.data.len(),
                                "url": format!("/events/{}/image", stored.id),
                            }),
                        );
                    }
                }
                value
            })
            .collect()
    }
}

struct AppState {
    store: Mutex<Store>,
    ip: IpAddr,
    port: u16,
    permits: Arc<Semaphore>,
}

impl AppState {
    fn origin(&self) -> String {
        format!("http://{}", SocketAddr::new(self.ip, self.port))
    }
}

pub struct TestService {
    base_url: String,
    stop: Option<watch::Sender<bool>>,
    handle: Option<JoinHandle<()>>,
}

impl TestService {
    /// 优先绑定 `127.0.0.1:8765`，被占用时顺序尝试 8766~8775。
    pub fn start() -> io::Result<Self> {
        let mut last_error = match Self::start_at(DEFAULT_ADDR) {
            Ok(service) => return Ok(service),
            Err(error) => error,
        };
        for port in FALLBACK_PORTS {
            match Self::start_at(&format!("127.0.0.1:{port}")) {
                Ok(service) => return Ok(service),
                Err(error) => last_error = error,
            }
        }
        Err(last_error)
    }

    /// 只允许绑定回环地址，避免把测试服务暴露到局域网/公网。
    pub fn start_at(addr: &str) -> io::Result<Self> {
        let resolved: Vec<SocketAddr> = addr.to_socket_addrs()?.collect();
        if resolved.is_empty() || resolved.iter().any(|socket| !socket.ip().is_loopback()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "test service must bind a loopback address",
            ));
        }
        let bind_addr = resolved[0];
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<io::Result<SocketAddr>>(1);
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = thread::Builder::new()
            .name("cam4u-test-webhook".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let listener = match tokio::net::TcpListener::bind(bind_addr).await {
                        Ok(listener) => listener,
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let local = match listener.local_addr() {
                        Ok(local) => local,
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                            return;
                        }
                    };
                    let state = Arc::new(AppState {
                        store: Mutex::new(Store::default_limits()),
                        ip: local.ip(),
                        port: local.port(),
                        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS)),
                    });
                    let app = router(state);
                    let _ = ready_tx.send(Ok(local));

                    let mut shutdown_rx = stop_rx.clone();
                    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
                        while !*shutdown_rx.borrow() {
                            if shutdown_rx.changed().await.is_err() {
                                return;
                            }
                        }
                    });
                    let mut force_rx = stop_rx;
                    let forced_shutdown = async move {
                        while !*force_rx.borrow() {
                            if force_rx.changed().await.is_err() {
                                return;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    };
                    tokio::select! {
                        _ = serve => {}
                        _ = forced_shutdown => {}
                    }
                });
            })?;

        let local = match ready_rx.recv() {
            Ok(result) => result?,
            Err(_) => {
                return Err(io::Error::other(
                    "test service thread exited before binding",
                ));
            }
        };
        Ok(Self {
            base_url: format!("http://{local}"),
            stop: Some(stop_tx),
            handle: Some(handle),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn hook_url(&self) -> String {
        format!("{}/hook", self.base_url)
    }
}

impl Drop for TestService {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(dashboard).post(receive_hook))
        .route("/events", get(events))
        .route("/events/{id}/image", get(event_image))
        .route("/favicon.ico", get(favicon))
        .route("/hook", post(receive_hook))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

async fn guard(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    if let Err(response) = validate_headers(request.headers(), &state) {
        return response;
    }
    let Ok(permit) = Arc::clone(&state.permits).try_acquire_owned() else {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "too many concurrent requests\n",
        );
    };
    let response = match tokio::time::timeout(REQUEST_TIMEOUT, next.run(request)).await {
        Ok(response) => response,
        Err(_) => error_response(StatusCode::REQUEST_TIMEOUT, "request timed out\n"),
    };
    drop(permit);
    response
}

fn validate_headers(headers: &HeaderMap, state: &AppState) -> Result<(), Response> {
    let hosts: Vec<_> = headers.get_all(header::HOST).iter().collect();
    if hosts.len() != 1 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "missing or duplicate Host header\n",
        ));
    }
    let host = hosts[0]
        .to_str()
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid Host header\n"))?;
    if !host_header_allowed(host, state.ip, state.port) {
        return Err(error_response(StatusCode::FORBIDDEN, "forbidden host\n"));
    }
    let origins: Vec<_> = headers.get_all(header::ORIGIN).iter().collect();
    if origins.len() > 1 {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "duplicate Origin header\n",
        ));
    }
    if let Some(origin) = origins.first() {
        let origin = origin
            .to_str()
            .map_err(|_| error_response(StatusCode::BAD_REQUEST, "invalid Origin header\n"))?;
        if !origin_allowed(origin, state) {
            return Err(error_response(StatusCode::FORBIDDEN, "forbidden origin\n"));
        }
    }
    Ok(())
}

fn split_host_port(host: &str) -> Option<(&str, Option<u16>)> {
    if let Some(stripped) = host.strip_prefix('[') {
        let (ipv6, rest) = stripped.split_once(']')?;
        let port = match rest {
            "" => None,
            _ => Some(rest.strip_prefix(':')?.parse::<u16>().ok()?),
        };
        return Some((ipv6, port));
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => Some((name, Some(port.parse::<u16>().ok()?))),
        Some(_) => None,
        None => Some((host, None)),
    }
}

fn host_header_allowed(host: &str, ip: IpAddr, port: u16) -> bool {
    let Some((name, host_port)) = split_host_port(host) else {
        return false;
    };
    if host_port != Some(port) {
        return false;
    }
    if name.eq_ignore_ascii_case("localhost") {
        return ip.is_loopback();
    }
    name.parse::<IpAddr>()
        .is_ok_and(|parsed| parsed.is_loopback() && parsed == ip)
}

fn origin_allowed(origin: &str, state: &AppState) -> bool {
    origin.trim().eq_ignore_ascii_case(&state.origin())
}

async fn dashboard(State(state): State<Arc<AppState>>) -> Response {
    let _ = state;
    text_or_html_response(
        StatusCode::OK,
        "text/html; charset=utf-8",
        DASHBOARD_HTML.as_bytes(),
    )
}

async fn favicon() -> Response {
    no_content_response()
}

async fn events(State(state): State<Arc<AppState>>) -> Response {
    let summaries = {
        let store = state.store.lock().unwrap_or_else(PoisonError::into_inner);
        store.summaries()
    };
    let body = json!({ "events": summaries }).to_string();
    text_or_html_response(StatusCode::OK, "application/json", body.as_bytes())
}

async fn event_image(Path(id): Path<u64>, State(state): State<Arc<AppState>>) -> Response {
    let image = {
        let store = state.store.lock().unwrap_or_else(PoisonError::into_inner);
        store.events.iter().find_map(|event| {
            (event.id == id)
                .then_some(event.image.as_ref())
                .flatten()
                .cloned()
        })
    };
    match image {
        Some(image) => {
            response_with_body(StatusCode::OK, Some(&image.mime), Body::from(image.data))
        }
        None => error_response(StatusCode::NOT_FOUND, "image not found\n"),
    }
}

async fn receive_hook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media_type != "application/json" {
        return error_response(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json\n",
        );
    }
    let bytes = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return error_response(StatusCode::PAYLOAD_TOO_LARGE, "event body is too large\n");
        }
    };
    match decode_request(&bytes) {
        Ok((parsed, event, image)) => {
            let inserted = state
                .store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(event, image);
            match inserted {
                Ok(_) => {
                    log::info!("test webhook received: {}", parsed.summary());
                    no_content_response()
                }
                Err(error) => error_response(StatusCode::PAYLOAD_TOO_LARGE, &format!("{error}\n")),
            }
        }
        Err(error) => {
            log::warn!("test webhook rejected request: {error}");
            error_response(StatusCode::BAD_REQUEST, &format!("bad request: {error}\n"))
        }
    }
}

fn no_content_response() -> Response {
    response_with_body(StatusCode::NO_CONTENT, None, Body::empty())
}

fn error_response(status: StatusCode, message: &str) -> Response {
    text_or_html_response(status, "text/plain; charset=utf-8", message.as_bytes())
}

fn text_or_html_response(status: StatusCode, content_type: &str, body: &[u8]) -> Response {
    response_with_body(status, Some(content_type), Body::from(body.to_vec()))
}

fn response_with_body(status: StatusCode, content_type: Option<&str>, body: Body) -> Response {
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    if let Some(content_type) = content_type {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(content_type).expect("valid static content type"),
        );
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::HeaderName::from_static("cross-origin-resource-policy"),
        HeaderValue::from_static("same-origin"),
    );
    response
}

const DASHBOARD_HTML: &str = r##"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>cam4u webhook test service</title>
<style>
  body { margin: 0; padding: 24px; font: 14px/1.5 system-ui, sans-serif; background: #0b0f14; color: #e6edf3; }
  h1 { font-size: 20px; margin: 0 0 8px; }
  code, pre { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; }
  .muted { color: #8493a5; font-size: 12px; }
  .card { margin-top: 16px; padding: 12px; border: 1px solid #243040; border-radius: 8px; background: #121822; }
  .card .title { color: #8493a5; font-size: 12px; margin-bottom: 6px; }
  .card pre { margin: 0; white-space: pre-wrap; word-break: break-all; font-size: 13px; }
  .card img { display: block; max-width: 220px; max-height: 150px; width: auto; height: auto; margin-top: 10px; border: 1px solid #243040; border-radius: 6px; background: #000; object-fit: contain; cursor: zoom-in; }
  .card .meta { color: #8493a5; font-size: 12px; margin-top: 6px; }
  .lightbox { position: fixed; inset: 0; z-index: 10; display: flex; align-items: center; justify-content: center; background: rgba(0, 0, 0, 0.85); padding: 24px; box-sizing: border-box; }
  .lightbox[hidden] { display: none; }
  .lightbox img { max-width: 95vw; max-height: 92vh; width: auto; height: auto; object-fit: contain; border: 1px solid #243040; border-radius: 6px; background: #000; cursor: zoom-out; }
  .lightbox button { position: fixed; top: 16px; right: 20px; padding: 6px 12px; border: 1px solid #243040; border-radius: 6px; background: #121822; color: #e6edf3; cursor: pointer; }
</style>
</head>
<body>
<h1>cam4u webhook test service</h1>
<div class="muted">POST JSON 到 <code>/hook</code>；事件字段：v / time / camera_id / camera / format / payload，可选 <code>image</code> 对象（mime / width / height / data_base64）。</div>
<div class="muted">当前收到事件数：<span id="count">0</span>（每秒自动刷新，<code>GET /events</code> 返回摘要，图片按需从 <code>/events/&lt;id&gt;/image</code> 加载）</div>
<div id="events"></div>
<div id="lightbox" class="lightbox" hidden>
  <button id="lightbox-close" type="button">关闭</button>
  <img id="lightbox-image" alt="scan frame">
</div>
<script>
const lightbox = document.getElementById('lightbox');
const lightboxImage = document.getElementById('lightbox-image');
function openLightbox(src) {
  lightboxImage.src = src;
  lightbox.hidden = false;
}
function closeLightbox() {
  lightbox.hidden = true;
  lightboxImage.removeAttribute('src');
}
lightbox.addEventListener('click', (event) => {
  if (event.target === lightbox || event.target === lightboxImage) closeLightbox();
});
document.getElementById('lightbox-close').addEventListener('click', closeLightbox);
window.addEventListener('keydown', (event) => {
  if (event.key === 'Escape') closeLightbox();
});
async function refresh() {
  try {
    const response = await fetch('/events', { cache: 'no-store' });
    const data = await response.json();
    const events = data.events || [];
    document.getElementById('count').textContent = String(events.length);
    const list = document.getElementById('events');
    list.replaceChildren();
    for (const event of events.slice().reverse()) {
      const card = document.createElement('div');
      card.className = 'card';
      const title = document.createElement('div');
      title.className = 'title';
      title.textContent = `${event.camera} · ${event.format} · ${event.time}`;
      card.appendChild(title);
      const payload = document.createElement('pre');
      payload.textContent = event.payload;
      card.appendChild(payload);
      if (event.image && event.image.url) {
        const image = document.createElement('img');
        image.src = event.image.url;
        image.alt = 'scan frame thumbnail';
        image.title = '点击查看大图';
        image.addEventListener('click', () => openLightbox(image.src));
        card.appendChild(image);
        const meta = document.createElement('div');
        meta.className = 'meta';
        meta.textContent = `${event.image.width} × ${event.image.height} · ${event.image.bytes} bytes · ${event.image.mime} · 点击图片查看大图`;
        card.appendChild(meta);
      }
      list.appendChild(card);
    }
  } catch (error) {
    console.error(error);
  }
}
refresh();
setInterval(refresh, 1000);
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpStream;

    fn sample_event(payload: &str) -> String {
        serde_json::json!({
            "v": 1,
            "time": "2026-12-18T09:15:04.123+08:00",
            "camera_id": "cam0",
            "camera": "Camera 0",
            "format": "qr",
            "payload": payload,
        })
        .to_string()
    }

    fn http_request(addr: &str, request: &str) -> (u16, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).expect("connect test service");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read timeout");
        stream.write_all(request.as_bytes()).expect("write request");
        stream.flush().expect("flush request");

        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).expect("status line");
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

    fn http_headers(addr: &str, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).expect("connect test service");
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .expect("read timeout");
        stream.write_all(request.as_bytes()).expect("write request");
        stream.flush().expect("flush request");
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).expect("status line");
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .expect("status code");
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).expect("header") == 0 || line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        (status, headers.to_ascii_lowercase())
    }

    fn post_request(addr: &str, content_type: &str, body: &str) -> String {
        format!(
            "POST /hook HTTP/1.1\r\nHost: {addr}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn get_request(addr: &str, path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
    }

    #[test]
    fn parses_scan_event_without_image() {
        let parsed = parse_scan_event(sample_event("abc").as_bytes()).expect("parse event");
        assert_eq!(parsed.payload, "abc");
        assert_eq!(parsed.camera_id, "cam0");
        assert_eq!(parsed.camera, "Camera 0");
        assert_eq!(parsed.format, "qr");
        assert_eq!(parsed.time, "2026-12-18T09:15:04.123+08:00");
        assert!(parsed.image.is_none());
    }

    #[test]
    fn parses_scan_event_with_image() {
        let png = b"\x89PNG\r\n\x1a\nfake";
        let mut event: Value = serde_json::from_str(&sample_event("with-img")).expect("json");
        event["image"] = serde_json::json!({
            "mime": "image/png",
            "width": 640,
            "height": 480,
            "data_base64": STANDARD.encode(png),
        });
        let parsed = parse_scan_event(event.to_string().as_bytes()).expect("parse event");
        let image = parsed.image.expect("parsed image");
        assert_eq!(image.mime, "image/png");
        assert_eq!(image.width, 640);
        assert_eq!(image.height, 480);
        assert_eq!(image.bytes, png.len());
    }

    #[test]
    fn rejects_invalid_events() {
        assert!(parse_scan_event(b"{not json").is_err());
        assert!(parse_scan_event(b"[]").is_err());
        assert!(parse_scan_event(b"{\"camera\":\"Camera 0\"}").is_err());
        let mut bad_image: Value = serde_json::from_str(&sample_event("bad-img")).expect("json");
        bad_image["image"] = serde_json::json!({
            "mime": "image/png",
            "width": 1,
            "height": 1,
            "data_base64": "%%%not-base64%%%",
        });
        assert!(parse_scan_event(bad_image.to_string().as_bytes()).is_err());
        let mut bad_mime: Value = serde_json::from_str(&sample_event("gif")).expect("json");
        bad_mime["image"] = serde_json::json!({
            "mime": "image/gif",
            "width": 1,
            "height": 1,
            "data_base64": STANDARD.encode([1u8, 2, 3]),
        });
        assert!(parse_scan_event(bad_mime.to_string().as_bytes()).is_err());
        let mut zero_image: Value = serde_json::from_str(&sample_event("zero")).expect("json");
        zero_image["image"] = serde_json::json!({
            "mime": "image/png",
            "width": 0,
            "height": 1,
            "data_base64": STANDARD.encode([1u8]),
        });
        assert!(parse_scan_event(zero_image.to_string().as_bytes()).is_err());
        let large_payload = sample_event(&"x".repeat(MAX_PAYLOAD_BYTES + 1));
        assert!(parse_scan_event(large_payload.as_bytes()).is_err());
        let minimal = r#"{"payload":"only-payload"}"#;
        assert!(
            parse_scan_event(minimal.as_bytes()).is_err(),
            "incomplete event without required v1 fields must be rejected"
        );
        let mut unsupported: Value = serde_json::from_str(&sample_event("v2")).expect("json");
        unsupported["v"] = serde_json::json!(2);
        assert!(parse_scan_event(unsupported.to_string().as_bytes()).is_err());
        for missing in ["v", "time", "camera_id", "camera", "format", "payload"] {
            let mut incomplete: Value =
                serde_json::from_str(&sample_event("missing")).expect("json");
            incomplete.as_object_mut().expect("object").remove(missing);
            assert!(
                parse_scan_event(incomplete.to_string().as_bytes()).is_err(),
                "missing field {missing} must be rejected"
            );
        }
    }

    #[test]
    fn store_evicts_by_event_count_and_total_bytes() {
        let mut store = Store::with_limits(2, 10_000);
        for index in 0..3 {
            let mut event =
                ScanEvent::from_json_slice(sample_event(&format!("payload-{index}")).as_bytes())
                    .expect("event");
            event.v = 1;
            store.insert(event, None).expect("insert");
        }
        assert_eq!(store.events.len(), 2);
        let summaries = store.summaries();
        assert_eq!(summaries[0]["id"], 1);
        assert_eq!(summaries[1]["id"], 2);

        let mut byte_store = Store::with_limits(10, 1000);
        let event =
            ScanEvent::from_json_slice(sample_event("evict-by-bytes").as_bytes()).expect("event");
        let image = StoredImage {
            mime: "image/png".to_string(),
            width: 1,
            height: 1,
            data: vec![1; 450],
        };
        byte_store
            .insert(event.clone(), Some(image.clone()))
            .expect("first");
        byte_store.insert(event, Some(image)).expect("second");
        assert_eq!(byte_store.events.len(), 1);
        assert_eq!(byte_store.summaries()[0]["payload"], "evict-by-bytes");

        let mut oversized = Store::with_limits(10, 10);
        let event = ScanEvent::from_json_slice(sample_event("too-big").as_bytes()).expect("event");
        assert!(oversized.insert(event.clone(), None).is_err());

        let mut disabled = Store::with_limits(0, 1000);
        assert!(disabled.insert(event, None).is_err());
    }

    #[test]
    fn host_and_origin_matchers_handle_loopback_and_reject_spoofing() {
        let ip = "127.0.0.1".parse().unwrap();
        assert!(host_header_allowed("127.0.0.1:8765", ip, 8765));
        assert!(host_header_allowed("localhost:8765", ip, 8765));
        assert!(!host_header_allowed("localhost", ip, 8765));
        assert!(!host_header_allowed("127.0.0.1:9999", ip, 8765));
        assert!(!host_header_allowed("evil.example:8765", ip, 8765));
        assert!(!host_header_allowed("127.0.0.1:8765\r\nX: y", ip, 8765));

        let state = AppState {
            store: Mutex::new(Store::default_limits()),
            ip,
            port: 8765,
            permits: Arc::new(Semaphore::new(1)),
        };
        assert!(origin_allowed("http://127.0.0.1:8765", &state));
        assert!(!origin_allowed("http://127.0.0.1:9999", &state));
        assert!(!origin_allowed("https://evil.example", &state));
    }

    #[test]
    fn service_accepts_events_and_lists_them() {
        let service = TestService::start_at("127.0.0.1:0").expect("start test service");
        let addr = service
            .base_url()
            .strip_prefix("http://")
            .expect("base url");
        assert_eq!(service.hook_url(), format!("{}/hook", service.base_url()));
        let event = sample_event("hello-test-service");
        let (status, _) = http_request(addr, &post_request(addr, "application/json", &event));
        assert_eq!(status, 204);
        let other = sample_event("via-root");
        let root_request = format!(
            "POST / HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{other}",
            other.len()
        );
        let (status, _) = http_request(addr, &root_request);
        assert_eq!(status, 204, "POST / should use the same handler as /hook");

        let (status, body) = http_request(addr, &get_request(addr, "/events"));
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_slice(&body).expect("events json");
        assert_eq!(listed["events"].as_array().map(Vec::len), Some(2));
        assert_eq!(listed["events"][0]["payload"], "hello-test-service");
        assert_eq!(listed["events"][1]["payload"], "via-root");

        let (status, _) = http_request(addr, &get_request(addr, "/events/999/image"));
        assert_eq!(status, 404);
    }

    #[test]
    fn service_rejects_invalid_json_and_serves_dashboard() {
        let service = TestService::start_at("127.0.0.1:0").expect("start test service");
        let addr = service
            .base_url()
            .strip_prefix("http://")
            .expect("base url");
        let (status, _) = http_request(addr, &post_request(addr, "application/json", "{not json"));
        assert_eq!(status, 400);
        let (status, _) = http_request(addr, &post_request(addr, "text/plain", "{}"));
        assert_eq!(status, 415);

        let (status, body) = http_request(addr, &get_request(addr, "/"));
        assert_eq!(status, 200);
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("cam4u webhook test service"));
        assert!(body.contains("lightbox"));
        assert!(body.contains("max-width: 220px"));
        assert!(body.contains("max-height: 150px"));
    }

    #[test]
    fn service_enforces_host_origin_headers_and_security_headers() {
        let service = TestService::start_at("127.0.0.1:0").expect("start test service");
        let addr = service
            .base_url()
            .strip_prefix("http://")
            .expect("base url");
        let bad_host = format!(
            "GET /events HTTP/1.1\r\nHost: evil.example:{}\r\nConnection: close\r\n\r\n",
            addr.rsplit_once(':').expect("port").1
        );
        assert_eq!(http_request(addr, &bad_host).0, 403);
        let port = addr.rsplit_once(':').expect("port").1;
        let missing_port_host =
            "GET /events HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n".to_string();
        assert_eq!(http_request(addr, &missing_port_host).0, 403);
        let duplicate_host = format!(
            "GET /events HTTP/1.1\r\nHost: {addr}\r\nHost: evil.example\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(http_request(addr, &duplicate_host).0, 400);
        let bad_origin = format!(
            "GET /events HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(http_request(addr, &bad_origin).0, 403);
        let same_origin = format!(
            "GET /events HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(http_request(addr, &same_origin).0, 200);
        let (status, headers) = http_headers(addr, &get_request(addr, "/events"));
        assert_eq!(status, 200);
        assert!(!headers.contains("access-control-allow-origin"));
        assert!(headers.contains("cache-control: no-store"));
        assert!(headers.contains("x-content-type-options: nosniff"));
        assert!(TestService::start_at("0.0.0.0:0").is_err());
    }

    #[test]
    fn service_stores_image_and_serves_it_on_demand() {
        let service = TestService::start_at("127.0.0.1:0").expect("start test service");
        let addr = service
            .base_url()
            .strip_prefix("http://")
            .expect("base url");
        let png = b"\x89PNG\r\n\x1a\nfake";
        let mut event: Value = serde_json::from_str(&sample_event("image-event")).expect("json");
        event["image"] = serde_json::json!({
            "mime": "image/png",
            "width": 2,
            "height": 1,
            "data_base64": STANDARD.encode(png),
        });
        let body = event.to_string();
        let (status, _) = http_request(addr, &post_request(addr, "application/json", &body));
        assert_eq!(status, 204);
        let (status, body) = http_request(addr, &get_request(addr, "/events"));
        assert_eq!(status, 200);
        let listed: Value = serde_json::from_slice(&body).expect("events json");
        assert_eq!(listed["events"][0]["image"]["width"], 2);
        assert_eq!(listed["events"][0]["image"]["height"], 1);
        assert_eq!(listed["events"][0]["image"]["bytes"], png.len());
        assert!(listed["events"][0]["image"].get("data_base64").is_none());
        let id = listed["events"][0]["id"].as_u64().expect("event id");
        let (status, image) =
            http_request(addr, &get_request(addr, &format!("/events/{id}/image")));
        assert_eq!(status, 200);
        assert_eq!(image, png);
    }

    #[test]
    fn service_body_limit_rejects_oversized_request() {
        let service = TestService::start_at("127.0.0.1:0").expect("start test service");
        let addr = service
            .base_url()
            .strip_prefix("http://")
            .expect("base url");
        let body = "x".repeat(MAX_BODY_BYTES + 1);
        let request = format!(
            "POST /hook HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (status, _) = http_request(addr, &request);
        assert_eq!(status, 413);
    }
}
