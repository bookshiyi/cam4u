//! 视觉分析：使用 zxing-cpp 检测条形码/二维码，并返回四角框。
//!
//! 分析在工作线程中执行，采集线程只负责提交缩放后的灰度图，避免解码阻塞
//! 取帧。结果通过「最新结果」邮箱回传，UI 每帧读取一次。

mod decode;
mod prepare;
mod refine;
mod worker;

pub use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
    ScanFormats,
};
pub use worker::VisionWorker;

use crate::domain::frame::Frame;

/// 同步分析一帧，默认检测全部码制（主要供测试使用）。
pub fn analyze(frame: &Frame) -> Vec<Detection> {
    analyze_with_formats(frame, ScanFormats::default())
}

/// 按选中的码制同步分析一帧。
pub fn analyze_with_formats(frame: &Frame, formats: ScanFormats) -> Vec<Detection> {
    let Some(prepared) = prepare::Prepared::from_frame(frame) else {
        return Vec::new();
    };
    analyze_prepared(&prepared, formats, false)
}

pub(crate) fn analyze_prepared(
    prepared: &prepare::Prepared,
    formats: ScanFormats,
    exhaustive: bool,
) -> Vec<Detection> {
    decode::decode(prepared, formats, exhaustive)
}
