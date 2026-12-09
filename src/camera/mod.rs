//! 相机采集层。
//!
//! 使用 `nokhwa` 统一处理 Linux / macOS / Windows 的相机枚举、格式协商和取帧。
//! UI 只依赖本模块导出的数据类型。

mod decode;
mod enumerate;
mod pipeline;
mod recording;
mod session;
mod storage;

use std::path::PathBuf;

use nokhwa::utils::{
    CameraControl, CameraFormat, CameraIndex, ControlValueDescription, ControlValueSetter,
    KnownCameraControl, KnownCameraControlFlag,
};

pub use enumerate::list_cameras;
pub use recording::RecordingState;
pub use session::{CameraSnapshot, CaptureSession, SessionReaper};
pub use storage::{recording_path, snapshot_path};

use crate::vision::Detection;

/// 一个相机设备。
#[derive(Clone, Debug)]
pub struct CameraInfo {
    /// 应用内部的稳定 key（也作为启用/禁用集合的键）。
    pub device: PathBuf,
    /// 用于文件名和排序的数字序号。
    pub index: u32,
    pub name: String,
    pub description: String,
    /// 后端附加信息，Linux 下通常是 `/dev/videoN`。
    pub misc: String,
    pub nokhwa_index: CameraIndex,
}

impl CameraInfo {
    pub fn short_name(&self) -> &str {
        self.name.split(':').next().unwrap_or(&self.name).trim()
    }

    pub fn detail(&self) -> &str {
        if self.misc.is_empty() {
            &self.description
        } else {
            &self.misc
        }
    }
}

/// 实际采集参数。
#[derive(Clone, Debug)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
}

/// 一个可调节的相机控制项。
#[derive(Clone, Debug)]
pub struct ControlInfo {
    pub id: KnownCameraControl,
    pub name: String,
    pub kind: ControlKind,
}

#[derive(Clone, Debug)]
pub enum ControlKind {
    Integer {
        min: i64,
        max: i64,
        step: i64,
        value: i64,
    },
    Boolean {
        value: bool,
    },
    Enum {
        value: i64,
        possible: Vec<i64>,
    },
}

impl ControlInfo {
    pub fn from_control(control: &CameraControl) -> Option<Self> {
        if control.flag().iter().any(|flag| {
            matches!(
                flag,
                KnownCameraControlFlag::ReadOnly | KnownCameraControlFlag::Disabled
            )
        }) {
            return None;
        }

        let kind = match control.description() {
            ControlValueDescription::IntegerRange {
                min,
                max,
                value,
                step,
                ..
            } => ControlKind::Integer {
                min: *min,
                max: *max,
                step: (*step).max(1),
                value: *value,
            },
            ControlValueDescription::Boolean { value, .. } => {
                ControlKind::Boolean { value: *value }
            }
            ControlValueDescription::Enum {
                value, possible, ..
            } => ControlKind::Enum {
                value: *value,
                possible: possible.clone(),
            },
            _ => return None,
        };

        Some(Self {
            id: control.control(),
            name: control.name().to_string(),
            kind,
        })
    }

    pub fn value_label(&self) -> String {
        match &self.kind {
            ControlKind::Integer { value, .. } => value.to_string(),
            ControlKind::Boolean { value } => {
                if *value {
                    "On".to_string()
                } else {
                    "Off".to_string()
                }
            }
            ControlKind::Enum { value, .. } => value.to_string(),
        }
    }

    pub fn can_step(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Integer { .. } | ControlKind::Enum { .. }
        )
    }

    pub fn adjust(&self, forward: bool) -> Option<ControlValueSetter> {
        match &self.kind {
            ControlKind::Integer {
                min,
                max,
                step,
                value,
            } => {
                let delta = if forward { *step } else { -*step };
                Some(ControlValueSetter::Integer(
                    value.saturating_add(delta).clamp(*min, *max),
                ))
            }
            ControlKind::Boolean { value } => Some(ControlValueSetter::Boolean(!value)),
            ControlKind::Enum { value, possible } => {
                if possible.is_empty() {
                    return None;
                }
                let index = possible.iter().position(|item| item == value)?;
                let next = if forward {
                    (index + 1) % possible.len()
                } else {
                    (index + possible.len() - 1) % possible.len()
                };
                Some(ControlValueSetter::EnumValue(possible[next]))
            }
        }
    }
}

/// 相机支持的格式和可调参数。
#[derive(Clone, Debug)]
pub struct CameraCapabilities {
    pub current: CameraFormat,
    pub formats: Vec<CameraFormat>,
    pub controls: Vec<ControlInfo>,
}

/// UI → 采集线程的命令。
pub(crate) enum CameraCommand {
    StartRecording(PathBuf),
    StopRecording,
    SetFormat(CameraFormat),
    SetControl {
        id: KnownCameraControl,
        value: ControlValueSetter,
    },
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
    /// 紧凑排列的 RGBA8 像素，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
    /// 采集侧的平滑帧率。
    pub capture_fps: f32,
    /// 预留给 ROI / 条码检测，预览阶段为空。
    pub detections: Vec<Detection>,
}
