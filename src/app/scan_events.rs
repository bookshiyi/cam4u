//! 扫码事件生产者：唯一负责物理目标跟踪与事件时间戳。
//!
//! 本地日志与 Webhook 都是它的下游消费者，不再各自维护去重状态。
//! 同一帧新产出的目标共用同一个 RFC 3339 时间戳，两个出口收到的事件完全一致；
//! 消费者单独启用/切换时的重放只发给该消费者，并使用调用方传入的重放时刻。

use std::time::Instant;

use chrono::{DateTime, Local, SecondsFormat};

use crate::domain::camera::CameraId;
use crate::domain::detection::Detection;
use crate::domain::scan::{DEDUP_WINDOW, ScanEvent, ScanTracker};

pub struct ScanProducer {
    tracker: ScanTracker,
}

impl Default for ScanProducer {
    fn default() -> Self {
        Self::new()
    }
}

impl ScanProducer {
    pub fn new() -> Self {
        Self {
            tracker: ScanTracker::new(DEDUP_WINDOW),
        }
    }

    /// 清空全部目标跟踪状态；两个消费者都关闭后调用。
    pub fn clear(&mut self) {
        self.tracker.clear();
    }

    /// 观察一帧里的整批检测（含黄框 ROI），返回本帧新出现的已解码事件。
    pub fn observe(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        detections: &[Detection],
        now: Instant,
        at: DateTime<Local>,
    ) -> Vec<ScanEvent> {
        let time = at.to_rfc3339_opts(SecondsFormat::Millis, false);
        self.tracker
            .observe(camera, detections, now)
            .into_iter()
            .map(|key| key.event(camera_name, time.clone()))
            .collect()
    }

    /// 返回该相机当前仍活跃的已解码事件；用于消费者重新启用时只向它重放。
    ///
    /// 重放事件使用调用方给出的 `at` 作为重放时刻时间戳；同时按 `now`
    /// 过滤已经离开窗口的目标，不要求调用方先执行 `observe`。
    pub fn active_events(
        &mut self,
        camera: &CameraId,
        camera_name: &str,
        now: Instant,
        at: DateTime<Local>,
    ) -> Vec<ScanEvent> {
        let time = at.to_rfc3339_opts(SecondsFormat::Millis, false);
        self.tracker
            .active_decoded(camera, now)
            .into_iter()
            .map(|key| key.event(camera_name, time.clone()))
            .collect()
    }

    /// 相机被移除时清掉它的目标，避免重新插入同一 id 时沿用旧会话状态。
    pub fn remove_camera(&mut self, camera: &CameraId) {
        self.tracker.remove_camera(camera);
    }
}

#[cfg(test)]
mod tests;
