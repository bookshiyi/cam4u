//! 扫码结果出站 Webhook：独立发送线程 + 有界队列。
//!
//! 目标 URL 和事件格式由设置与 `domain::scan` 提供；这里只负责把新扫码事件
//! POST 出去，不重试、不阻塞 UI。失败只记日志，下一条事件继续尝试。

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::domain::detection::Detection;
use crate::domain::frame::Frame;
use crate::domain::scan::{ScanEvent, ScanImage};
use crate::overlay;
use crate::settings::{redact_webhook_url, validate_webhook_url};

/// UI 线程到发送线程之间最多排队的批次（`WebhookJob`）；一个批次可含多条事件，
/// 图片另有字节预算限制。
const QUEUE_CAPACITY: usize = 64;
/// 队列里等待发送的图片原始像素总预算；超过后事件降级为不带图片。
const MAX_QUEUED_IMAGE_BYTES: usize = 128 * 1024 * 1024;
/// 单次 HTTP 请求总超时，避免接收方卡住导致工作线程长期不处理后续事件。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct Limits {
    queue_capacity: usize,
    max_image_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            queue_capacity: QUEUE_CAPACITY,
            max_image_bytes: MAX_QUEUED_IMAGE_BYTES,
        }
    }
}

struct PendingImage {
    width: u32,
    height: u32,
    pixels: Arc<Vec<u8>>,
    detections: Arc<Vec<Detection>>,
}

struct WebhookJob {
    epoch: u64,
    target: String,
    events: Vec<ScanEvent>,
    image: Option<PendingImage>,
    image_bytes: usize,
}

struct QueueState {
    target: Option<String>,
    epoch: u64,
    jobs: VecDeque<WebhookJob>,
    queued_image_bytes: usize,
    closed: bool,
    /// 是否有 job 已被 worker 取出正在处理（含编码/等待 HTTP 响应）。
    in_flight: bool,
    /// worker 已退出（正常退出或 panic）；之后允许 set_url 重启。
    worker_dead: bool,
}

struct QueueShared {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl QueueShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct Webhook {
    shared: Option<Arc<QueueShared>>,
    handle: Option<JoinHandle<()>>,
    queue_full_warned: bool,
    limits: Limits,
    timeout: Duration,
}

impl Webhook {
    fn inactive(limits: Limits, timeout: Duration) -> Self {
        Self {
            shared: None,
            handle: None,
            queue_full_warned: false,
            limits,
            timeout,
        }
    }

    pub fn new(url: &str) -> io::Result<Self> {
        let mut webhook = Self::inactive(Limits::default(), REQUEST_TIMEOUT);
        webhook.set_url(url)?;
        Ok(webhook)
    }

    /// 发送线程启动失败时的降级实例：保存新 URL 时会再次尝试启动 worker。
    pub fn disabled() -> Self {
        Self::inactive(Limits::default(), REQUEST_TIMEOUT)
    }

    #[cfg(test)]
    fn start_with_limits(url: &str, timeout: Duration, limits: Limits) -> io::Result<Self> {
        let mut webhook = Self::inactive(limits, timeout);
        webhook.set_url(url)?;
        Ok(webhook)
    }

    /// 当前是否已有运行中的发送线程且目标非空。
    pub fn is_active(&self) -> bool {
        let Some(shared) = &self.shared else {
            return false;
        };
        let state = shared.lock();
        !state.closed && !state.worker_dead && state.target.is_some()
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        let Some(shared) = &self.shared else {
            return true;
        };
        let state = shared.lock();
        state.jobs.is_empty() && !state.in_flight
    }

