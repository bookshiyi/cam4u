//! 相机采集层。
//!
//! 职责边界：
//! - 枚举 Linux V4L2 摄像头（[`list_cameras`]）
//! - 协商采集格式、读取并解码视频帧（`pipeline`）
//! - 通过 `CameraMailbox` 把「最新一帧 + 状态」交给 UI，天然丢弃积压帧
//!
//! UI 只依赖本模块导出的数据类型，不直接接触 V4L2。

#[cfg(target_os = "linux")]
mod decode;
#[cfg(target_os = "linux")]
mod enumerate;
#[cfg(target_os = "linux")]
mod format;
mod recording;
mod session;
mod storage;

#[cfg(target_os = "linux")]
mod pipeline;
#[cfg(not(target_os = "linux"))]
#[path = "pipeline_unsupported.rs"]
mod pipeline;

#[cfg(target_os = "linux")]
use v4l::FourCC;

#[cfg(target_os = "linux")]
pub use enumerate::list_cameras;
#[cfg(not(target_os = "linux"))]
pub fn list_cameras() -> Vec<CameraInfo> {
    Vec::new()
}
pub use recording::RecordingState;
pub use session::{CameraSnapshot, CaptureSession};
pub use storage::{recording_path, snapshot_path};

/// 当前平台是否已经接入真实的相机采集后端。
pub const CAPTURE_SUPPORTED: bool = cfg!(target_os = "linux");

use crate::vision::Detection;

/// 一个已经枚举到的采集设备。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    /// 设备节点，例如 `/dev/video0`。
    pub device: std::path::PathBuf,
    /// 设备序号（`videoN` 中的 N）。
    pub index: u32,
    /// 驱动报告的设备名称。
    pub name: String,
    pub driver: String,
    pub bus: String,
}

impl CameraInfo {
    /// 用于 UI 展示的简短名称。
    pub fn short_name(&self) -> &str {
        self.name.split(':').next().unwrap_or(&self.name).trim()
    }
}

/// 当前支持的像素格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Motion-JPEG，USB 高分辨率下带宽占用最小。
    Mjpeg,
    /// YUYV 4:2:2，未压缩格式。
    Yuyv,
}

impl PixelFormat {
    #[cfg(target_os = "linux")]
    pub fn fourcc(self) -> FourCC {
        match self {
            Self::Mjpeg => FourCC::new(b"MJPG"),
            Self::Yuyv => FourCC::new(b"YUYV"),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mjpeg => "MJPG",
            Self::Yuyv => "YUYV",
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn from_fourcc(fourcc: FourCC) -> Option<Self> {
        match &fourcc.repr {
            b"MJPG" => Some(Self::Mjpeg),
            b"YUYV" => Some(Self::Yuyv),
            _ => None,
        }
    }
}

/// 实际协商到的采集参数。
#[derive(Clone, Copy, Debug)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
}

/// 相机会话的对外状态。
#[derive(Clone, Debug)]
pub enum CameraStatus {
    Connecting,
    Streaming(StreamInfo),
    Error(String),
}

impl CameraStatus {
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Streaming(_))
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

/// 一帧已解码为 RGBA8 的画面。
#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 紧凑排列的 RGBA8 像素，长度应为 `width * height * 4`。
    pub pixels: Vec<u8>,
    /// 采集侧的平滑帧率。
    pub capture_fps: f32,
    /// 预留给 ROI / 条码检测，预览阶段为空。
    pub detections: Vec<Detection>,
}
