//! 领域模型。
//!
//! 这一层只包含与业务相关的纯数据类型和规则，不依赖 `nokhwa`、`ffmpeg`、
//! GPUI 或任何平台 API。采集适配器负责把硬件/第三方库的数据转换成这里的类型，
//! UI 和应用层只消费这里的类型。

pub mod camera;
pub mod control;
pub mod detection;
pub mod error;
pub mod frame;
pub mod recording;

pub use camera::{CameraId, CameraInfo, CameraStatus, StreamFormat, StreamInfo};
pub use control::{ControlId, ControlInfo, ControlKind, ControlValue};
pub use detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
    ScanFormats,
};
pub use error::{CaptureError, CaptureResult, Issue, Severity, io_hint};
pub use frame::Frame;
pub use recording::{RecordingState, RecordingSummary};
