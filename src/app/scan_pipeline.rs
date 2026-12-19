//! 扫码事件管线：单生产者（`ScanProducer`）+ 本地日志 / Webhook 两个消费者。
//!
//! 把 fanout、消费者启停重放与相机移除清理集中在无 GPUI 依赖的
//! [`ScanPipeline`] 中，`Cam4uApp` 只负责把快照和配置变化传进来。

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Local};

use super::scan_events::ScanProducer;
use super::scan_log::ScanLog;
use crate::domain::camera::CameraId;
use crate::domain::detection::Detection;
use crate::domain::frame::Frame;
use crate::settings::validate_webhook_url;
use crate::webhook::Webhook;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebhookConfigChange {
    pub url_changed: bool,
    pub enabled_changed: bool,
    pub image_changed: bool,
    /// 从 disabled / 未运行状态恢复为可发送状态。
    pub activated: bool,
}

/// 一次快照观察的结果；目前只有日志消费者需要把写盘错误交给 UI 提示。
pub struct ScanOutcome {
    pub log: Option<io::Result<usize>>,
}

pub struct ScanPipeline {
    producer: ScanProducer,
    log: ScanLog,
    logging: bool,
    log_replay: BTreeSet<CameraId>,
    log_replay_at: Option<DateTime<Local>>,
    webhook: Webhook,
    webhook_enabled: bool,
    webhook_url: String,
    include_scan_image: bool,
    webhook_replay: BTreeSet<CameraId>,
    webhook_replay_at: Option<DateTime<Local>>,
}

impl ScanPipeline {
    /// 启动发送线程失败时降级为 disabled Webhook，同时保留配置 URL 以便之后重试。
    pub fn new(
        log_path: PathBuf,
        webhook_url: &str,
        webhook_enabled: bool,
        include_scan_image: bool,
    ) -> (Self, Option<String>) {
        let validated = validate_webhook_url(webhook_url);
        let missing_url = webhook_enabled && webhook_url.trim().is_empty();
        let invalid_url = webhook_enabled && !missing_url && validated.is_err();
        let webhook_enabled = webhook_enabled && !missing_url && !invalid_url;
        let stored_url = validated
            .as_deref()
            .map(str::to_string)
            .unwrap_or_else(|_| webhook_url.to_string());
        let active_url = if webhook_enabled {
            stored_url.as_str()
        } else {
            ""
        };
        let (webhook, worker_error) = match Webhook::new(active_url) {
            Ok(webhook) => (webhook, None),
            Err(error) => {
                log::error!("webhook: failed to start worker thread: {error}");
                (Webhook::disabled(), Some(error.to_string()))
            }
        };
        let webhook_start_error = if missing_url {
            log::error!("webhook: enabled but URL is empty");
            Some("webhook is enabled but URL is empty".to_string())
        } else if invalid_url {
            log::error!("webhook: enabled with invalid URL");
            Some("invalid webhook URL".to_string())
        } else {
            worker_error
        };
        (
            Self {
                producer: ScanProducer::new(),
                log: ScanLog::new(log_path),
                logging: false,
                log_replay: BTreeSet::new(),
                log_replay_at: None,
                webhook,
                webhook_enabled,
                webhook_url: stored_url,
                include_scan_image,
                webhook_replay: BTreeSet::new(),
                webhook_replay_at: None,
            },
            webhook_start_error,
        )
    }

    pub fn logging(&self) -> bool {
        self.logging
    }

    pub fn log_path(&self) -> &Path {
        self.log.path()
    }

    pub fn webhook_enabled(&self) -> bool {
        self.webhook_enabled
    }

    pub fn webhook_url(&self) -> &str {
        &self.webhook_url
    }

    pub fn include_scan_image(&self) -> bool {
        self.include_scan_image
    }

    /// 配置上启用了 Webhook（总开关开启且 URL 非空），不代表发送线程一定存活。
    pub(crate) fn webhook_configured(&self) -> bool {
        self.webhook_enabled && !self.webhook_url.is_empty()
    }

    /// 配置启用且发送线程实际可发送；启动失败或 worker 退出时为 false。
    pub(crate) fn webhook_running(&self) -> bool {
        self.webhook_configured() && self.webhook.is_active()
    }

    #[cfg(test)]
    pub(crate) fn simulate_webhook_worker_failure(&mut self) {
        self.webhook = Webhook::disabled();
    }

    pub fn observing(&self) -> bool {
        self.logging || self.webhook_configured()
    }

