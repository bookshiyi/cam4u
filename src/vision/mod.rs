//! 视觉分析：使用 zxing-cpp 检测条形码/二维码，并返回四角框。
//!
//! 分析在工作线程中执行，采集线程只负责提交缩放后的灰度图，避免解码阻塞
//! 取帧。结果通过「最新结果」邮箱回传，UI 每帧读取一次。

mod decode;
mod prepare;
mod refine;
mod worker;

pub use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect,
};
pub use worker::VisionWorker;

use crate::domain::frame::Frame;

/// 同步分析一帧（主要供测试和工作线程使用）。
pub fn analyze(frame: &Frame) -> Vec<Detection> {
    let Some(prepared) = prepare::Prepared::from_frame(frame) else {
        return Vec::new();
    };
    analyze_prepared(&prepared)
}

pub(crate) fn analyze_prepared(prepared: &prepare::Prepared) -> Vec<Detection> {
    decode::decode(prepared)
}
