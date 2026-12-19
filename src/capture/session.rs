//! 采集会话生命周期与 UI 之间的数据交接。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as CommandReceiver, Sender as CommandSender};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};

use super::CameraCommand;
use super::pipeline;
use crate::domain::camera::{CameraCapabilities, CameraInfo, CameraStatus, StreamFormat};
use crate::domain::control::{ControlId, ControlValue};
use crate::domain::detection::{Detection, ScanFormats};
use crate::domain::error::{CaptureError, CaptureResult, Issue};
use crate::domain::frame::Frame;
use crate::domain::recording::{RecordingState, RecordingSummary};
use crate::platform::CameraMetrics;
use rust_i18n::t;

/// UI 每次唤醒时取走的一份快照。
///
/// `frame` 是最新一帧（可能为 `None`），`status` 是当前状态。
#[derive(Debug)]
pub struct CameraSnapshot {
    pub status: CameraStatus,
    pub frame: Option<Frame>,
    /// 最近一次分析结果；分析可能落后于画面，因此与 `frame` 独立。
    pub detections: Arc<Vec<Detection>>,
    pub recording: RecordingState,
    pub capabilities: Option<Arc<CameraCapabilities>>,
    /// 采集线程产生的非致命错误；UI 消费一次后清空。
    pub issues: Vec<Issue>,
    /// 最近收尾完成的录像；UI 消费一次后清空。
    pub recording_reports: Vec<RecordingSummary>,
}

/// 只保留「最新一帧」的邮箱。
///
/// 采集线程写入时不会排队，UI 处理不过来时会自然丢弃旧帧，
/// 从而避免高帧率下内存无限增长或画面延迟累积。
pub struct CameraMailbox {
    state: Mutex<MailboxState>,
}

struct MailboxState {
    status: CameraStatus,
    frame: Option<Frame>,
    detections: Arc<Vec<Detection>>,
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    issues: VecDeque<Issue>,
    recording_reports: VecDeque<RecordingSummary>,
}

impl CameraMailbox {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                status: CameraStatus::Connecting,
                frame: None,
                detections: crate::domain::detection::empty_detections(),
                recording: RecordingState::Idle,
                capabilities: None,
                issues: VecDeque::new(),
                recording_reports: VecDeque::new(),
            }),
        }
    }

    pub fn take(&self) -> CameraSnapshot {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        CameraSnapshot {
            status: state.status.clone(),
            frame: state.frame.take(),
            detections: Arc::clone(&state.detections),
            recording: state.recording.clone(),
            capabilities: state.capabilities.clone(),
            issues: state.issues.drain(..).collect(),
            recording_reports: state.recording_reports.drain(..).collect(),
        }
    }

    fn update(&self, wake: &Sender<()>, mutate: impl FnOnce(&mut MailboxState)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        mutate(&mut state);
        drop(state);
        wake_ui(wake);
    }

    fn store_status(&self, status: CameraStatus, wake: &Sender<()>) {
        self.update(wake, |state| state.status = status);
    }

    fn store_frame(&self, frame: Frame, detections: Arc<Vec<Detection>>, wake: &Sender<()>) {
        // 旧帧可能是一帧 4K BGRA（33 MB）；在锁内释放会把 munmap 的时间算到
        // UI 的 `take()` 上。先换出旧帧，放锁后再丢弃。
        let previous = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.detections = detections;
            state.frame.replace(frame)
        };
        drop(previous);
        wake_ui(wake);
    }

    fn store_recording(&self, recording: RecordingState, wake: &Sender<()>) {
        self.update(wake, |state| state.recording = recording);
    }

    fn store_capabilities(&self, capabilities: Arc<CameraCapabilities>, wake: &Sender<()>) {
        self.update(wake, |state| state.capabilities = Some(capabilities));
    }

    /// 采集线程已经退出时，控制项无法再写回设备。
    ///
    /// 保留分辨率 / 帧率 / 格式，让错误磁贴仍能改格式重连；但清掉控制项，
    /// 避免设置面板显示一组看起来可用、实际会失败的滑杆。
    fn clear_controls(&self, wake: &Sender<()>) {
        self.update(wake, |state| {
            let Some(capabilities) = state.capabilities.as_ref() else {
                return;
            };
            if capabilities.controls.is_empty() {
                return;
            }
            let mut updated = (**capabilities).clone();
            updated.controls.clear();
            state.capabilities = Some(Arc::new(updated));
        });
    }

    fn store_issue(&self, issue: Issue, wake: &Sender<()>) {
        // UI 每帧只取一次快照；保留少量最近错误，避免同一轮里后一条覆盖前一条。
        // 超过上限时丢弃最旧的条目，与通知面板的 32 条上限保持一致的“最新优先”。
        const MAX_PENDING_ISSUES: usize = 8;
        self.update(wake, |state| {
            if state.issues.len() >= MAX_PENDING_ISSUES {
                static WARNED: Once = Once::new();
                WARNED.call_once(|| {
                    log::warn!("dropping the oldest pending issue; UI is not draining");
                });
                state.issues.pop_front();
            }
            state.issues.push_back(issue);
        });
    }

    fn store_recording_report(&self, summary: RecordingSummary, wake: &Sender<()>) {
        // 录像收尾很少同时发生；保留少量结果，避免 UI 暂时停帧时丢掉成功通知。
        const MAX_PENDING_REPORTS: usize = 8;
        self.update(wake, |state| {
            if state.recording_reports.len() >= MAX_PENDING_REPORTS {
                log::warn!("dropping the oldest pending recording report; UI is not draining");
                state.recording_reports.pop_front();
            }
            state.recording_reports.push_back(summary);
        });
    }
}

