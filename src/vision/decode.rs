//! 条形码/二维码检测（zxing-cpp）。
//!
//! 使用上游四角定位，再拟合成真正的旋转矩形，并在一维码上扩展高度：
//! - 解码成功时返回文本 + 旋转矩形；
//! - `return_errors(true)` 时，上游也会返回“检测到但解码失败”的位置，
//!   这样低清晰度画面仍然可以画出绿色 ROI。

use zxingcpp::{BarcodeFormat, Binarizer, EanAddOnSymbol, ImageFormat, ImageView, PointI, read};

use super::prepare::Prepared;
use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, ScanFormat, ScanFormats,
};

/// 单帧最多返回的候选数。
///
/// `return_errors(true)` 时候选也会占名额，所以不能设得太小；
/// 多码画面、误检候选都需要留出余量。
const MAX_SYMBOLS: i32 = 8;

/// 返回画面中的所有候选框；失败时返回空列表。
///
/// 这是一个面向“多相机 demo”的高召回实现：先用默认的局部平均二值化器
/// 扫描；如果检测到候选但全部解码失败，再换全局直方图和固定阈值各试一次。
///
/// `exhaustive` 为 `true` 时，即使连候选都没有，也会把所有二值化器试一遍。
/// 工作线程会周期性触发这种深度扫描，兼顾日常帧率和极难场景的召回率。
pub(super) fn decode(
    prepared: &Prepared,
    formats: ScanFormats,
    exhaustive: bool,
) -> Vec<Detection> {
    let formats = formats_for(formats);
    if formats.is_empty() {
        return Vec::new();
    }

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

    let mut best = scan(prepared, &view, &formats, Binarizer::LocalAverage);
    if best.iter().any(|detection| detection.payload.is_some()) {
        return best;
    }

    // 一个候选都没有时，普通帧直接返回，避免每台相机在空场景下始终跑三遍；
    // 周期性深度扫描会继续尝试其他二值化器，照顾低对比度等极端场景。
    if best.is_empty() && !exhaustive {
        return best;
    }

    // 检测到候选却解不出内容：换其他二值化器再试，尽量把内容读出来。
    for binarizer in [Binarizer::GlobalHistogram, Binarizer::FixedThreshold] {
        let alternative = scan(prepared, &view, &formats, binarizer);
        if alternative
            .iter()
            .any(|detection| detection.payload.is_some())
        {
            return alternative;
        }
        if alternative.len() > best.len() {
            best = alternative;
        }
    }

    best
}

fn scan(
    prepared: &Prepared,
    view: &ImageView<'_>,
    formats: &[BarcodeFormat],
    binarizer: Binarizer,
) -> Vec<Detection> {
    let width = prepared.width();
    let height = prepared.height();
    let reader = read()
        .formats(formats)
        .binarizer(binarizer)
        .try_harder(true)
        .try_rotate(true)
        .try_invert(true)
        .try_downscale(true)
        .try_denoise(true)
        .ean_add_on_symbol(EanAddOnSymbol::Read)
        .return_errors(true)
        // demo 优先保证小/远一维码也能读出来；单行结果仍要通过码制校验。
        .min_line_count(1)
        .max_number_of_symbols(MAX_SYMBOLS);

    let Ok(barcodes) = reader.from(view) else {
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

/// 把选中的码制转换成 zxing-cpp 的格式列表。
fn formats_for(formats: ScanFormats) -> Vec<BarcodeFormat> {
    formats.iter().map(to_zxing).collect()
}

fn to_zxing(format: ScanFormat) -> BarcodeFormat {
    match format {
        ScanFormat::Code128 => BarcodeFormat::Code128,
        ScanFormat::Code39 => BarcodeFormat::Code39,
        ScanFormat::Code93 => BarcodeFormat::Code93,
        ScanFormat::Ean13 => BarcodeFormat::EAN13,
        ScanFormat::Ean8 => BarcodeFormat::EAN8,
        ScanFormat::UpcA => BarcodeFormat::UPCA,
        ScanFormat::UpcE => BarcodeFormat::UPCE,
        ScanFormat::Itf => BarcodeFormat::ITF,
        ScanFormat::Codabar => BarcodeFormat::Codabar,
        ScanFormat::QrCode => BarcodeFormat::QRCode,
    }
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

    #[test]
    fn scan_formats_map_to_matching_zxing_formats() {
        assert!(formats_for(ScanFormats::NONE).is_empty());
        assert_eq!(
            formats_for(ScanFormats::QR_ONLY),
            vec![BarcodeFormat::QRCode]
        );

        let barcode = formats_for(ScanFormats::BARCODES_ONLY);
        assert!(barcode.contains(&BarcodeFormat::Code128));
        assert!(!barcode.contains(&BarcodeFormat::QRCode));

        let all = formats_for(ScanFormats::ALL);
        assert!(all.contains(&BarcodeFormat::QRCode));
        assert!(all.contains(&BarcodeFormat::Code128));

        let mut ean = ScanFormats::NONE;
        ean.insert(ScanFormat::Ean13);
        assert_eq!(formats_for(ean), vec![BarcodeFormat::EAN13]);
    }
}
