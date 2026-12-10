//! 条形码/二维码检测（zxing-cpp）。
//!
//! 使用上游四角定位，再拟合成真正的旋转矩形，并在一维码上扩展高度：
//! - 解码成功时返回文本 + 旋转矩形；
//! - `return_errors(true)` 时，上游也会返回“检测到但解码失败”的位置，
//!   这样低清晰度画面仍然可以画出绿色 ROI。

use zxingcpp::{BarcodeFormat, ImageFormat, ImageView, PointI, read};

use super::prepare::Prepared;
use crate::domain::detection::{Detection, DetectionKind, NormalizedPoint, NormalizedQuad};

/// 返回画面中的所有候选框；失败时返回空列表。
pub(super) fn decode(prepared: &Prepared) -> Vec<Detection> {
    let width = prepared.width();
    let height = prepared.height();
    let Ok(view) = ImageView::from_slice(
        prepared.luma(),
        width as i32,
        height as i32,
        ImageFormat::Lum,
    ) else {
        return Vec::new();
    };

    let reader = read()
        .formats([
            BarcodeFormat::Code128,
            BarcodeFormat::Code39,
            BarcodeFormat::Code93,
            BarcodeFormat::EAN13,
            BarcodeFormat::EAN8,
            BarcodeFormat::UPCA,
            BarcodeFormat::UPCE,
            BarcodeFormat::ITF,
            BarcodeFormat::Codabar,
            BarcodeFormat::QRCode,
        ])
        .try_harder(true)
        .try_rotate(true)
        .try_invert(true)
        .try_downscale(true)
        .try_denoise(true)
        .return_errors(true)
        .max_number_of_symbols(4);

    let Ok(barcodes) = reader.from(&view) else {
        return Vec::new();
    };

    barcodes
        .into_iter()
        .filter_map(|barcode| {
            let position = barcode.position();
            let quad = NormalizedQuad::from_corners(
                normalize_point(position.top_left, width, height),
                normalize_point(position.top_right, width, height),
                normalize_point(position.bottom_right, width, height),
                normalize_point(position.bottom_left, width, height),
            )?;
            let quad = if is_qr(barcode.format()) {
                quad
            } else {
                super::refine::expand_to_barcode_height(prepared, quad).unwrap_or(quad)
            };

            let payload = barcode
                .is_valid()
                .then(|| barcode.text())
                .filter(|text| !text.trim().is_empty());
            let kind = if payload.is_some() {
                if is_qr(barcode.format()) {
                    DetectionKind::QrCode
                } else {
                    DetectionKind::Barcode
                }
            } else {
                DetectionKind::Roi
            };

            Some(Detection {
                rect: quad.bounding_rect(),
                quad: Some(quad),
                kind,
                payload,
            })
        })
        .collect()
}

fn normalize_point(point: PointI, width: u32, height: u32) -> NormalizedPoint {
    NormalizedPoint::unclamped(
        point.x as f32 / width as f32,
        point.y as f32 / height as f32,
    )
}

fn is_qr(format: BarcodeFormat) -> bool {
    matches!(
        format,
        BarcodeFormat::QRCode
            | BarcodeFormat::QRCodeModel1
            | BarcodeFormat::QRCodeModel2
            | BarcodeFormat::MicroQRCode
            | BarcodeFormat::RMQRCode
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_pixels_to_frame() {
        let point = normalize_point(PointI { x: 100, y: 50 }, 400, 200);
        assert!((point.x - 0.25).abs() < 1e-6);
        assert!((point.y - 0.25).abs() < 1e-6);
    }

    #[test]
    fn qr_formats_are_recognized() {
        assert!(is_qr(BarcodeFormat::QRCode));
        assert!(is_qr(BarcodeFormat::MicroQRCode));
        assert!(!is_qr(BarcodeFormat::Code128));
    }
}
