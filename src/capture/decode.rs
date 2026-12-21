//! 帧解码：统一输出 BGRA8，供 GPU 预览纹理、vision 预处理与录像共享。
//!
//! 每帧像素会放进 `Arc<Vec<u8>>`，可能同时被预览、识别和录像线程持有，因此
//! 各解码函数每帧独立分配输出 `Vec<u8>`，不提供复用调用方缓冲的接口。
//!
//! MJPEG 由 zune-jpeg 直接解码为 BGRA（不再先解 RGBA 再整帧交换红蓝），
//! YUYV / NV12 使用 yuvutils-rs 的 SIMD 转换器直接输出 BGRA；
//! GRAY / RAWBGR / RAWRGB 也各有专用的 BGRA 展开路径，避免走 nokhwa 的
//! 通用 RGBA 解码再交换。

use anyhow::{Context as _, Result, anyhow, bail};
use yuvutils_rs::{
    YuvBiPlanarImage, YuvConversionMode, YuvPackedImage, YuvRange, YuvStandardMatrix,
    yuv_nv12_to_bgra as yuvutils_nv12_to_bgra, yuyv422_to_bgra as yuvutils_yuyv422_to_bgra,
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

/// 计算 BGRA 输出所需的字节数与行 stride，检查零尺寸并防止溢出。
fn bgra_geometry(width: u32, height: u32, format: &str) -> Result<(usize, usize)> {
    if width == 0 || height == 0 {
        bail!("{format} decode failed: bad resolution {width}x{height}");
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let bgra_len = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .with_context(|| format!("{format} frame size overflow"))?;
    let bgra_stride = width_usize
        .checked_mul(4)
        .with_context(|| format!("{format} output stride overflow"))?;
    Ok((bgra_len, bgra_stride))
}

/// 解码一段完整的 JPEG 数据到新的 BGRA8 缓冲。
///
/// 调用方应先用 [`mjpeg_payload`] 去掉设备填充。
pub fn decode_mjpeg(data: &[u8]) -> Result<DecodedFrame> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(std::io::Cursor::new(data), options);
    let pixels = decoder
        .decode()
        .map_err(|err| anyhow!("JPEG decode failed: {err}"))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| anyhow!("JPEG has no dimensions"))?;
    let width = u32::try_from(width).context("JPEG width overflow")?;
    let height = u32::try_from(height).context("JPEG height overflow")?;
    if width == 0 || height == 0 {
        bail!("JPEG decode failed: bad resolution {width}x{height}");
    }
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

/// 把 MJPEG payload 截断到当前 JPEG 主图的 EOI 标记，避免录像文件被尾部填充撑大。
///
/// Linux 上 vendor 补丁已让 nokhwa 按 V4L2 `bytesused` 截断当前帧，不再返回
/// 整个 mmap buffer 容量；这里保留 EOI 截断作为非 Linux 后端或旧版
/// nokhwa/驱动返回按设备 buffer 容量填充数据时的安全兜底。
///
/// 不能简单找第一个 `FF D9`：EXIF 缩略图等 APP 段内部也包含 EOI；也不能从尾部
/// 反向找，因为 V4L2 的 mmap buffer 会复用，`bytesused` 之后可能残留上一帧的
/// EOI。这里按 JPEG marker 结构跳过段载荷，扫描主图熵编码数据直到真正的 EOI。
pub fn mjpeg_payload(data: &[u8]) -> &[u8] {
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return data;
    }
    let mut index = 2;
    loop {
        while index < data.len() && data[index] != 0xFF {
            index += 1;
        }
        while index + 1 < data.len() && data[index + 1] == 0xFF {
            index += 1;
        }
        if index + 1 >= data.len() {
            return data;
        }
        let marker = data[index + 1];
        index += 2;
        match marker {
            // EOI 才是当前帧的结尾。
            0xD9 => return &data[..index],
            // SOI、TEM、RSTn 没有长度字段。
            0xD8 | 0x01 | 0xD0..=0xD7 => {}
            0xDA => {
                let Some(segment_end) = jpeg_segment_end(data, index) else {
                    return data;
                };
                index = segment_end;
                loop {
                    if index + 1 >= data.len() {
                        return data;
                    }
                    if data[index] != 0xFF {
                        index += 1;
                        continue;
                    }
                    match data[index + 1] {
                        // 字节填充与重启标记属于熵编码数据，不是图像结束。
                        0x00 | 0xD0..=0xD7 => index += 2,
                        0xFF => index += 1,
                        0xD9 => return &data[..index + 2],
                        // 下一个 marker（如渐进式 JPEG 的后续 SOS）：交回外层解析。
                        _ => break,
                    }
                }
            }
            _ => {
                let Some(segment_end) = jpeg_segment_end(data, index) else {
                    return data;
                };
                index = segment_end;
            }
        }
    }
}