fn wake_ui(wake: &Sender<()>) {
    // 容量为 1 的唤醒通道：已经有一个待处理通知时直接丢弃即可，
    // UI 处理通知时会读取邮箱中的最新状态。
    let _ = wake.try_send(());
}

/// 交给采集线程的发布器。
pub(super) struct FramePublisher {
    mailbox: Arc<CameraMailbox>,
    wake: Sender<()>,
}

impl FramePublisher {
    pub(super) fn set_status(&self, status: CameraStatus) {
        self.mailbox.store_status(status, &self.wake);
    }

    pub(super) fn publish(&self, frame: Frame, detections: Arc<Vec<Detection>>) {
        self.mailbox.store_frame(frame, detections, &self.wake);
    }

    pub(super) fn set_recording(&self, recording: RecordingState) {
        self.mailbox.store_recording(recording, &self.wake);
    }

    pub(super) fn set_capabilities(&self, capabilities: Arc<CameraCapabilities>) {
        self.mailbox.store_capabilities(capabilities, &self.wake);
    }

    /// 采集线程退出时清掉控制项，保留可切换的格式列表。
    pub(super) fn clear_controls(&self) {
        self.mailbox.clear_controls(&self.wake);
    }

    /// 报告一条需要 UI 展示的非致命错误。
    pub(super) fn report_issue(&self, issue: Issue) {
        self.mailbox.store_issue(issue, &self.wake);
    }

    /// 报告一次已成功收尾的录像，由 UI 展示带“打开文件夹”按钮的通知。
    pub(super) fn report_recording_saved(&self, summary: RecordingSummary) {
        self.mailbox.store_recording_report(summary, &self.wake);
    }
}

/// 在后台线程回收采集会话，避免 `join` 阻塞 GPUI 主线程。
///
/// 每次回收使用独立线程：某个驱动卡在关闭里时，不会阻塞其他相机的回收与重开。
/// 返回的通道在设备真正关闭后收到通知；线程创建失败时，会话已在调用方线程
/// 同步关闭（可能阻塞到驱动返回/ffmpeg 收尾），通道立即关闭，等待方可以继续。
pub fn reap(session: CaptureSession) -> Receiver<()> {
    let (done_tx, done_rx) = async_channel::bounded(1);
    let spawned = thread::Builder::new()
        .name("camera-reaper".to_string())
        .spawn(move || {
            drop(session);
            let _ = done_tx.send_blocking(());
        });
    if let Err(error) = spawned {
        // spawn 失败时闭包（连同 session 和 done_tx）已经被丢弃：
        // 设备会在调用方线程同步关闭，done_rx 也会立即关闭。
        log::error!("camera reaper thread failed to spawn: {error}");
    }
    done_rx
}

/// 一个正在运行的采集会话。
///
/// Drop 时会通知线程退出并等待其结束，确保设备节点被关闭。
/// 注意：这个 Drop 可能阻塞，应用层应通过 [`reap`] 在后台执行回收。
pub struct CaptureSession {
    mailbox: Arc<CameraMailbox>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    command_tx: CommandSender<CameraCommand>,
    metrics: Arc<CameraMetrics>,
    camera: String,
}

