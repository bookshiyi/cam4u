//! 已解码的一帧画面。

use crate::domain::detection::Detection;

/// 一帧已解码为 RGBA8 的画面。
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 紧凑排列的 RGBA8 像素，长度为 `width * height * 4`。
    pub pixels: Vec<u8>,
    /// 采集侧的平滑帧率。
    pub capture_fps: f32,
    /// 当前帧的 ROI / 条码检测结果；没有结果时为空。
    pub detections: Vec<Detection>,
}

impl Frame {
    /// RGBA8 数据应有的字节数；尺寸溢出时返回 `None`。
    pub fn expected_pixel_len(width: u32, height: u32) -> Option<usize> {
        (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)
    }

    pub fn has_valid_pixels(&self) -> bool {
        Self::expected_pixel_len(self.width, self.height) == Some(self.pixels.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_rgba_buffer_size() {
        let mut frame = Frame {
            width: 2,
            height: 2,
            pixels: vec![0; 16],
            capture_fps: 30.0,
            detections: Vec::new(),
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
}
