//! 帧解码：统一输出 GPUI `RenderImage` 需要的 BGRA8。
//!
//! zune-jpeg 的 SIMD 路径只覆盖 RGBA，所以 MJPEG 先解成 RGBA，再在解码边界
//! 做一次字宽红蓝交换。YUYV 的 SIMD 转换器本身支持 BGRA 输出，不需要交换。

use anyhow::{Context as _, Result, anyhow, bail};
use yuvutils_rs::{
    YuvPackedImage, YuvRange, YuvStandardMatrix, yuyv422_to_bgra as yuvutils_yuyv422_to_bgra,
};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::domain::frame::swap_red_blue;

#[derive(Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// 解码一段完整的 JPEG 数据（调用方应先用 [`mjpeg_payload`] 去掉设备填充）。
pub fn decode_mjpeg(data: &[u8]) -> Result<DecodedFrame> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(std::io::Cursor::new(data), options);
    let mut pixels = decoder
        .decode()
        .map_err(|err| anyhow!("JPEG decode failed: {err}"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| anyhow!("JPEG has no dimensions"))?;

    let width = u32::try_from(width).context("JPEG width overflow")?;
    let height = u32::try_from(height).context("JPEG height overflow")?;
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("JPEG frame size overflow")?;
    if pixels.len() != expected {
        bail!(
            "unexpected JPEG buffer size: got {}, expected {expected}",
            pixels.len()
        );
    }

    swap_red_blue(&mut pixels);
    Ok(DecodedFrame {
        width,
        height,
        pixels,
    })
}

/// 判断一帧 MJPEG 是否「没有图像内容」。
///
/// 实测（MacroSilicon MS2109 HDMI 采集卡）：1080p@60 只能真正输出 30fps，
/// 其余时间发送 `FF D8 FF D9`（只有 SOI/EOI、没有图像数据）；把帧率降到
/// 30fps 后所有帧都完整。这是设备固件行为，与 USB 带宽无关。
///
/// 没有输入信号时，不同后端可能给出空缓冲、只写了一半的 SOI、或者只有
/// 文件头但没有 SOS（`FF DA`）段的 JPEG。这些都应当视为“没有画面”，而不是
/// 坏帧：否则无信号会被误判成设备故障并停流。只有带 SOS 段、但熵数据损坏
/// 的帧才算解码失败。
pub fn is_empty_mjpeg(data: &[u8]) -> bool {
    const SOS: [u8; 2] = [0xFF, 0xDA];
    data.len() < 16 || !data.windows(2).any(|window| window == SOS)
}

/// nokhwa 的 Linux MJPEG buffer 可能按设备 buffer 容量返回（例如固定 1 MiB），
/// 这里截断到 JPEG 的第一个 EOI 标记，避免录像文件被尾部填充撑大。
///
/// 不能从尾部找最后一个 EOI：V4L2 的 mmap buffer 会复用，`bytesused` 之后
/// 可能残留上一帧的数据（其中也含 `FF D9`），反向查找会越过当前帧的真正结尾。
/// 代价是带 EXIF 缩略图的 MJPEG 会在缩略图 EOI 处截断；UVC 帧通常不带缩略图。
pub fn mjpeg_payload(data: &[u8]) -> &[u8] {
    data.windows(2)
        .position(|window| window == [0xFF, 0xD9])
        .map_or(data, |end| &data[..end + 2])
}

