//! 像素格式解码：把驱动返回的原始 buffer 转成 RGBA8。

use anyhow::{Context as _, Result, anyhow, bail};
use yuvutils_rs::{
    YuvPackedImage, YuvRange, YuvStandardMatrix, yuyv422_to_rgba as yuvutils_yuyv422_to_rgba,
};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use super::PixelFormat;

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// 按协商好的像素格式解码一帧。
///
/// `stride` 只对未压缩格式有意义，单位是字节/行。
pub fn decode(
    data: &[u8],
    format: PixelFormat,
    width: u32,
    height: u32,
    stride: u32,
) -> Result<DecodedFrame> {
    match format {
        PixelFormat::Mjpeg => decode_mjpeg(data),
        PixelFormat::Yuyv => {
            let pixels = yuyv_to_rgba(data, width, height, stride)?;
            Ok(DecodedFrame {
                width,
                height,
                pixels,
            })
        }
    }
}

fn decode_mjpeg(data: &[u8]) -> Result<DecodedFrame> {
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

/// YUYV 4:2:2 -> RGBA8，使用 yuvutils-rs 的 SIMD 实现。
fn yuyv_to_rgba(data: &[u8], width: u32, height: u32, stride: u32) -> Result<Vec<u8>> {
    let width_usize = width as usize;
    let height_usize = height as usize;
    let stride = if stride == 0 {
        width_usize * 2
    } else {
        stride as usize
    };

    if stride < width_usize * 2 {
        bail!("invalid YUYV stride: {stride} < {}", width_usize * 2);
    }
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

    Ok(rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_truncated_yuyv_buffer() {
        let error = yuyv_to_rgba(&[0; 6], 2, 2, 4).unwrap_err();
        assert!(error.to_string().contains("too small"));
    }

    #[test]
    fn produces_rgba_with_opaque_alpha() {
        let pixels = yuyv_to_rgba(&[0; 8], 2, 1, 4).unwrap();
        assert_eq!(pixels.len(), 2 * 4);
        assert_eq!(&pixels[3..4], &[255]);
        assert_eq!(&pixels[7..8], &[255]);
    }
}