impl CaptureSession {
    /// 启动采集线程并立即返回。
    pub fn start(
        info: CameraInfo,
        scan_formats: ScanFormats,
    ) -> CaptureResult<(Self, Receiver<()>)> {
        Self::start_with_format(info, scan_formats, None)
    }

    /// 启动采集线程，并优先使用用户上次手动选择的格式。
    ///
    /// 打开失败时 UI 会拿到该设备实际支持的能力列表，用户改小分辨率/帧率后
    /// 再通过这里重建会话，而不会每次都回到默认选中的最高格式。
    pub fn start_with_format(
        info: CameraInfo,
        scan_formats: ScanFormats,
        preferred: Option<StreamFormat>,
    ) -> CaptureResult<(Self, Receiver<()>)> {
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        let mailbox = Arc::new(CameraMailbox::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (command_tx, command_rx): (_, CommandReceiver<CameraCommand>) = mpsc::channel();

        let publisher = FramePublisher {
            mailbox: Arc::clone(&mailbox),
            wake: wake_tx,
        };
        let thread_info = info.clone();
        let thread_stop = Arc::clone(&stop);

        // 指标 token 在启动线程注册；进入采集线程后 `enter()`，线程里申请的内存都记到这个相机上。
        let (metrics, mut token) = CameraMetrics::register();
        let metrics = Arc::new(metrics);
        let thread_metrics = Arc::clone(&metrics);

        let join = thread::Builder::new()
            .name(format!("camera-{}", info.index))
            .spawn(move || {
                let _metrics_guard = token.as_mut().map(|token| token.enter());
                thread_metrics.start_thread();
                pipeline::run(
                    thread_info,
                    publisher,
                    thread_stop,
                    command_rx,
                    scan_formats,
                    preferred,
                    thread_metrics,
                );
            })?;

        Ok((
            Self {
                mailbox,
                stop,
                join: Some(join),
                command_tx,
                metrics,
                camera: info.short_name().to_string(),
            },
            wake_rx,
        ))
    }

    pub fn mailbox(&self) -> &Arc<CameraMailbox> {
        &self.mailbox
    }

    pub fn metrics(&self) -> &Arc<CameraMetrics> {
        &self.metrics
    }

    /// 向采集线程发送命令；线程已退出时返回可展示的错误。
    fn send(&self, command: CameraCommand) -> CaptureResult<()> {
        self.command_tx.send(command).map_err(|_| {
            CaptureError::camera(self.camera.clone(), t!("session.thread_exited").to_string())
        })
    }

    pub fn start_recording(&self, path: std::path::PathBuf) -> CaptureResult<()> {
        self.send(CameraCommand::StartRecording(path))
    }

    pub fn stop_recording(&self) -> CaptureResult<()> {
        self.send(CameraCommand::StopRecording)
    }

    pub fn set_format(&self, format: StreamFormat) -> CaptureResult<()> {
        self.send(CameraCommand::SetFormat(format))
    }

    pub fn set_control(&self, id: ControlId, value: ControlValue) -> CaptureResult<()> {
        self.send(CameraCommand::SetControl { id, value })
    }

    pub fn reset_controls(&self) -> CaptureResult<()> {
        self.send(CameraCommand::ResetControls)
    }

    pub fn set_scan_formats(&self, formats: ScanFormats) -> CaptureResult<()> {
        self.send(CameraCommand::SetScanFormats(formats))
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take()
            && let Err(payload) = join.join()
        {
            log::error!(
                "camera {} capture thread panicked: {}",
                self.camera,
                crate::util::panic_message(payload.as_ref())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::camera::{PixelFormat, StreamFormat};
    use crate::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};

    fn frame(value: u8) -> Frame {
        Frame {
            width: 1,
            height: 1,
            pixels: vec![value; 4],
            capture_fps: 30.0,
        }
    }

    fn empty_detections() -> Arc<Vec<Detection>> {
        crate::domain::detection::empty_detections()
    }

    #[test]
    fn mailbox_keeps_only_the_latest_frame() {
        let mailbox = CameraMailbox::new();
        let (wake, rx) = async_channel::bounded(1);

        mailbox.store_frame(frame(1), empty_detections(), &wake);
        mailbox.store_frame(frame(2), empty_detections(), &wake);

        // 两次写入只保留一个唤醒通知，但 UI 取到的是最新帧。
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());

        let snapshot = mailbox.take();
        assert_eq!(snapshot.frame.unwrap().pixels[0], 2);
    }

    #[test]
    fn take_clears_pending_frame() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);
        mailbox.store_frame(frame(3), empty_detections(), &wake);

        assert!(mailbox.take().frame.is_some());
        assert!(mailbox.take().frame.is_none());
    }