    /// 打开日志时只登记日志消费者的重放集合与重放时刻，不影响 Webhook 状态。
    pub fn set_logging(
        &mut self,
        enabled: bool,
        cameras: &BTreeSet<CameraId>,
        at: DateTime<Local>,
    ) {
        if self.logging == enabled {
            return;
        }
        self.logging = enabled;
        if enabled {
            self.log_replay = cameras.clone();
            self.log_replay_at = Some(at);
        } else {
            // 关闭时释放句柄并丢弃未写事件：外部轮转/删除文件后不会继续写旧 inode。
            self.log.close();
            self.log_replay.clear();
            self.log_replay_at = None;
            self.clear_producer_if_idle();
        }
    }

    /// 更新 Webhook 配置；只有 `set_url` 成功后才提交运行态。
    ///
    /// URL 变化或从 disabled 恢复为可用时，只向 Webhook 登记重放集合；
    /// 共享跟踪器与日志消费者状态不受影响。
    pub fn configure_webhook(
        &mut self,
        url: &str,
        enabled: bool,
        include_scan_image: bool,
        cameras: &BTreeSet<CameraId>,
        at: DateTime<Local>,
    ) -> io::Result<WebhookConfigChange> {
        let normalized = validate_webhook_url(url)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid webhook URL"))?;
        if enabled && normalized.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "webhook enabled requires URL",
            ));
        }
        let url_changed = self.webhook_url != normalized;
        let enabled_changed = self.webhook_enabled != enabled;
        let image_changed = self.include_scan_image != include_scan_image;
        let was_active = self.webhook.is_active();
        let active_url = if enabled { normalized.as_str() } else { "" };
        self.webhook.set_url(active_url)?;
        let now_active = self.webhook.is_active();
        let activated = !was_active && now_active;

        self.webhook_url = normalized;
        self.webhook_enabled = enabled;
        self.include_scan_image = include_scan_image;
        if !self.webhook_configured() {
            self.webhook_replay.clear();
            self.webhook_replay_at = None;
            self.clear_producer_if_idle();
        } else if url_changed || activated {
            self.webhook_replay = cameras.clone();
            self.webhook_replay_at = Some(at);
        }
        Ok(WebhookConfigChange {
            url_changed,
            enabled_changed,
            image_changed,
            activated,
        })
    }

    /// 相机被移除/禁用时清掉生产者目标和挂起的重放标记。
    pub fn remove_camera(&mut self, camera: &CameraId) {
        self.producer.remove_camera(camera);
        self.log_replay.remove(camera);
        self.webhook_replay.remove(camera);
        if self.log_replay.is_empty() {
            self.log_replay_at = None;
        }
        if self.webhook_replay.is_empty() {
            self.webhook_replay_at = None;
        }
    }

    /// 观察一帧快照，只做一次目标跟踪，然后分发给启用的消费者。
    pub fn observe_snapshot(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detections: &Arc<Vec<Detection>>,
        frame: Option<&Frame>,
        now: Instant,
        at: DateTime<Local>,
    ) -> ScanOutcome {
        if !self.observing() {
            return ScanOutcome { log: None };
        }

        let new_events = self
            .producer
            .observe(camera, camera_name, detections.as_slice(), now, at);

        let log = if self.logging {
            let log_events = if self.log_replay.remove(camera) {
                let replay_at = self.log_replay_at.unwrap_or(at);
                if self.log_replay.is_empty() {
                    self.log_replay_at = None;
                }
                self.producer
                    .active_events(camera, camera_name, now, replay_at)
            } else {
                new_events.clone()
            };
            Some(self.log.deliver(&log_events, now))
        } else {
            None
        };

        if self.webhook_configured() {
            let webhook_events = if self.webhook_replay.remove(camera) {
                let replay_at = self.webhook_replay_at.unwrap_or(at);
                if self.webhook_replay.is_empty() {
                    self.webhook_replay_at = None;
                }
                self.producer
                    .active_events(camera, camera_name, now, replay_at)
            } else {
                new_events
            };
            let webhook_frame = self.include_scan_image.then_some(frame).flatten();
            self.webhook
                .publish_events(&webhook_events, detections, webhook_frame);
        }

        ScanOutcome { log }
    }

    fn clear_producer_if_idle(&mut self) {
        if !self.logging && !self.webhook_configured() {
            self.producer.clear();
            self.log_replay.clear();
            self.webhook_replay.clear();
            self.log_replay_at = None;
            self.webhook_replay_at = None;
        }
    }
}

#[cfg(test)]
mod tests;
