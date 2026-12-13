//! 帧解码：MJPEG / YUYV → RGBA8。
//!
//! 解码器原生输出 RGBA（zune-jpeg 的 SIMD 路径只覆盖 RGBA）；采集线程在发布前
//! 统一转换为 GPUI `RenderImage` 需要的 BGRA，避免在 UI 线程逐帧转码。

use anyhow::{Context as _, Result, anyhow, bail};
use yuvutils_rs::{
    YuvPackedImage, YuvRange, YuvStandardMatrix, yuyv422_to_rgba as yuvutils_yuyv422_to_rgba,
};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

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
    })
}

/// nokhwa 的 Linux MJPEG buffer 可能按设备 buffer 容量返回（例如固定 1 MiB），
/// 这里截断到 JPEG 的 EOI 标记，避免录像文件被尾部填充撑大。
pub fn mjpeg_payload(data: &[u8]) -> &[u8] {
    data.windows(2)
        .position(|window| window == [0xFF, 0xD9])
        .map_or(data, |end| &data[..end + 2])
}

/// YUYV 4:2:2 → RGBA8，使用 yuvutils-rs 的 SIMD 实现。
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

    let mut rgba = vec![0u8; width_usize * height_usize * 4];
    let source = YuvPackedImage {
        yuy: &data[..needed],
        yuy_stride: stride as u32,
        width,
        height,
    };
    yuvutils_yuyv422_to_rgba(
        &source,
        &mut rgba,
        (width_usize * 4) as u32,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
    )
    .map_err(|err| anyhow!("YUYV decode failed: {err}"))?;

    Ok(DecodedFrame {
        width,
        height,
        pixels: rgba,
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
    fn rejects_truncated_yuyv_buffer() {
        let error = decode_yuyv(&[0; 6], 2, 2).unwrap_err();
        assert!(error.to_string().contains("too small"));
    }

    #[test]
    fn produces_rgba_with_opaque_alpha() {
        let frame = decode_yuyv(&[0; 8], 2, 1).unwrap();
        assert_eq!(frame.pixels.len(), 2 * 4);
        assert_eq!(&frame.pixels[3..4], &[255]);
        assert_eq!(&frame.pixels[7..8], &[255]);
    }
}
