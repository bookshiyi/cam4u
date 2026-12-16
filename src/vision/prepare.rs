//! 分析前的图像准备：BGRA → 灰度，并限制分析尺寸。

use crate::domain::frame::Frame;

/// 分析用图像的最长边。
///
/// 这是面向多相机 demo 的取值：1080p 以下保持原生分辨率，4K 相机降到
/// 2560 长边，尽量保留小条码细节，而不是直接压到 1080p。
pub const MAX_ANALYSIS_DIM: u32 = 2560;

#[derive(Debug)]
pub struct Prepared {
    width: u32,
    height: u32,
    luma: Vec<u8>,
    /// 没有缩放时，`luma` 就是源分辨率缓冲，可以回收到下一帧继续使用。
    reusable: bool,
}

impl Prepared {
    pub fn from_frame(frame: &Frame) -> Option<Self> {
        Self::from_frame_with(frame, None)
    }

    /// 用可选的回收缓冲准备一帧。
    ///
    /// 仅当分析尺寸与源尺寸一致时才复用该缓冲；4K 降采样会产生新的缩放输出，
    /// 源缓冲在 `resize` 中被消费，不能直接留给下一帧。
    pub(crate) fn from_frame_with(frame: &Frame, recycled: Option<Vec<u8>>) -> Option<Self> {
        if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
            return None;
        }

        let (width, height) = fit_within(frame.width, frame.height, MAX_ANALYSIS_DIM);
        if width == frame.width && height == frame.height {
            let mut luma = recycled.unwrap_or_default();
            bgra_to_luma_into(&frame.pixels, &mut luma);
            return Some(Self {
                width,
                height,
                luma,
                reusable: true,
            });
        }

        // 需要缩小时由 `resize` 消费 luma 缓冲，避免再复制一整帧。
        let luma = resize(
            bgra_to_luma(&frame.pixels),
            frame.width,
            frame.height,
            width,
            height,
        )?;
        Some(Self {
            width,
            height,
            luma,
            reusable: false,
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

    pub fn is_reusable(&self) -> bool {
        self.reusable
    }

    pub fn into_luma(self) -> Vec<u8> {
        self.luma
    }
}

/// 按比例缩放到最长边不超过 `max_dim`。
pub fn fit_within(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim || longest == 0 {
        return (width, height);
    }
    let scale = max_dim as f32 / longest as f32;
    let scaled_width = ((width as f32 * scale).round() as u32).max(1);
    let scaled_height = ((height as f32 * scale).round() as u32).max(1);
    (scaled_width, scaled_height)
}

/// BGRA8 → 灰度。使用 Rec.601 权重，与大多数条形码检测器一致。
pub fn bgra_to_luma(pixels: &[u8]) -> Vec<u8> {
    let mut luma = Vec::new();
    bgra_to_luma_into(pixels, &mut luma);
    luma
}

/// 写入已有缓冲区，复用容量；调用方负责保证 `pixels` 长度是 4 的倍数。
///
/// 这里先 `resize` 再按下标写入，而不是逐像素 `push`：`push` 每次都带容量检查
/// 和长度更新，LLVM 无法向量化；4K 单帧实测可差 3 倍以上。多出来的清零开销
/// 远小于省下的分支/边界检查。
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

/// 双线性缩放。目标尺寸与源尺寸相同时直接返回原缓冲，避免一次整帧拷贝。
pub fn resize(
    src: Vec<u8>,
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Option<Vec<u8>> {
    if src_width == dst_width && src_height == dst_height {
        return Some(src);
    }
    let image = image::GrayImage::from_raw(src_width, src_height, src)?;
    Some(
        image::imageops::resize(
            &image,
            dst_width,
            dst_height,
            image::imageops::FilterType::Triangle,
        )
        .into_raw(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::Frame;

    #[test]
    fn rejects_a_frame_with_an_invalid_pixel_buffer() {
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![0; 15],
            capture_fps: 30.0,
            detections: Default::default(),
        };
        assert!(Prepared::from_frame(&frame).is_none());
    }

    #[test]
    fn reuses_the_recycled_luma_buffer_when_no_resize_is_needed() {
        let frame = Frame::from_rgba(2, 2, vec![255; 16], 30.0);
        let recycled = Vec::with_capacity(4);
        let pointer = recycled.as_ptr();

        let prepared = Prepared::from_frame_with(&frame, Some(recycled)).expect("prepared frame");
        assert!(prepared.is_reusable());
        assert_eq!(prepared.luma().len(), 4);
        assert_eq!(prepared.luma().as_ptr(), pointer);
        assert_eq!(prepared.into_luma().capacity(), 4);
    }

    #[test]
    fn fit_preserves_aspect_ratio() {
        assert_eq!(fit_within(1920, 1080, 1280), (1280, 720));
        assert_eq!(fit_within(640, 480, 1280), (640, 480));
        assert_eq!(fit_within(1, 4000, 1000), (1, 1000));
    }

    #[test]
    fn luma_conversion_uses_rec601_weights() {
        assert_eq!(bgra_to_luma(&[255, 255, 255, 255]), vec![255]);
        assert_eq!(bgra_to_luma(&[0, 0, 0, 255]), vec![0]);
        assert!(bgra_to_luma(&[0, 255, 0, 255])[0] > bgra_to_luma(&[0, 0, 255, 255])[0]);
    }

    #[test]
    fn resize_keeps_expected_length() {
        let src = [0u8, 100, 200, 255];
        let out = resize(src.to_vec(), 2, 2, 3, 3).expect("valid source buffer");
        assert_eq!(out.len(), 9);
        assert!(out.iter().any(|v| *v > 0));
    }

    #[test]
    fn resize_rejects_an_invalid_source_buffer() {
        assert!(resize(vec![0; 3], 2, 2, 3, 3).is_none());
    }
}
