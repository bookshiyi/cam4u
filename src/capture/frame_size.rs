//! 原始帧的期望字节数。
//!
//! nokhwa 在 Linux 上可能返回按设备 buffer 容量填充的数据，解码前需要知道
//! 实际有效长度，避免把尾部 padding 当成像素。

use nokhwa::utils::FrameFormat;

pub(crate) fn expected_frame_size(format: FrameFormat, width: u32, height: u32) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    match format {
        FrameFormat::NV12 => pixels.checked_mul(3).map(|value| value / 2),
        FrameFormat::GRAY => Some(pixels),
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => pixels.checked_mul(3),
        FrameFormat::MJPEG | FrameFormat::YUYV => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_known_packed_sizes() {
        assert_eq!(expected_frame_size(FrameFormat::GRAY, 4, 2), Some(8));
        assert_eq!(expected_frame_size(FrameFormat::NV12, 4, 2), Some(12));
        assert_eq!(expected_frame_size(FrameFormat::RAWRGB, 4, 2), Some(24));
        assert_eq!(expected_frame_size(FrameFormat::RAWBGR, 4, 2), Some(24));
    }

    #[test]
    fn variable_length_formats_have_no_expected_size() {
        assert_eq!(expected_frame_size(FrameFormat::MJPEG, 4, 2), None);
        assert_eq!(expected_frame_size(FrameFormat::YUYV, 4, 2), None);
    }
}
