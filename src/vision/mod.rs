//! 视觉分析：使用 zxing-cpp 检测条形码/二维码，并返回四角框。
//!
//! 分析在工作线程中执行，采集线程只提交共享帧（`Arc` 像素句柄），
//! 灰度化、缩放和解码都在工作线程完成，避免阻塞取帧。
//! 结果通过「最新结果」邮箱回传，采集线程读取最新结果并随相机快照发布给 UI。

mod decode;
mod prepare;
mod refine;
mod worker;

pub use worker::VisionWorker;

use crate::domain::detection::{Detection, ScanFormats};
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
    analyze_prepared(&prepared, formats)
}

pub(crate) fn analyze_prepared(
    prepared: &prepare::Prepared,
    formats: ScanFormats,
) -> Vec<Detection> {
    decode::decode_full(prepared, &decode::Formats::new(formats), false)
}
