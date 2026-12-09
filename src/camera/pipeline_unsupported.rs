//! 非 Linux 平台的采集后端占位实现。
//!
//! 这一层目前只保证 macOS / Windows 能编译通过并给出清晰状态；
//! 真正的 AVFoundation / Media Foundation 采集会后续接入。

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Receiver;

use super::recording::RecordingCommand;
use super::session::FramePublisher;
use super::{CameraInfo, CameraStatus};

pub(super) fn run(
    info: CameraInfo,
    publisher: FramePublisher,
    _stop: Arc<AtomicBool>,
    _recording_rx: Receiver<RecordingCommand>,
) {
    log::warn!(
        "camera {}: capture backend is not implemented on {}",
        info.device.display(),
        std::env::consts::OS
    );
    publisher.set_status(CameraStatus::Error(format!(
        "camera capture is not implemented on {} yet",
        std::env::consts::OS
    )));
}
