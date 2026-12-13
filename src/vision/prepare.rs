//! 分析前的图像准备：BGRA → 灰度，并限制分析尺寸。

use crate::domain::frame::Frame;

/// 分析用图像的最长边。
///
/// 这是面向多相机 demo 的取值：1080p 以下保持原生分辨率，4K 相机降到
/// 2560 长边，尽量保留小条码细节，而不是直接压到 1080p。
pub const MAX_ANALYSIS_DIM: u32 = 2560;

#[derive(Debug, Clone)]
pub struct Prepared {
    width: u32,
    height: u32,
    luma: Vec<u8>,
}

impl Prepared {
    pub fn from_frame(frame: &Frame) -> Option<Self> {
        if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
            return None;
        }

        let (width, height) = fit_within(frame.width, frame.height, MAX_ANALYSIS_DIM);
        let luma = if width == frame.width && height == frame.height {
            bgra_to_luma(&frame.pixels)
        } else {
            let full = bgra_to_luma(&frame.pixels);
            resize(&full, frame.width, frame.height, width, height)
        };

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
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|pixel| {
            let b = u32::from(pixel[0]);
            let g = u32::from(pixel[1]);
            let r = u32::from(pixel[2]);
            ((77 * r + 150 * g + 29 * b) >> 8) as u8
        })
        .collect()
}

/// 双线性缩放。目标尺寸与源尺寸相同时直接返回拷贝。
pub fn resize(
    src: &[u8],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
) -> Vec<u8> {
    if src_width == dst_width && src_height == dst_height {
        return src.to_vec();
    }
    let Some(image) = image::GrayImage::from_raw(src_width, src_height, src.to_vec()) else {
        return Vec::new();
    };
    image::imageops::resize(
        &image,
        dst_width,
        dst_height,
        image::imageops::FilterType::Triangle,
    )
    .into_raw()
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let out = resize(&src, 2, 2, 3, 3);
        assert_eq!(out.len(), 9);
        assert!(out.iter().any(|v| *v > 0));
    }
}