    fn start_worker(&mut self, target: String) -> io::Result<()> {
        let shared = Arc::new(QueueShared {
            state: Mutex::new(QueueState {
                target: Some(target.clone()),
                epoch: 0,
                jobs: VecDeque::new(),
                queued_image_bytes: 0,
                closed: false,
                in_flight: false,
                worker_dead: false,
            }),
            ready: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let timeout = self.timeout;
        let handle = thread::Builder::new()
            .name("cam4u-webhook".to_string())
            .spawn(move || run_worker(worker_shared, timeout))?;
        self.shared = Some(shared);
        self.handle = Some(handle);
        Ok(())
    }

    /// 更新目标 URL（空字符串关闭推送）；真正清空旧队列并释放图片预算。
    ///
    /// 若 worker 之前启动失败（disabled 状态），保存非空 URL 时会再次尝试启动。
    /// 非法 URL 返回 `InvalidInput`，由设置层保持与磁盘配置一致。
    pub fn set_url(&mut self, url: &str) -> io::Result<()> {
        let normalized = match validate_webhook_url(url) {
            Ok(validated) if validated.is_empty() => None,
            Ok(validated) => Some(validated),
            Err(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid webhook URL",
                ));
            }
        };
        let worker_exited = self.shared.as_ref().is_some_and(|shared| {
            let state = shared.lock();
            state.closed || state.worker_dead
        });
        if worker_exited {
            self.shared = None;
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
        if let Some(shared) = &self.shared {
            let mut state = shared.lock();
            if state.target == normalized {
                return Ok(());
            }
            state.target = normalized.clone();
            state.epoch = state.epoch.wrapping_add(1);
            let cleared: usize = state.jobs.drain(..).map(|job| job.image_bytes).sum();
            state.queued_image_bytes = state.queued_image_bytes.saturating_sub(cleared);
            drop(state);
            self.queue_full_warned = false;
            return Ok(());
        }
        if let Some(target) = normalized {
            self.start_worker(target)?;
        }
        self.queue_full_warned = false;
        Ok(())
    }

    /// 接收生产者产出的新扫码事件并尝试入队；返回实际入队的事件数。
    ///
    /// 去重由上游生产者完成；这里只负责队列/图片预算与后台 HTTP 发送。
    /// 同一批事件共享一份带 ROI/标签的画面，按批次计一次图片预算；图片预算不足时
    /// 只降级为不带图片的事件，只有队列本身满/关闭才丢弃事件。
    pub fn publish_events(
        &mut self,
        events: &[ScanEvent],
        detections: &Arc<Vec<Detection>>,
        frame: Option<&Frame>,
    ) -> usize {
        if events.is_empty() {
            return 0;
        }
        let Some(shared) = self.shared.as_ref().cloned() else {
            return 0;
        };

        let (target, epoch, queue_len, queued_image_bytes) = {
            let state = shared.lock();
            if state.closed || state.worker_dead {
                return 0;
            }
            let Some(target) = state.target.clone() else {
                return 0;
            };
            (
                target,
                state.epoch,
                state.jobs.len(),
                state.queued_image_bytes,
            )
        };
        if queue_len >= self.limits.queue_capacity {
            self.warn_queue_full_once("webhook: queue full; dropping scan event(s)");
            return 0;
        }

        let image_frame =
            frame.filter(|frame| frame.width > 0 && frame.height > 0 && frame.has_valid_pixels());
        let image_bytes = image_frame.map_or(0, |frame| frame.pixels.len());
        let attach_image = image_frame.is_some()
            && queued_image_bytes.saturating_add(image_bytes) <= self.limits.max_image_bytes;
        let image = if attach_image {
            image_frame.map(|frame| PendingImage {
                width: frame.width,
                height: frame.height,
                pixels: Arc::clone(&frame.pixels),
                detections: Arc::clone(detections),
            })
        } else {
            None
        };
        let queued_count = events.len();
        let job_image_bytes = if image.is_some() { image_bytes } else { 0 };
        let job = WebhookJob {
            epoch,
            target,
            events: events.to_vec(),
            image,
            image_bytes: job_image_bytes,
        };
        {
            let mut state = shared.lock();
            if state.closed || state.worker_dead {
                return 0;
            }
            if state.jobs.len() >= self.limits.queue_capacity {
                drop(state);
                self.warn_queue_full_once("webhook: queue full; dropping scan event(s)");
                return 0;
            }
            state.queued_image_bytes = state.queued_image_bytes.saturating_add(job_image_bytes);
            state.jobs.push_back(job);
            shared.ready.notify_one();
        }
        self.queue_full_warned = false;
        queued_count
    }

    fn warn_queue_full_once(&mut self, message: &str) {
        if !self.queue_full_warned {
            log::warn!("{message}");
            self.queue_full_warned = true;
        }
    }

    fn stop_worker(&mut self, join: bool) {
        if let Some(shared) = self.shared.take() {
            {
                let mut state = shared.lock();
                state.closed = true;
                state.target = None;
                state.epoch = state.epoch.wrapping_add(1);
                let cleared: usize = state.jobs.drain(..).map(|job| job.image_bytes).sum();
                state.queued_image_bytes = state.queued_image_bytes.saturating_sub(cleared);
            }
            shared.ready.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            if join {
                let _ = handle.join();
            } else {
                let _ = thread::Builder::new()
                    .name("cam4u-webhook-reap".to_string())
                    .spawn(move || {
                        let _ = handle.join();
                    });
            }
        }
    }

    #[cfg(test)]
    fn shutdown(&mut self) {
        self.stop_worker(true);
    }
}

impl Drop for Webhook {
    fn drop(&mut self) {
        self.stop_worker(false);
    }
}

struct WorkerExitGuard {
    shared: Arc<QueueShared>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.worker_dead = true;
        state.in_flight = false;
        self.shared.ready.notify_all();
    }
}

fn run_worker(shared: Arc<QueueShared>, timeout: Duration) {
    let _exit_guard = WorkerExitGuard {
        shared: Arc::clone(&shared),
    };
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .user_agent(format!("cam4u/{}", env!("CARGO_PKG_VERSION")))
        .build();
    let agent: ureq::Agent = config.into();
    loop {
        let job = {
            let mut state = shared.lock();
            loop {
                if state.closed {
                    return;
                }
                if let Some(job) = state.jobs.pop_front() {
                    if job.epoch != state.epoch {
                        state.queued_image_bytes =
                            state.queued_image_bytes.saturating_sub(job.image_bytes);
                        continue;
                    }
                    state.in_flight = true;
                    break job;
                }
                state = shared
                    .ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };

        if job_is_current(&shared, job.epoch) {
            let encoded = job.image.as_ref().map(|image| {
                overlay::annotated_png(
                    image.width,
                    image.height,
                    image.pixels.as_slice(),
                    &image.detections,
                )
                .map(|png| ScanImage {
                    mime: "image/png".to_string(),
                    width: image.width,
                    height: image.height,
                    data_base64: STANDARD.encode(png),
                })
            });
            if let Some(Err(error)) = &encoded {
                log::warn!(
                    "webhook: could not encode scan image; sending event without image: {error}"
                );
            }
            for event in &job.events {
                // 编码或上一个 HTTP 请求期间 URL 可能已切换/关闭，剩余事件必须丢弃。
                if !job_is_current(&shared, job.epoch) {
                    break;
                }
                let mut event = event.clone();
                if let Some(Ok(image)) = &encoded {
                    event.image = Some(image.clone());
                }
                deliver(&agent, &job.target, &event.to_json_line());
            }
        }
        let mut state = shared.lock();
        if job.image_bytes > 0 {
            state.queued_image_bytes = state.queued_image_bytes.saturating_sub(job.image_bytes);
        }
        state.in_flight = false;
        shared.ready.notify_all();
    }
}

fn job_is_current(shared: &QueueShared, epoch: u64) -> bool {
    let state = shared.lock();
    !state.closed && state.epoch == epoch
}

fn deliver(agent: &ureq::Agent, url: &str, body: &str) {
    match agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("X-Cam4u-Event", "scan")
        .send(body)
    {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                log::debug!("webhook: delivered scan event: HTTP {}", status.as_u16());
            } else {
                log::warn!(
                    "webhook: receiver returned HTTP {} for {}",
                    status.as_u16(),
                    redact_webhook_url(url)
                );
            }
        }
        Err(error) => {
            log::warn!(
                "webhook: delivery to {} failed: {}",
                redact_webhook_url(url),
                describe_error(&error)
            );
        }
    }
}

fn describe_error(error: &ureq::Error) -> &'static str {
    match error {
        ureq::Error::BadUri(_) => "invalid URL",
        ureq::Error::Timeout(_) => "timeout",
        ureq::Error::HostNotFound => "host not found",
        ureq::Error::ConnectionFailed => "connection failed",
        ureq::Error::Io(_) => "I/O error",
        ureq::Error::Tls(_) => "TLS error",
        ureq::Error::Protocol(_) => "protocol error",
        ureq::Error::StatusCode(_) => "HTTP error status",
        ureq::Error::RedirectFailed | ureq::Error::TooManyRedirects => "redirect refused",
        _ => "request failed",
    }
}

#[cfg(test)]
mod tests;
