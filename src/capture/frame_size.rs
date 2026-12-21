//! 原始帧的期望字节数。
//!
//! 定长像素格式按宽高计算期望字节数；Linux 上 vendor 补丁已按 V4L2
//! `bytesused` 截断，其他后端可能返回按设备 buffer 容量填充的数据，解码前
//! 需要知道实际有效长度，避免把尾部 padding 当成像素。

use nokhwa::utils::FrameFormat;

pub(crate) fn expected_frame_size(format: FrameFormat, width: u32, height: u32) -> Option<usize> {
    let pixels = (width as usize).checked_mul(height as usize)?;
    match format {
        FrameFormat::NV12 => pixels.checked_mul(3).map(|value| value / 2),
        FrameFormat::YUYV => pixels.checked_mul(2),
        FrameFormat::GRAY => Some(pixels),
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => pixels.checked_mul(3),
        FrameFormat::MJPEG => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_known_packed_sizes() {
        assert_eq!(expected_frame_size(FrameFormat::GRAY, 4, 2), Some(8));
        assert_eq!(expected_frame_size(FrameFormat::YUYV, 4, 2), Some(16));
        assert_eq!(expected_frame_size(FrameFormat::NV12, 4, 2), Some(12));
        assert_eq!(expected_frame_size(FrameFormat::RAWRGB, 4, 2), Some(24));
        assert_eq!(expected_frame_size(FrameFormat::RAWBGR, 4, 2), Some(24));
    }

    #[test]
    fn variable_length_format_has_no_expected_size() {
        assert_eq!(expected_frame_size(FrameFormat::MJPEG, 4, 2), None);
    }
}
