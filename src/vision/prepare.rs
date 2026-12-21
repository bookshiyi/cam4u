//! 分析前的图像准备：BGRA → 灰度，并限制分析尺寸。

use crate::domain::frame::Frame;
use crate::util::{ResizeScratch, fit_within, resize_gray};

/// 分析用图像的最长边。
///
/// 这是面向多相机 demo 的取值：1080p 以下保持原生分辨率，4K 相机降到
/// 2560 长边，尽量保留小条码细节，而不是直接压到 1080p。
pub const MAX_ANALYSIS_DIM: u32 = 2560;

/// 视觉准备阶段可跨帧复用的缓冲。
///
/// 工作线程在分析结束后通过 [`PrepareBuffers::recycle`] 归还输出 luma，
/// 下一次准备继续复用同一块容量；缩放路径的源灰度图和水平/垂直临时缓冲
/// 也一直留在本结构里，避免每次 4K 提交重新分配大块内存。
#[derive(Debug, Default)]
pub(crate) struct PrepareBuffers {
    /// 分析用的输出灰度图（无缩放时是源分辨率，缩放时是目标分辨率）。
    luma: Vec<u8>,
    /// 需要缩放时保存 BGRA 转灰度后的完整源分辨率缓冲。
    source_luma: Vec<u8>,
    resize: ResizeScratch,
}

impl PrepareBuffers {
    /// 分析结束后回收输出 luma 缓冲，供下一帧继续使用。
    pub(crate) fn recycle(&mut self, prepared: Prepared) {
        self.luma = prepared.into_luma();
    }

    #[cfg(test)]
    pub(crate) fn luma_buffer(&self) -> &[u8] {
        &self.luma
    }
}

#[derive(Debug)]
pub struct Prepared {
    width: u32,
    height: u32,
    luma: Vec<u8>,
}

impl Prepared {
    pub fn from_frame(frame: &Frame) -> Option<Self> {
        let mut buffers = PrepareBuffers::default();
        Self::from_frame_with(frame, &mut buffers)
    }

    /// 用跨帧复用的缓冲准备一帧。
    ///
    /// 无缩放时直接复用 `buffers.luma`；需要缩放时先在可复用的
    /// `buffers.source_luma` 上做 BGRA→灰度，再用快速定点缩放到输出 luma
    /// （复用 `buffers.luma` 和 `buffers.resize`），不再经过 f32 中间图。
    pub(crate) fn from_frame_with(frame: &Frame, buffers: &mut PrepareBuffers) -> Option<Self> {
        if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
            return None;
        }

        let (width, height) = fit_within(frame.width, frame.height, MAX_ANALYSIS_DIM);
        let mut luma = std::mem::take(&mut buffers.luma);
        let pixels = frame.pixels.as_slice();

        if width == frame.width && height == frame.height {
            bgra_to_luma_into(pixels, &mut luma);
            return Some(Self {
                width,
                height,
                luma,
            });
        }

