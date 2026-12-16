//! 帧解码：MJPEG → RGBA8，YUYV → BGRA8。
//!
//! zune-jpeg 的 SIMD 路径只覆盖 RGBA，所以 MJPEG 先解成 RGBA，再由采集线程
//! 统一转换为 GPUI `RenderImage` 需要的 BGRA。YUYV 的 SIMD 转换器本身支持
//! BGRA 输出，直接一步到位，省掉整帧红蓝交换。

use anyhow::{Context as _, Result, anyhow, bail};
use yuvutils_rs::{
    YuvPackedImage, YuvRange, YuvStandardMatrix, yuyv422_to_bgra as yuvutils_yuyv422_to_bgra,
};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

#[derive(Debug)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// `pixels` 是否已经是 GPUI 需要的 BGRA；否则是 RGBA，发布前需要交换。
    pub is_bgra: bool,
}

/// 解码一段完整的 JPEG 数据（调用方应先用 [`mjpeg_payload`] 去掉设备填充）。
pub fn decode_mjpeg(data: &[u8]) -> Result<DecodedFrame> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = JpegDecoder::new_with_options(std::io::Cursor::new(data), options);
    let pixels = decoder
        .decode()
        .map_err(|err| anyhow!("JPEG decode failed: {err}"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| anyhow!("JPEG has no dimensions"))?;

    let width = u32::try_from(width).context("JPEG width overflow")?;
    let height = u32::try_from(height).context("JPEG height overflow")?;
    let expected = width as usize * height as usize * 4;
    if pixels.len() != expected {
        bail!(
            "unexpected JPEG buffer size: got {}, expected {expected}",
            pixels.len()
        );
    }

    Ok(DecodedFrame {
        width,
        height,
        pixels,
        is_bgra: false,
    })
}

/// nokhwa 的 Linux MJPEG buffer 可能按设备 buffer 容量返回（例如固定 1 MiB），
/// 这里截断到 JPEG 的 EOI 标记，避免录像文件被尾部填充撑大。
///
/// 必须从尾部找最后一个 EOI：JPEG 的 EXIF 缩略图本身也以 `FF D9` 结尾，
/// 从头找会把数据截断在缩略图上。
pub fn mjpeg_payload(data: &[u8]) -> &[u8] {
    data.windows(2)
        .rposition(|window| window == [0xFF, 0xD9])
        .map_or(data, |end| &data[..end + 2])
}

/// YUYV 4:2:2 → BGRA8，使用 yuvutils-rs 的 SIMD 实现。
pub fn decode_yuyv(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let stride = width_usize * 2;
    let needed = stride
        .checked_mul(height_usize)
        .context("YUYV buffer size overflow")?;
    if data.len() < needed {
        bail!(
            "YUYV buffer too small: got {}, expected {needed}",
            data.len()
        );
    }

    let mut bgra = vec![0u8; width_usize * height_usize * 4];
    let source = YuvPackedImage {
        yuy: &data[..needed],
        yuy_stride: stride as u32,
        width,
        height,
    };
    yuvutils_yuyv422_to_bgra(
        &source,
        &mut bgra,
        (width_usize * 4) as u32,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
    )
    .map_err(|err| anyhow!("YUYV decode failed: {err}"))?;

    Ok(DecodedFrame {
        width,
        height,
        pixels: bgra,
        is_bgra: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_mjpeg_padding() {
        let data = [0xFF, 0xD8, 1, 2, 0xFF, 0xD9, 0, 0, 0];
        assert_eq!(mjpeg_payload(&data), &data[..6]);
    }

    #[test]
    fn keeps_data_after_an_embedded_eoi_marker() {
        // 前一个 FF D9 可能来自 EXIF 缩略图；只有最后一个才是整张 JPEG 的结尾。
        let data = [0xFF, 0xD8, 0xFF, 0xD9, 1, 2, 0xFF, 0xD9, 0, 0];
        assert_eq!(mjpeg_payload(&data), &data[..8]);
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
        assert!(frame.is_bgra);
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
}
