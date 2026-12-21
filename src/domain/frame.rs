//! 已解码的一帧画面。

use std::sync::Arc;

/// 一帧已解码为 BGRA8 的画面。
///
/// 采集解码器统一直接输出 BGRA8，供 GPU 预览纹理、vision 灰度化和录像共享；
/// `from_rgba` 仅保留给测试或外部 RGBA 输入，截图导出 PNG 时再交换回 RGBA。
///
/// 检测结果不属于画面本身（分析是异步的，结果可能来自更早的一帧），
/// 因此由 `CameraSnapshot` 单独携带，不放进 `Frame`。
///
/// 像素缓冲放在 `Arc` 里：采集线程发布预览、提交视觉分析、Webhook 排队共享
/// 同一份只读像素，`Clone` 只复制句柄。帧构造完成后不再修改像素，因此不需要
/// `Arc::make_mut` 之类的写时复制；刻意不实现 `PartialEq`（比较整帧成本很高）。
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// 紧凑排列的 BGRA8 像素，长度为 `width * height * 4`。
    pub pixels: Arc<Vec<u8>>,
    /// 采集侧的平滑帧率。
    pub capture_fps: f32,
}

impl Frame {
    /// 从 RGBA8 像素构造帧，并转换成 GPUI 需要的 BGRA 字节序。
    pub fn from_rgba(width: u32, height: u32, mut pixels: Vec<u8>, capture_fps: f32) -> Self {
        swap_red_blue(&mut pixels);
        Self::from_bgra(width, height, pixels, capture_fps)
    }

    /// 从已经是 BGRA8 的像素构造帧（例如 YUYV 的 SIMD 转换器直接输出 BGRA）。
    pub fn from_bgra(width: u32, height: u32, pixels: Vec<u8>, capture_fps: f32) -> Self {
        Self::from_bgra_arc(width, height, Arc::new(pixels), capture_fps)
    }

    /// 从共享的 BGRA8 缓冲构造帧，不复制像素。
    pub fn from_bgra_arc(width: u32, height: u32, pixels: Arc<Vec<u8>>, capture_fps: f32) -> Self {
        debug_assert_eq!(Self::expected_pixel_len(width, height), Some(pixels.len()));
        Self {
            width,
            height,
            pixels,
            capture_fps,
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
        let frame = Frame {
            width: 2,
            height: 2,
            pixels: Arc::new(vec![0; 16]),
            capture_fps: 30.0,
        };
        assert!(frame.has_valid_pixels());

        let invalid = Frame {
            width: 2,
            height: 2,
            pixels: Arc::new(vec![0; 15]),
            capture_fps: 30.0,
        };
        assert!(!invalid.has_valid_pixels());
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
        assert_eq!(frame.pixels.as_slice(), &[0, 0, 255, 255]);
        assert!(frame.has_valid_pixels());
    }

    #[test]
    fn bgra_frames_are_kept_as_is() {
        let frame = Frame::from_bgra(1, 1, vec![0, 0, 255, 255], 30.0);
        assert_eq!(frame.pixels.as_slice(), &[0, 0, 255, 255]);
        assert!(frame.has_valid_pixels());
    }

    #[test]
    fn cloning_a_frame_shares_the_pixel_buffer() {
        let frame = Frame::from_bgra(1, 1, vec![0, 0, 255, 255], 30.0);
        let cloned = frame.clone();
        assert!(Arc::ptr_eq(&frame.pixels, &cloned.pixels));
    }
}