        bgra_to_luma_into(pixels, &mut buffers.source_luma);
        if resize_gray(
            &buffers.source_luma,
            frame.width,
            frame.height,
            width,
            height,
            &mut luma,
            &mut buffers.resize,
        )
        .is_none()
        {
            buffers.luma = luma;
            return None;
        }
        Some(Self {
            width,
            height,
            luma,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn luma(&self) -> &[u8] {
        &self.luma
    }

    pub fn into_luma(self) -> Vec<u8> {
        self.luma
    }
}

/// BGRA8 → 灰度，使用 Rec.601 权重，与大多数条形码检测器一致。
///
/// 写入已有 `luma` 缓冲区并复用其容量；输出长度固定为 `pixels.len() / 4`，
/// 末尾不足 4 字节的残余字节会被忽略。正常调用方传入完整 BGRA 像素，
/// 长度是 4 的倍数（`Frame::has_valid_pixels` 已校验）。
///
/// 实现上先 `resize` 再通过 zip 迭代写入，而不是逐像素 `push`：`push` 每次都带
/// 容量检查和长度更新，LLVM 无法向量化；4K 单帧实测可差 3 倍以上。`resize`
/// 多出来的清零开销远小于省下的分支/边界检查。
fn bgra_to_luma_into(pixels: &[u8], luma: &mut Vec<u8>) {
    let expected = pixels.len() / 4;
    luma.resize(expected, 0);
    for (out, pixel) in luma.iter_mut().zip(pixels.as_chunks::<4>().0) {
        let b = u32::from(pixel[0]);
        let g = u32::from(pixel[1]);
        let r = u32::from(pixel[2]);
        *out = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_frame_with_an_invalid_pixel_buffer() {
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: std::sync::Arc::new(vec![0; 15]),
            capture_fps: 30.0,
        };
        assert!(Prepared::from_frame(&frame).is_none());
    }

    #[test]
    fn reuses_the_recycled_luma_buffer_when_no_resize_is_needed() {
        let frame = Frame::from_rgba(2, 2, vec![255; 16], 30.0);
        let mut buffers = PrepareBuffers {
            luma: Vec::with_capacity(4),
            ..Default::default()
        };
        let pointer = buffers.luma.as_ptr();

        let prepared = Prepared::from_frame_with(&frame, &mut buffers).expect("prepared frame");
        assert_eq!(prepared.luma().len(), 4);
        assert_eq!(prepared.luma().as_ptr(), pointer);
        buffers.recycle(prepared);
        assert_eq!(buffers.luma.as_ptr(), pointer);
        assert!(buffers.luma.capacity() >= 4);
    }

    #[test]
    fn reuses_buffers_across_resized_preparations() {
        // 3000 宽超过 MAX_ANALYSIS_DIM，会走缩放路径。
        let width = 3000u32;
        let height = 4u32;
        let pixels = vec![200u8; width as usize * height as usize * 4];
        let frame = Frame::from_bgra(width, height, pixels, 30.0);

        let mut buffers = PrepareBuffers::default();
        let first = Prepared::from_frame_with(&frame, &mut buffers).expect("prepared frame");
        assert_eq!((first.width(), first.height()), (2560, 3));
        assert_eq!(first.luma().len(), 2560 * 3);
        let luma_pointer = first.luma().as_ptr();
        let source_pointer = buffers.source_luma.as_ptr();
        let source_capacity = buffers.source_luma.capacity();
        buffers.recycle(first);

        let second = Prepared::from_frame_with(&frame, &mut buffers).expect("prepared frame");
        assert_eq!(second.luma().as_ptr(), luma_pointer);
        assert_eq!(buffers.source_luma.as_ptr(), source_pointer);
        assert_eq!(buffers.source_luma.capacity(), source_capacity);
    }

    #[test]
    fn luma_conversion_uses_rec601_weights() {
        let mut luma = Vec::new();
        bgra_to_luma_into(&[255, 255, 255, 255], &mut luma);
        assert_eq!(luma, vec![255]);
        bgra_to_luma_into(&[0, 0, 0, 255], &mut luma);
        assert_eq!(luma, vec![0]);
        bgra_to_luma_into(&[0, 255, 0, 255], &mut luma);
        let green = luma[0];
        bgra_to_luma_into(&[0, 0, 255, 255], &mut luma);
        assert!(green > luma[0]);
    }

    #[test]
    fn luma_conversion_ignores_trailing_partial_pixel_bytes() {
        let mut luma = Vec::new();
        bgra_to_luma_into(&[255, 255, 255, 255, 0, 0, 0], &mut luma);
        assert_eq!(luma, vec![255], "only complete 4-byte pixels are converted");
    }

    #[test]
    fn resized_frame_keeps_expected_dimensions_and_luma() {
        // 2x2 -> 3x3 的缩放等价由 util 测试覆盖；这里验证准备路径的输出尺寸。
        let frame = Frame::from_bgra(3000, 4, vec![100; 3000 * 4 * 4], 30.0);
        let prepared = Prepared::from_frame(&frame).expect("prepared");
        assert_eq!(prepared.width(), 2560);
        assert_eq!(prepared.height(), 3);
        assert!(prepared.luma().iter().all(|&value| value == 100));
    }
}