/// YUYV 4:2:2 → BGRA8，使用 yuvutils-rs 的 SIMD 实现。
pub fn decode_yuyv(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let stride = width_usize.checked_mul(2).context("YUYV stride overflow")?;
    let needed = stride
        .checked_mul(height_usize)
        .context("YUYV buffer size overflow")?;
    if data.len() < needed {
        bail!(
            "YUYV buffer too small: got {}, expected {needed}",
            data.len()
        );
    }

    let bgra_len = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .context("YUYV frame size overflow")?;
    let bgra_stride = width_usize
        .checked_mul(4)
        .context("YUYV output stride overflow")?;
    let mut bgra = vec![0u8; bgra_len];
    let source = YuvPackedImage {
        yuy: &data[..needed],
        yuy_stride: stride as u32,
        width,
        height,
    };
    yuvutils_yuyv422_to_bgra(
        &source,
        &mut bgra,
        bgra_stride as u32,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
    )
    .map_err(|err| anyhow!("YUYV decode failed: {err}"))?;

    Ok(DecodedFrame {
        width,
        height,
        pixels: bgra,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::swap_red_blue;
    use yuvutils_rs::yuyv422_to_rgba;

    #[test]
    fn recognizes_empty_uvc_mjpeg_frames() {
        // MS2109 在 1080p@60 下隔帧发送的空帧。
        assert!(is_empty_mjpeg(&[0xFF, 0xD8, 0xFF, 0xD9]));
        // 无信号时不同后端可能给出零字节、截断的 SOI，或没有 SOS 的头。
        assert!(is_empty_mjpeg(&[]));
        assert!(is_empty_mjpeg(&[0xFF]));
        assert!(is_empty_mjpeg(&[0xFF, 0xD8]));
        assert!(is_empty_mjpeg(&[0xFF, 0xD8, 0xFF, 0xD9, 0x00]));
        assert!(is_empty_mjpeg(&[0xFF, 0xD8, 0xFF, 0xDB, 0x00]));
        // 带 SOS 段但熵数据损坏的帧仍算解码失败。
        assert!(!is_empty_mjpeg(&[
            0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
            0x07, 0x07, 0x06, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        ]));
    }

    #[test]
    fn recognizes_padded_placeholder_after_trimming() {
        // 设备 buffer 尾部可能有填充；解码前会截断到第一个 EOI。
        let padded = [0xFF, 0xD8, 0xFF, 0xD9, 0x00, 0x00, 0x00];
        assert!(is_empty_mjpeg(mjpeg_payload(&padded)));
    }

    #[test]
    fn trims_mjpeg_padding() {
        let data = [0xFF, 0xD8, 1, 2, 0xFF, 0xD9, 0, 0, 0];
        assert_eq!(mjpeg_payload(&data), &data[..6]);
    }

    #[test]
    fn keeps_the_first_eoi_for_reused_uvc_buffers() {
        // 尾部可能残留上一帧的数据；必须停在当前帧的第一个 EOI。
        let data = [0xFF, 0xD8, 0xFF, 0xD9, 1, 2, 0xFF, 0xD9, 0, 0];
        assert_eq!(mjpeg_payload(&data), &data[..4]);
    }

    #[test]
    fn rejects_truncated_yuyv_buffer() {
        let error = decode_yuyv(&[0; 6], 2, 2).unwrap_err();
        assert!(error.to_string().contains("too small"));
    }

    #[test]
    fn produces_bgra_with_opaque_alpha() {
        let frame = decode_yuyv(&[0; 8], 2, 1).unwrap();
        assert_eq!(frame.pixels.len(), 2 * 4);
        assert_eq!(&frame.pixels[3..4], &[255]);
        assert_eq!(&frame.pixels[7..8], &[255]);
    }

    #[test]
    fn yuyv_outputs_bgra_channel_order() {
        // BT.601 limited range 下接近纯红：Y=81 U=90 V=240。
        let frame = decode_yuyv(&[81, 90, 81, 240], 2, 1).unwrap();
        for pixel in frame.pixels.as_chunks::<4>().0 {
            let (b, g, r, a) = (pixel[0], pixel[1], pixel[2], pixel[3]);
            assert!(
                r > 180,
                "expected red channel in BGRA position 2: {pixel:?}"
            );
            assert!(g < 80 && b < 80, "expected low green/blue: {pixel:?}");
            assert_eq!(a, 255);
        }
    }

    #[test]
    fn yuyv_bgra_matches_rgba_then_swap() {
        let data = [81, 90, 81, 240, 145, 54, 145, 34];
        let bgra = decode_yuyv(&data, 2, 2).unwrap();

        let source = YuvPackedImage {
            yuy: &data,
            yuy_stride: 4,
            width: 2,
            height: 2,
        };
        let mut rgba = vec![0u8; 2 * 2 * 4];
        yuyv422_to_rgba(
            &source,
            &mut rgba,
            8,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
        )
        .unwrap();
        swap_red_blue(&mut rgba);

        assert_eq!(bgra.pixels, rgba);
    }
}