fn jpeg_segment_end(data: &[u8], after_marker: usize) -> Option<usize> {
    let length =
        u16::from_be_bytes([*data.get(after_marker)?, *data.get(after_marker + 1)?]) as usize;
    if length < 2 {
        return None;
    }
    let end = after_marker.checked_add(length)?;
    (end <= data.len()).then_some(end)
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

    let (bgra_len, bgra_stride) = bgra_geometry(width, height, "YUYV")?;
    let mut pixels = vec![0; bgra_len];
    let source = YuvPackedImage {
        yuy: &data[..needed],
        yuy_stride: stride as u32,
        width,
        height,
    };
    yuvutils_yuyv422_to_bgra(
        &source,
        &mut pixels,
        bgra_stride as u32,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
    )
    .map_err(|err| anyhow!("YUYV decode failed: {err}"))?;
    Ok(DecodedFrame {
        width,
        height,
        pixels,
    })
}

/// NV12 4:2:0 双平面 → BGRA8，使用 yuvutils-rs 的 SIMD 实现。
pub fn decode_nv12(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    if width == 0 || height == 0 {
        bail!("NV12 decode failed: bad resolution {width}x{height}");
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        bail!("NV12 decode failed: odd resolution {width}x{height}");
    }

    let width_usize = width as usize;
    let height_usize = height as usize;
    let y_len = width_usize
        .checked_mul(height_usize)
        .context("NV12 frame size overflow")?;
    let uv_len = y_len / 2;
    let needed = y_len
        .checked_add(uv_len)
        .context("NV12 frame size overflow")?;
    if data.len() < needed {
        bail!(
            "NV12 buffer too small: got {}, expected {needed}",
            data.len()
        );
    }

    let (bgra_len, bgra_stride) = bgra_geometry(width, height, "NV12")?;
    let mut pixels = vec![0; bgra_len];
    let source = YuvBiPlanarImage {
        y_plane: &data[..y_len],
        y_stride: width,
        uv_plane: &data[y_len..needed],
        uv_stride: width,
        width,
        height,
    };
    // nokhwa 的 NV12 转换同样使用 limited range + BT.601 系数。
    yuvutils_nv12_to_bgra(
        &source,
        &mut pixels,
        bgra_stride as u32,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
        YuvConversionMode::Balanced,
    )
    .map_err(|err| anyhow!("NV12 decode failed: {err}"))?;
    Ok(DecodedFrame {
        width,
        height,
        pixels,
    })
}

/// GRAY8 → BGRA8（灰度扩展到 B/G/R，alpha 固定 255）。
pub fn decode_gray(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    let gray_len = (width as usize)
        .checked_mul(height as usize)
        .context("GRAY frame size overflow")?;
    if data.len() < gray_len {
        bail!(
            "GRAY buffer too small: got {}, expected {gray_len}",
            data.len()
        );
    }
    let (bgra_len, _) = bgra_geometry(width, height, "GRAY")?;
    let mut pixels = vec![0; bgra_len];
    for (dst, &gray) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&data[..gray_len])
    {
        dst[0] = gray;
        dst[1] = gray;
        dst[2] = gray;
        dst[3] = 255;
    }
    Ok(DecodedFrame {
        width,
        height,
        pixels,
    })
}

