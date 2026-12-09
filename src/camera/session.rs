//! 采集会话生命周期与 UI 之间的数据交接。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as CommandReceiver, Sender as CommandSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};

use super::pipeline;
use super::recording::{RecordingCommand, RecordingState};
use super::{CameraInfo, CameraStatus, Frame};
use crate::metrics::CameraMetrics;

/// UI 每次唤醒时取走的一份快照。
///
/// `frame` 是最新一帧（可能为 `None`），`status` 是当前状态。
#[derive(Debug)]
pub struct CameraSnapshot {
    pub status: CameraStatus,
    pub frame: Option<Frame>,
    pub recording: RecordingState,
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
}

impl CameraMailbox {
    fn new() -> Self {
        Self {
            state: Mutex::new(MailboxState {
                status: CameraStatus::Connecting,
                frame: None,
                recording: RecordingState::Idle,
            }),
        }
    }

    pub fn take(&self) -> CameraSnapshot {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        CameraSnapshot {
            status: state.status.clone(),
            frame: state.frame.take(),
            recording: state.recording.clone(),
        }
    }

    fn store_status(&self, status: CameraStatus, wake: &Sender<()>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.status = status;
        drop(state);
        wake_ui(wake);
    }

    fn store_frame(&self, frame: Frame, wake: &Sender<()>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.frame = Some(frame);
        drop(state);
        wake_ui(wake);
    }

    fn store_recording(&self, recording: RecordingState, wake: &Sender<()>) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.recording = recording;
        drop(state);
        wake_ui(wake);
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
}

/// 一个正在运行的采集会话。
///
/// Drop 时会通知线程退出并等待其结束，确保设备节点被关闭，
/// 这样重新扫描/重试时不会遇到 `EBUSY`。
pub struct CaptureSession {
    mailbox: Arc<CameraMailbox>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    recording_tx: CommandSender<RecordingCommand>,
    metrics: Arc<CameraMetrics>,
}

impl CaptureSession {
    /// 启动采集线程并立即返回。
    pub fn start(info: CameraInfo) -> std::io::Result<(Self, Receiver<()>)> {
        let (wake_tx, wake_rx) = async_channel::bounded(1);
        let mailbox = Arc::new(CameraMailbox::new());
        let stop = Arc::new(AtomicBool::new(false));
        let (recording_tx, recording_rx): (_, CommandReceiver<RecordingCommand>) = mpsc::channel();

        let publisher = FramePublisher {
            mailbox: Arc::clone(&mailbox),
            wake: wake_tx,
        };
        let thread_info = info.clone();
        let thread_stop = Arc::clone(&stop);

        // 指标在采集线程内部注册归属：线程里申请的内存都记到这个相机上。
        let (metrics, mut token) = CameraMetrics::register();
        let metrics = Arc::new(metrics);
        let thread_metrics = Arc::clone(&metrics);

        let join = thread::Builder::new()
            .name(format!("camera-{}", info.index))
            .spawn(move || {
                let _metrics_guard = token.as_mut().map(|token| token.enter());
                thread_metrics.start_thread();
                pipeline::run(thread_info, publisher, thread_stop, recording_rx);
            })?;

        Ok((
            Self {
                mailbox,
                stop,
                join: Some(join),
                recording_tx,
                metrics,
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

    pub fn start_recording(&self, path: std::path::PathBuf) {
        let _ = self.recording_tx.send(RecordingCommand::Start(path));
    }

    pub fn stop_recording(&self) {
        let _ = self.recording_tx.send(RecordingCommand::Stop);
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
