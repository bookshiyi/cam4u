//! 领域错误类型。
//!
//! 采集适配器负责把第三方错误（nokhwa、ffmpeg、io）转换成这里的类型；
//! 应用层只需要处理稳定的领域错误。

use std::io;

/// 采集层可能返回的错误。
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("camera enumeration failed: {0}")]
    Enumerate(String),

    #[error("camera {camera}: {message}")]
    Camera { camera: String, message: String },

    #[error("camera thread failed to start: {0}")]
    Spawn(#[from] io::Error),
}

impl CaptureError {
    pub fn camera(camera: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Camera {
            camera: camera.into(),
            message: message.into(),
        }
    }
}

pub type CaptureResult<T> = Result<T, CaptureError>;
