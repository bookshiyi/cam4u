//! 相机采集层。
//!
//! `nokhwa` / `ffmpeg` 只出现在本模块内部；平台层观测（CPU/GPU/内存）在
//! [`crate::platform`]。对外暴露的是 [`crate::domain`] 中的领域类型与采集会话
//! 接口，UI 只通过 [`CaptureSession`] 发送命令、从 [`CameraSnapshot`] /
//! [`CameraMailbox`] 读取状态和画面。

mod capabilities;
mod decode;
mod ffmpeg;
mod fps;
mod frame_size;
mod nokhwa;
mod pipeline;
mod profile;
mod recording;
mod session;
mod storage;

use std::path::PathBuf;

use crate::domain::camera::StreamFormat;
use crate::domain::control::{ControlId, ControlValue};
use crate::domain::detection::ScanFormats;

pub use nokhwa::{initialize, list_cameras};
pub use session::{CameraMailbox, CameraSnapshot, CaptureSession, reap};
pub use storage::{recording_path, snapshot_path};

/// UI → 采集线程的命令。
#[derive(Debug)]
pub(crate) enum CameraCommand {
    StartRecording(PathBuf),
    StopRecording,
    SetFormat(StreamFormat),
    SetControl { id: ControlId, value: ControlValue },
    ResetControls,
    SetScanFormats(ScanFormats),
}