/// 24 位紧凑三通道格式 → BGRA8 的公共实现。
fn decode_raw(
    data: &[u8],
    width: u32,
    height: u32,
    format: &str,
    write_pixel: impl Fn(&[u8], &mut [u8]),
) -> Result<DecodedFrame> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .context("raw frame size overflow")?;
    let needed = pixel_count
        .checked_mul(3)
        .with_context(|| format!("{format} frame size overflow"))?;
    if data.len() < needed {
        bail!(
            "{format} buffer too small: got {}, expected {needed}",
            data.len()
        );
    }
    let (bgra_len, _) = bgra_geometry(width, height, format)?;
    let mut pixels = vec![0; bgra_len];
    for (dst, src) in pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(data[..needed].as_chunks::<3>().0)
    {
        write_pixel(src, dst);
        dst[3] = 255;
    }
    Ok(DecodedFrame {
        width,
        height,
        pixels,
    })
}

/// RAWBGR（内存顺序 B,G,R）→ BGRA8，直接拷贝并补满 alpha。
pub fn decode_raw_bgr(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    decode_raw(data, width, height, "RAWBGR", |src, dst| {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
    })
}

/// RAWRGB（内存顺序 R,G,B）→ BGRA8，交换红蓝并补满 alpha。
pub fn decode_raw_rgb(data: &[u8], width: u32, height: u32) -> Result<DecodedFrame> {
    decode_raw(data, width, height, "RAWRGB", |src, dst| {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::swap_red_blue;
    use yuvutils_rs::yuyv422_to_rgba;

    const RED_JPEG: &[u8] = include_bytes!("../../tests/fixtures/red_16x16.jpg");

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
        // 非 Linux/旧后端可能在 buffer 尾部留下填充；解码前会截断到第一个 EOI。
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
    fn keeps_the_main_image_when_an_app_segment_contains_an_eoi() {
        // SOI + APP1（载荷里含缩略图结尾 FF D9）+ SOS + 熵数据 + 主图 EOI + 尾部填充。
        let data = [
            0xFF, 0xD8, // SOI
            0xFF, 0xE1, 0x00, 0x08, 0xFF, 0xD9, 0x00, 0x00, 0x00, 0x00, // APP1 len=8
            0xFF, 0xDA, 0x00, 0x04, 0x01, 0x02, // SOS len=4
            0x11, 0xFF, 0x00, 0x22, // 熵数据（含字节填充 FF 00）
            0xFF, 0xD9, // 主图 EOI
            0xAA, 0xBB, // 尾部填充
        ];
        assert_eq!(mjpeg_payload(&data), &data[..data.len() - 2]);
    }

    #[test]
    fn decodes_mjpeg_directly_to_bgra() {
        let frame = decode_mjpeg(RED_JPEG).unwrap();
        assert_eq!((frame.width, frame.height), (16, 16));
        assert_eq!(frame.pixels.len(), 16 * 16 * 4);
        for pixel in frame.pixels.as_chunks::<4>().0 {
            let (b, g, r, a) = (pixel[0], pixel[1], pixel[2], pixel[3]);
            assert!(r > 200, "expected red in BGRA position 2: {pixel:?}");
            assert!(g < 80 && b < 80, "expected low green/blue: {pixel:?}");
            assert_eq!(a, 255);
        }
    }

    #[test]
    fn corrupt_mjpeg_is_an_error() {
        let bad = [
            0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06, 0x05, 0x08,
            0x07, 0x07, 0x06, 0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00,
        ];
        assert!(decode_mjpeg(&bad).is_err());
    }

    #[test]
    fn all_decoders_reject_zero_dimensions() {
        let data = [0_u8; 64];
        for (label, decode) in [
            (
                "YUYV",
                decode_yuyv as fn(&[u8], u32, u32) -> Result<DecodedFrame>,
            ),
            ("NV12", decode_nv12),
            ("GRAY", decode_gray),
            ("RAWRGB", decode_raw_rgb),
            ("RAWBGR", decode_raw_bgr),
        ] {
            for (width, height) in [(0, 2), (2, 0), (0, 0)] {
                let error =
                    decode(&data, width, height).expect_err("zero dimensions must be rejected");
                assert!(
                    error.to_string().contains("bad resolution"),
                    "{label} {width}x{height}: {error}"
                );
            }
        }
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

    #[test]
    fn nv12_outputs_bgra_channel_order_and_opaque_alpha() {
        // 2x2 纯红：Y plane 四个 81，UV plane 一个 [90, 240]。
        let data = [81, 81, 81, 81, 90, 240];
        let frame = decode_nv12(&data, 2, 2).unwrap();
        assert_eq!(frame.pixels.len(), 2 * 2 * 4);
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
    fn nv12_bgra_matches_rgba_then_swap() {
        let data = [81, 81, 145, 145, 90, 240];
        let bgra = decode_nv12(&data, 2, 2).unwrap();

        let source = YuvBiPlanarImage {
            y_plane: &data[..4],
            y_stride: 2,
            uv_plane: &data[4..6],
            uv_stride: 2,
            width: 2,
            height: 2,
        };
        let mut rgba = vec![0u8; 2 * 2 * 4];
        yuvutils_rs::yuv_nv12_to_rgba(
            &source,
            &mut rgba,
            8,
            YuvRange::Limited,
            YuvStandardMatrix::Bt601,
            YuvConversionMode::Balanced,
        )
        .unwrap();
        swap_red_blue(&mut rgba);

        assert_eq!(bgra.pixels, rgba);
    }

    #[test]
    fn nv12_validates_size_and_dimensions() {
        let error = decode_nv12(&[0; 5], 2, 2).unwrap_err();
        assert!(error.to_string().contains("too small"));
        let error = decode_nv12(&[0; 12], 3, 2).unwrap_err();
        assert!(error.to_string().contains("odd resolution"));
    }

    #[test]
    fn gray_expands_to_bgra_with_opaque_alpha() {
        let frame = decode_gray(&[10, 128, 255, 0], 2, 2).unwrap();
        assert_eq!(
            frame.pixels,
            [
                10, 10, 10, 255, 128, 128, 128, 255, 255, 255, 255, 255, 0, 0, 0, 255,
            ]
        );
        assert!(decode_gray(&[0; 3], 2, 2).is_err());
    }

    #[test]
    fn raw_bgr_copies_channels_and_sets_alpha() {
        let frame = decode_raw_bgr(&[1, 2, 3, 4, 5, 6], 2, 1).unwrap();
        assert_eq!(frame.pixels, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(decode_raw_bgr(&[0; 5], 2, 1).is_err());
    }

    #[test]
    fn raw_rgb_swaps_to_bgra_and_sets_alpha() {
        let frame = decode_raw_rgb(&[10, 20, 30, 40, 50, 60], 2, 1).unwrap();
        assert_eq!(frame.pixels, [30, 20, 10, 255, 60, 50, 40, 255]);
        assert!(decode_raw_rgb(&[0; 5], 2, 1).is_err());
    }

    #[test]
    fn raw_bgr_matches_nokhwa_conversion() {
        use nokhwa::Buffer;
        use nokhwa::pixel_format::RgbAFormat;
        use nokhwa::utils::{FrameFormat, Resolution};

        let data = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        for (format, decoded) in [
            (FrameFormat::RAWBGR, decode_raw_bgr(&data, 2, 2).unwrap()),
            (FrameFormat::RAWRGB, decode_raw_rgb(&data, 2, 2).unwrap()),
        ] {
            let image = Buffer::new(Resolution::new(2, 2), &data, format)
                .decode_image::<RgbAFormat>()
                .unwrap();
            let (width, height) = image.dimensions();
            let mut expected = image.into_raw();
            swap_red_blue(&mut expected);
            assert_eq!((decoded.width, decoded.height), (width, height));
            assert_eq!(decoded.pixels, expected);
        }
    }
}
