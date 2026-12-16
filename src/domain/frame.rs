//! 已解码的一帧画面。

use std::sync::{Arc, LazyLock};

use crate::domain::detection::Detection;

/// 共享的空检测结果，避免没有识别结果时每帧分配一个新的 `Arc<Vec<_>>`。
static EMPTY_DETECTIONS: LazyLock<Arc<Vec<Detection>>> = LazyLock::new(|| Arc::new(Vec::new()));

/// 一帧已解码为 BGRA8 的画面。
///
/// 解码器可能输出 RGBA 或 BGRA（YUYV 的 SIMD 转换器直接输出 BGRA）；
/// RGBA 路径在发布前统一转换为 GPUI `RenderImage` 所需的 BGRA 字节序，
/// 截图导出 PNG 时再交换回 RGBA。
// 刻意不实现 `Clone`：帧包含完整像素缓冲，复制成本很高。
#[derive(Debug, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 紧凑排列的 BGRA8 像素，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
    /// 采集侧的平滑帧率。
    pub capture_fps: f32,
    /// 当前帧的 ROI / 条码检测结果；没有结果时为空。
    ///
    /// 用 `Arc` 共享给 UI，避免每一帧复制识别文本。
    pub detections: Arc<Vec<Detection>>,
}

impl Frame {
    /// 共享的空检测结果。
    pub(crate) fn empty_detections() -> Arc<Vec<Detection>> {
        Arc::clone(&EMPTY_DETECTIONS)
    }

    /// 从 RGBA8 像素构造帧，并转换成 GPUI 需要的 BGRA 字节序。
    pub fn from_rgba(width: u32, height: u32, mut pixels: Vec<u8>, capture_fps: f32) -> Self {
        swap_red_blue(&mut pixels);
        Self::from_bgra(width, height, pixels, capture_fps)
    }

    /// 从已经是 BGRA8 的像素构造帧（例如 YUYV 的 SIMD 转换器直接输出 BGRA）。
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>, capture_fps: f32) -> Self {
        debug_assert_eq!(Self::expected_pixel_len(width, height), Some(pixels.len()));
        Self {
            width,
            height,
            pixels,
            capture_fps,
            detections: Self::empty_detections(),
        }
    }

    /// BGRA8 数据应有的字节数；尺寸溢出时返回 `None`。
    pub fn expected_pixel_len(width: u32, height: u32) -> Option<usize> {
        (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)
    }

    pub fn has_valid_pixels(&self) -> bool {
        Self::expected_pixel_len(self.width, self.height) == Some(self.pixels.len())
    }
}

/// 原地交换每个像素的红、蓝通道：RGBA8 ↔ BGRA8。
///
/// 这里刻意使用下标循环而不是 `as_chunks_mut` / `slice::swap`：在 dev 配置下，
/// 依赖 crate（opt-level = 0）导出的泛型实例会通过函数指针逐像素调用，
/// 720p 单帧可慢到几十毫秒。按 32 位字处理可以让编译器合并为单次读写。
pub fn swap_red_blue(pixels: &mut [u8]) {
    let mut index = 0;
    while index + 3 < pixels.len() {
        let value = u32::from_le_bytes([
            pixels[index],
            pixels[index + 1],
            pixels[index + 2],
            pixels[index + 3],
        ]);
        // 0xAABBGGRR -> 0xAARRGGBB
        let swapped = (value & 0xFF00_FF00) | ((value >> 16) & 0xFF) | ((value & 0xFF) << 16);
        let [b0, b1, b2, b3] = swapped.to_le_bytes();
        pixels[index] = b0;
        pixels[index + 1] = b1;
        pixels[index + 2] = b2;
        pixels[index + 3] = b3;
        index += 4;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_bgra_buffer_size() {
        let mut frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![0; 16],
            capture_fps: 30.0,
            detections: Arc::default(),
        };
        assert!(frame.has_valid_pixels());

        frame.pixels.pop();
        assert!(!frame.has_valid_pixels());
    }

    #[test]
    fn expected_length_handles_overflow() {
        assert_eq!(Frame::expected_pixel_len(2, 2), Some(16));
        assert_eq!(Frame::expected_pixel_len(u32::MAX, u32::MAX), None);
    }

    #[test]
    fn swaps_red_and_blue_channels() {
        let mut pixels = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255];
        swap_red_blue(&mut pixels);
        assert_eq!(pixels, vec![0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn rgba_frames_are_converted_to_bgra() {
        let frame = Frame::from_rgba(1, 1, vec![255, 0, 0, 255], 30.0);
        assert_eq!(frame.pixels, vec![0, 0, 255, 255]);
        assert!(frame.has_valid_pixels());
        assert!(frame.detections.is_empty());
    }

    #[test]
    fn bgra_frames_are_kept_as_is() {
        let frame = Frame::from_bgra(1, 1, vec![0, 0, 255, 255], 30.0);
        assert_eq!(frame.pixels, vec![0, 0, 255, 255]);
        assert!(frame.has_valid_pixels());
    }
}
