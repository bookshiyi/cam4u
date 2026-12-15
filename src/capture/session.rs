//! 采集会话生命周期与 UI 之间的数据交接。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as CommandReceiver, Sender as CommandSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};

use super::CameraCommand;
use super::pipeline;
use crate::domain::camera::{CameraCapabilities, CameraInfo, CameraStatus, StreamFormat};
use crate::domain::control::{ControlId, ControlValue};
use crate::domain::detection::ScanFormats;
use crate::domain::error::{CaptureError, CaptureResult, Issue};
use crate::domain::frame::Frame;
use crate::domain::recording::RecordingState;
use crate::platform::CameraMetrics;
use rust_i18n::t;

/// UI 每次唤醒时取走的一份快照。
///
/// `frame` 是最新一帧（可能为 `None`），`status` 是当前状态。
#[derive(Debug)]
pub struct CameraSnapshot {
    pub status: CameraStatus,
    pub frame: Option<Frame>,
    pub recording: RecordingState,
    pub capabilities: Option<Arc<CameraCapabilities>>,
    /// 采集线程产生的非致命错误；UI 消费一次后清空。
    pub issue: Option<Issue>,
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
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    issue: Option<Issue>,
}

impl CameraMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                status: CameraStatus::Connecting,
                frame: None,
                recording: RecordingState::Idle,
                capabilities: None,
                issue: None,
            }),
        }
    }

    pub fn take(&self) -> CameraSnapshot {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        CameraSnapshot {
            status: state.status.clone(),
            frame: state.frame.take(),
            recording: state.recording.clone(),
            capabilities: state.capabilities.clone(),
            issue: state.issue.take(),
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

    fn store_frame(&self, frame: Frame, wake: &Sender<()>) {
        self.update(wake, |state| state.frame = Some(frame));
    }

    fn store_recording(&self, recording: RecordingState, wake: &Sender<()>) {
        self.update(wake, |state| state.recording = recording);
    }

    fn store_capabilities(&self, capabilities: Arc<CameraCapabilities>, wake: &Sender<()>) {
        self.update(wake, |state| state.capabilities = Some(capabilities));
    }

    fn store_issue(&self, issue: Issue, wake: &Sender<()>) {
        self.update(wake, |state| state.issue = Some(issue));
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

    pub(super) fn publish(&self, frame: Frame) {
        self.mailbox.store_frame(frame, &self.wake);
    }

    pub(super) fn set_recording(&self, recording: RecordingState) {
        self.mailbox.store_recording(recording, &self.wake);
    }

    pub(super) fn set_capabilities(&self, capabilities: Arc<CameraCapabilities>) {
        self.mailbox.store_capabilities(capabilities, &self.wake);
    }

    /// 报告一条需要 UI 展示的非致命错误。
    pub(super) fn report_issue(&self, issue: Issue) {
        self.mailbox.store_issue(issue, &self.wake);
    }
}

/// 在后台线程回收采集会话，避免 `join` 阻塞 GPUI 主线程。
///
/// 线程创建失败属于启动期的不可恢复错误；这里直接失败，而不是退回到
/// 在 UI 线程同步回收相机（那会违反本类型存在的目的）。
pub struct SessionReaper {
    tx: CommandSender<(CaptureSession, Sender<()>)>,
}

impl SessionReaper {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(CaptureSession, Sender<()>)>();
        thread::Builder::new()
            .name("camera-reaper".to_string())
            .spawn(move || {
                while let Ok((session, done)) = rx.recv() {
                    drop(session);
                    let _ = done.send_blocking(());
                }
            })
            .expect("failed to spawn camera reaper");
        Self { tx }
    }

    /// 把会话交给后台线程回收，并在设备真正关闭后通过返回的通道通知调用方。
    pub fn reap(&self, session: CaptureSession) -> Receiver<()> {
        let (done_tx, done_rx) = async_channel::bounded(1);
        if let Err(error) = self.tx.send((session, done_tx)) {
            // reaper 线程已退出（应用销毁中）：把阻塞的 Drop 移到临时线程，
            // 并在真正关闭后再通知调用方。
            let (session, done) = error.0;
            if let Err(error) = thread::Builder::new()
                .name("camera-reaper-fallback".to_string())
                .spawn(move || {
                    drop(session);
                    let _ = done.send_blocking(());
                })
            {
                // spawn 失败时闭包（连同 session 和 done）已经被丢弃：设备会在
                // 调用方线程同步关闭，done 关闭会让等待方立即继续。记录原因，
                // 不把这个极少见的失败伪装成成功；这是可能短暂阻塞调用方的例外。
                log::error!("camera reaper fallback failed to spawn: {error}");
            }
        }
        done_rx
    }
}

impl Default for SessionReaper {
    fn default() -> Self {
        Self::new()
    }
}

/// 一个正在运行的采集会话。
///
/// Drop 时会通知线程退出并等待其结束，确保设备节点被关闭。
/// 注意：这个 Drop 可能阻塞，应用层应通过 [`SessionReaper`] 在后台执行回收。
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
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::camera::{PixelFormat, StreamFormat};

    fn frame(value: u8) -> Frame {
        Frame {
            width: 1,
            height: 1,
            pixels: vec![value; 4],
            capture_fps: 30.0,
            detections: Default::default(),
        }
    }

    #[test]
    fn mailbox_keeps_only_the_latest_frame() {
        let mailbox = CameraMailbox::new();
        let (wake, rx) = async_channel::bounded(1);

        mailbox.store_frame(frame(1), &wake);
        mailbox.store_frame(frame(2), &wake);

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
        mailbox.store_frame(frame(3), &wake);

        assert!(mailbox.take().frame.is_some());
        assert!(mailbox.take().frame.is_none());
    }

    #[test]
    fn issues_are_delivered_once() {
        let mailbox = CameraMailbox::new();
        let (wake, rx) = async_channel::bounded(1);

        mailbox.store_issue(Issue::error("录制失败", "disk full"), &wake);

        assert!(rx.try_recv().is_ok());
        let issue = mailbox.take().issue.expect("issue is delivered");
        assert_eq!(issue.summary, "录制失败");
        assert!(mailbox.take().issue.is_none());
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
}