    #[test]
    fn issues_are_delivered_once() {
        let mailbox = CameraMailbox::new();
        let (wake, rx) = async_channel::bounded(1);

        mailbox.store_issue(Issue::error("录制失败", "disk full"), &wake);

        assert!(rx.try_recv().is_ok());
        let issues = mailbox.take().issues;
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].summary, "录制失败");
        assert!(mailbox.take().issues.is_empty());
    }

    #[test]
    fn recording_reports_are_delivered_once() {
        let mailbox = CameraMailbox::new();
        let (wake, rx) = async_channel::bounded(1);
        let summary = crate::domain::recording::RecordingSummary {
            path: std::path::PathBuf::from("/tmp/record_0.mkv"),
            frames: 120,
            dropped: 0,
            duration: std::time::Duration::from_secs(4),
            bytes: 1024,
        };

        mailbox.store_recording_report(summary.clone(), &wake);

        assert!(rx.try_recv().is_ok());
        assert_eq!(mailbox.take().recording_reports, vec![summary]);
        assert!(mailbox.take().recording_reports.is_empty());
    }

    fn recording_summary(index: usize) -> crate::domain::recording::RecordingSummary {
        crate::domain::recording::RecordingSummary {
            path: std::path::PathBuf::from(format!("/tmp/record_{index}.mkv")),
            frames: index as u64,
            dropped: 0,
            duration: std::time::Duration::from_secs(1),
            bytes: 1024,
        }
    }

    #[test]
    fn multiple_recording_reports_are_all_delivered() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);

        mailbox.store_recording_report(recording_summary(1), &wake);
        mailbox.store_recording_report(recording_summary(2), &wake);

        assert_eq!(
            mailbox.take().recording_reports,
            vec![recording_summary(1), recording_summary(2)]
        );
    }

    #[test]
    fn recording_report_overflow_drops_the_oldest() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);

        for index in 0..10 {
            mailbox.store_recording_report(recording_summary(index), &wake);
        }

        let reports = mailbox.take().recording_reports;
        assert_eq!(reports.len(), 8);
        assert_eq!(reports[0], recording_summary(2));
        assert_eq!(reports[7], recording_summary(9));
    }

    #[test]
    fn multiple_issues_in_one_wake_are_all_delivered() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);

        mailbox.store_issue(Issue::error("录像失败", "disk full"), &wake);
        mailbox.store_issue(Issue::warning("控制失败", "busy"), &wake);

        let issues = mailbox.take().issues;
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].summary, "录像失败");
        assert_eq!(issues[1].summary, "控制失败");
    }

    #[test]
    fn status_and_capabilities_are_kept_between_takes() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);
        let capabilities = Arc::new(CameraCapabilities {
            current: StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            formats: Vec::new(),
            controls: Vec::new(),
        });

        mailbox.store_status(CameraStatus::Connecting, &wake);
        mailbox.store_capabilities(Arc::clone(&capabilities), &wake);

        let snapshot = mailbox.take();
        assert_eq!(snapshot.status, CameraStatus::Connecting);
        assert!(Arc::ptr_eq(
            snapshot.capabilities.as_ref().unwrap(),
            &capabilities
        ));

        // 状态和 capabilities 不是「一次性」的，下一次 take 仍然可见。
        let snapshot = mailbox.take();
        assert_eq!(snapshot.status, CameraStatus::Connecting);
        assert!(snapshot.capabilities.is_some());
    }

    #[test]
    fn clear_controls_keeps_formats_for_the_error_tile() {
        let mailbox = CameraMailbox::new();
        let (wake, _rx) = async_channel::bounded(1);
        let capabilities = Arc::new(CameraCapabilities {
            current: StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            formats: vec![StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30)],
            controls: vec![ControlInfo {
                id: ControlId::Brightness,
                name: "Brightness".to_string(),
                kind: ControlKind::Integer {
                    min: 0,
                    max: 255,
                    step: 1,
                    value: 128,
                },
                default: ControlValue::Integer(128),
            }],
        });

        mailbox.store_capabilities(capabilities, &wake);
        mailbox.clear_controls(&wake);

        let capabilities = mailbox.take().capabilities.expect("capabilities kept");
        assert_eq!(capabilities.formats.len(), 1);
        assert!(capabilities.controls.is_empty());
    }
}
