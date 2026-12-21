//! 条形码/二维码检测（zxing-cpp）。
//!
//! 使用上游四角定位，再拟合成真正的旋转矩形，并在一维码上扩展高度：
//! - 解码成功时返回文本 + 旋转矩形；
//! - `return_errors(true)` 时，上游也会返回“检测到但解码失败”的位置，
//!   这样低清晰度画面仍然可以画出黄色候选 ROI。

use zxingcpp::{BarcodeFormat, Binarizer, EanAddOnSymbol, ImageFormat, ImageView, PointI, read};

use super::prepare::Prepared;
use crate::domain::detection::{
    Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
    ScanFormats,
};
use crate::util::debug_detections;

/// 单帧最多返回的候选数。
///
/// `return_errors(true)` 时候选也会占名额，所以不能设得太小；
/// 多码画面、误检候选都需要留出余量。
const MAX_SYMBOLS: i32 = 8;

/// 已解析的码制列表（固定大小数组，避免每次扫描分配 `Vec`）。
pub(super) struct Formats {
    items: [BarcodeFormat; ScanFormat::ALL.len()],
    len: usize,
}

impl Formats {
    pub(super) fn new(formats: ScanFormats) -> Self {
        let mut items = [BarcodeFormat::QRCode; ScanFormat::ALL.len()];
        let mut len = 0;
        for format in formats.iter() {
            items[len] = to_zxing(format);
            len += 1;
        }
        Self { items, len }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn as_slice(&self) -> &[BarcodeFormat] {
        &self.items[..self.len]
    }
}

/// zxing 扫描参数；快速路径与完整高召回路径共用同一套二值化/旋转/反色开关，
/// 只在 `try_harder`、`try_denoise` 和最大符号数上不同。
#[derive(Clone, Copy)]
struct ScanConfig {
    try_harder: bool,
    try_denoise: bool,
    max_number_of_symbols: i32,
}

/// 常规帧快速路径：单符号、浅难度，清晰码/1D 可快速命中。
const FAST_SCAN: ScanConfig = ScanConfig {
    try_harder: false,
    try_denoise: false,
    max_number_of_symbols: 1,
};

/// 难码/多码完整路径：保留多码、去噪和更强的扫描能力。
const FULL_SCAN: ScanConfig = ScanConfig {
    try_harder: true,
    try_denoise: true,
    max_number_of_symbols: MAX_SYMBOLS,
};

pub(super) fn has_valid_payload(detections: &[Detection]) -> bool {
    detections
        .iter()
        .any(|detection| detection.payload.is_some())
}

/// 快速扫描：只跑默认二值化器与浅难度配置，适合常规帧和清晰码。
pub(super) fn decode_fast(prepared: &Prepared, formats: &Formats) -> Vec<Detection> {
    if formats.is_empty() {
        return Vec::new();
    }
    let Some(view) = image_view(prepared) else {
        return Vec::new();
    };
    merge_detections(scan(
        prepared,
        &view,
        formats.as_slice(),
        Binarizer::LocalAverage,
        FAST_SCAN,
    ))
}

/// 完整高召回扫描。
///
/// `exhaustive == false`（常规完整扫描）：
/// 先扫描局部平均二值化器；有有效解码直接返回，连候选都没有也直接返回；
/// 只有检测到候选却全部解码失败时，才依次尝试全局直方图和固定阈值，
/// 遇到第一个有效解码即返回，否则保留候选更多的一组。
///
/// `exhaustive == true`（周期性深度扫描）：
/// 局部平均、全局直方图和固定阈值三个二值化器全部运行，并用
/// [`merge_detections`] 合并去重，保证只在替代二值化器下可见的码/候选也能保留。
pub(super) fn decode_full(
    prepared: &Prepared,
    formats: &Formats,
    exhaustive: bool,
) -> Vec<Detection> {
    if formats.is_empty() {
        return Vec::new();
    }
    let Some(view) = image_view(prepared) else {
        return Vec::new();
    };

    let mut scan_binarizer =
        |binarizer| scan(prepared, &view, formats.as_slice(), binarizer, FULL_SCAN);
    decode_full_with(exhaustive, &mut scan_binarizer)
}

/// [`decode_full`] 的二值化器调度与结果合并逻辑；把扫描器作为参数便于测试。
fn decode_full_with(
    exhaustive: bool,
    scan_binarizer: &mut impl FnMut(Binarizer) -> Vec<Detection>,
) -> Vec<Detection> {
    let best = scan_binarizer(Binarizer::LocalAverage);
    if exhaustive {
        let mut all = best;
        for binarizer in [Binarizer::GlobalHistogram, Binarizer::FixedThreshold] {
            all.extend(scan_binarizer(binarizer));
        }
        return merge_detections(all);
    }

    if has_valid_payload(&best) {
        return merge_detections(best);
    }

    // 一个候选都没有时，普通帧直接返回，避免每台相机在空场景下始终跑三遍；
    // 周期性深度扫描会继续尝试其他二值化器，照顾低对比度等极端场景。
    if best.is_empty() {
        return Vec::new();
    }

    // 检测到候选却解不出内容：换其他二值化器再试，尽量把内容读出来。
    let mut best = best;
    for binarizer in [Binarizer::GlobalHistogram, Binarizer::FixedThreshold] {
        let alternative = scan_binarizer(binarizer);
        if has_valid_payload(&alternative) {
            return merge_detections(alternative);
        }
        if alternative.len() > best.len() {
            best = alternative;
        }
    }

    merge_detections(best)
}

fn image_view(prepared: &Prepared) -> Option<ImageView<'_>> {
    let width = prepared.width();
    let height = prepared.height();
    ImageView::from_slice(
        prepared.luma(),
        width as i32,
        height as i32,
        ImageFormat::Lum,
    )
    .ok()
}

/// 合并重叠的检测结果。
///
/// 同一个条码可能同时返回“已解码符号 + 多个候选框”：
/// - `return_errors(true)` 会把检测到但未解码的位置也返回；
/// - `try_rotate` / `try_downscale` / 多扫描线可能对同一目标重复上报；
/// - UPC-A 等码制还可能同时被识别为 EAN-13，产生重叠结果。
///
/// 这里优先保留已解码、面积更大的框，丢弃与其重叠的候选/重复框；
/// 互不重叠的多个条码仍会全部保留。
pub(super) fn merge_detections(mut detections: Vec<Detection>) -> Vec<Detection> {
    detections.sort_by(|left, right| {
        right
            .payload
            .is_some()
            .cmp(&left.payload.is_some())
            .then_with(|| right.rect.area().total_cmp(&left.rect.area()))
    });

    let mut merged: Vec<Detection> = Vec::with_capacity(detections.len());
    for detection in detections {
        if merged.iter().any(|kept| should_merge(kept, &detection)) {
            continue;
        }
        merged.push(detection);
    }
    merged
}

/// 判断两个检测是否指向同一个物理条码。
///
/// 轴对齐外接框在旋转条码上可能大面积重叠，因此两个“已解码但内容不同”的结果
/// 只有四角框几乎重合时才合并（典型是 EAN-13 / UPC-A 重复解码）；
/// 其余情况（候选框、同内容重复、普通重叠）沿用外接框重叠判断。
fn should_merge(kept: &Detection, candidate: &Detection) -> bool {
    let aabb_overlap = overlap_coefficient(kept.rect, candidate.rect);
    if aabb_overlap < 0.5 {
        // 候选框可能比解码框大很多，外接框重叠率不高，但中心落在对方框内；
        // 这种通常仍是同一个目标（例如同一二维码的虚假子码候选）。
        return (kept.payload.is_some() != candidate.payload.is_some())
            && centers_inside(kept, candidate);
    }

    match (&kept.payload, &candidate.payload) {
        (Some(left), Some(right)) if left != right => quads_are_close(kept.quad, candidate.quad),
        _ => true,
    }
}

fn centers_inside(left: &Detection, right: &Detection) -> bool {
    let left_center = detection_center(left);
    let right_center = detection_center(right);
    left.quad.is_some_and(|quad| quad.contains(right_center))
        || right.quad.is_some_and(|quad| quad.contains(left_center))
}

fn detection_center(detection: &Detection) -> NormalizedPoint {
    detection
        .quad
        .map(NormalizedQuad::center)
        .unwrap_or_else(|| {
            NormalizedPoint::new(
                detection.rect.x + detection.rect.width / 2.0,
                detection.rect.y + detection.rect.height / 2.0,
            )
        })
}

fn quads_are_close(left: Option<NormalizedQuad>, right: Option<NormalizedQuad>) -> bool {
    let (Some(left), Some(right)) = (left, right) else {
        return false;
    };
    const MAX_CORNER_DISTANCE: f32 = 0.03;
    left.points()
        .iter()
        .zip(right.points().iter())
        .all(|(a, b)| {
            (a.x - b.x).abs() <= MAX_CORNER_DISTANCE && (a.y - b.y).abs() <= MAX_CORNER_DISTANCE
        })
}

/// 交集面积 / 较小框面积。
///
/// 用较小框做分母，可以识别“大框里套一条细扫描线”的包含关系；
/// 两个并排的独立条码交集很小，不会被误合并。
fn overlap_coefficient(left: NormalizedRect, right: NormalizedRect) -> f32 {
    let smaller = left.area().min(right.area());
    if smaller <= f32::EPSILON {
        0.0
    } else {
        left.intersection_area(right) / smaller
    }
}

fn scan(
    prepared: &Prepared,
    view: &ImageView<'_>,
    formats: &[BarcodeFormat],
    binarizer: Binarizer,
    config: ScanConfig,
) -> Vec<Detection> {
    let width = prepared.width();
    let height = prepared.height();
    let reader = read()
        .formats(formats)
        .binarizer(binarizer)
        .try_harder(config.try_harder)
        .try_rotate(true)
        .try_invert(true)
        .try_downscale(true)
        .try_denoise(config.try_denoise)
        .ean_add_on_symbol(EanAddOnSymbol::Read)
        .return_errors(true)
        // demo 优先保证小/远一维码也能读出来；单行结果仍要通过码制校验。
        .min_line_count(1)
        .max_number_of_symbols(config.max_number_of_symbols);

    let Ok(barcodes) = reader.from(view) else {
        return Vec::new();
    };

    barcodes
        .into_iter()
        .filter_map(|barcode| {
            let position = barcode.position();
            let corners = (
                normalize_point(position.top_left, width, height),
                normalize_point(position.top_right, width, height),
                normalize_point(position.bottom_right, width, height),
                normalize_point(position.bottom_left, width, height),
            );
            // 二维码直接使用上游四角，不再拟合成矩形，避免透视/旋转时框偏移。
            let is_qr = is_qr(barcode.format());
            let quad = if is_qr {
                NormalizedQuad {
                    top_left: corners.0,
                    top_right: corners.1,
                    bottom_right: corners.2,
                    bottom_left: corners.3,
                }
            } else {
                NormalizedQuad::from_corners(corners.0, corners.1, corners.2, corners.3)?
            };
            let quad = if is_qr {
                quad
            } else {
                super::refine::expand_to_barcode_height(prepared, quad).unwrap_or(quad)
            };

            let payload = barcode
                .is_valid()
                .then(|| barcode.text())
                .filter(|text| !text.trim().is_empty());
            if debug_detections() {
                log::info!(
                    "detection {:?} payload={:?} prepared={}x{} raw=TL({}, {}) TR({}, {}) BR({}, {}) BL({}, {}) norm=TL({:.4}, {:.4}) TR({:.4}, {:.4}) BR({:.4}, {:.4}) BL({:.4}, {:.4})",
                    barcode.format(),
                    payload,
                    width,
                    height,
                    position.top_left.x,
                    position.top_left.y,
                    position.top_right.x,
                    position.top_right.y,
                    position.bottom_right.x,
                    position.bottom_right.y,
                    position.bottom_left.x,
                    position.bottom_left.y,
                    corners.0.x,
                    corners.0.y,
                    corners.1.x,
                    corners.1.y,
                    corners.2.x,
                    corners.2.y,
                    corners.3.x,
                    corners.3.y,
                );
            }
            let format = payload
                .as_ref()
                .and_then(|_| to_scan_format(barcode.format()));

            let kind = if payload.is_some() {
                if is_qr {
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
                format,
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

/// 把选中的码制转换成 zxing-cpp 的格式列表（测试辅助；运行时使用 [`Formats`] 避免分配）。
#[cfg(test)]
fn formats_for(formats: ScanFormats) -> Vec<BarcodeFormat> {
    Formats::new(formats).as_slice().to_vec()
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

/// 把上游识别出的码制映射回应用内的 [`ScanFormat`]。
///
/// zxing 可能返回同一族的变体（例如 Micro QR、QR Model 1），日志里统一按
/// 用户可选择的码制归类；未识别的格式返回 `None`。
fn to_scan_format(format: BarcodeFormat) -> Option<ScanFormat> {
    match format {
        BarcodeFormat::Code128 => Some(ScanFormat::Code128),
        BarcodeFormat::Code39 => Some(ScanFormat::Code39),
        BarcodeFormat::Code93 => Some(ScanFormat::Code93),
        BarcodeFormat::EAN13 => Some(ScanFormat::Ean13),
        BarcodeFormat::UPCA => Some(ScanFormat::UpcA),
        BarcodeFormat::EAN8 => Some(ScanFormat::Ean8),
        BarcodeFormat::UPCE => Some(ScanFormat::UpcE),
        BarcodeFormat::ITF => Some(ScanFormat::Itf),
        BarcodeFormat::Codabar => Some(ScanFormat::Codabar),
        BarcodeFormat::QRCode
        | BarcodeFormat::QRCodeModel1
        | BarcodeFormat::QRCodeModel2
        | BarcodeFormat::MicroQRCode
        | BarcodeFormat::RMQRCode => Some(ScanFormat::QrCode),
        _ => None,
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
    fn upstream_formats_map_back_to_scan_formats() {
        assert_eq!(
            to_scan_format(BarcodeFormat::EAN13),
            Some(ScanFormat::Ean13)
        );
        assert_eq!(to_scan_format(BarcodeFormat::UPCA), Some(ScanFormat::UpcA));
        assert_eq!(
            to_scan_format(BarcodeFormat::Code128),
            Some(ScanFormat::Code128)
        );
        assert_eq!(
            to_scan_format(BarcodeFormat::MicroQRCode),
            Some(ScanFormat::QrCode)
        );
        assert_eq!(
            to_scan_format(BarcodeFormat::QRCodeModel1),
            Some(ScanFormat::QrCode)
        );
        assert_eq!(
            to_scan_format(BarcodeFormat::RMQRCode),
            Some(ScanFormat::QrCode)
        );
        assert_eq!(to_scan_format(BarcodeFormat::DataMatrix), None);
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

    fn detection(x: f32, y: f32, width: f32, height: f32, payload: Option<&str>) -> Detection {
        Detection {
            rect: NormalizedRect {
                x,
                y,
                width,
                height,
            },
            quad: None,
            kind: if payload.is_some() {
                DetectionKind::Barcode
            } else {
                DetectionKind::Roi
            },
            format: payload.is_some().then_some(ScanFormat::Code128),
            payload: payload.map(str::to_string),
        }
    }

    #[test]
    fn overlapping_candidate_is_dropped_in_favor_of_decoded_box() {
        let decoded = detection(0.2, 0.2, 0.6, 0.3, Some("CAM4U-123456"));
        // 同一条码的“检测到但解码失败”候选：扫描线附近的一条细框。
        let thin = detection(0.25, 0.32, 0.5, 0.03, None);

        let merged = merge_detections(vec![thin, decoded]);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].payload.as_deref(), Some("CAM4U-123456"));
    }

    #[test]
    fn duplicate_decoded_boxes_keep_the_larger_one() {
        let large = detection(0.2, 0.2, 0.6, 0.3, Some("A"));
        let small = detection(0.25, 0.22, 0.5, 0.26, Some("A"));

        let merged = merge_detections(vec![small, large]);

        assert_eq!(merged.len(), 1);
        assert!((merged[0].rect.area() - 0.6 * 0.3).abs() < 1e-6);
    }

    fn rect_quad(x: f32, y: f32, width: f32, height: f32) -> NormalizedQuad {
        NormalizedQuad::from_corners(
            NormalizedPoint::new(x, y),
            NormalizedPoint::new(x + width, y),
            NormalizedPoint::new(x + width, y + height),
            NormalizedPoint::new(x, y + height),
        )
        .expect("rectangle quad")
    }

    #[test]
    fn different_decoded_payloads_are_not_merged_on_aabb_overlap() {
        // 两个旋转条码的外接框可以重叠，但四角框并不重合，不能合并。
        let mut left = detection(0.2, 0.2, 0.4, 0.2, Some("LEFT"));
        left.quad = Some(rect_quad(0.2, 0.2, 0.4, 0.2));
        let mut right = detection(0.3, 0.25, 0.4, 0.2, Some("RIGHT"));
        right.quad = Some(rect_quad(0.55, 0.25, 0.4, 0.2));

        assert_eq!(merge_detections(vec![left, right]).len(), 2);
    }

    #[test]
    fn ean_and_upc_duplicate_boxes_merge() {
        let mut ean = detection(0.2, 0.2, 0.4, 0.2, Some("0012345678905"));
        ean.quad = Some(rect_quad(0.2, 0.2, 0.4, 0.2));
        let mut upc = detection(0.2, 0.2, 0.4, 0.2, Some("012345678905"));
        upc.quad = Some(rect_quad(0.2, 0.2, 0.4, 0.2));

        assert_eq!(merge_detections(vec![ean, upc]).len(), 1);
    }

    #[test]
    fn disjoint_barcodes_are_kept() {
        let left = detection(0.05, 0.1, 0.2, 0.2, Some("LEFT"));
        let right = detection(0.65, 0.1, 0.2, 0.2, Some("RIGHT"));

        let merged = merge_detections(vec![left, right]);

        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn exhaustive_scan_runs_all_binarizers_and_merges_unique_results() {
        let calls = std::cell::RefCell::new(Vec::new());
        let merged = decode_full_with(true, &mut |binarizer| {
            calls.borrow_mut().push(binarizer);
            match binarizer {
                Binarizer::LocalAverage => vec![
                    detection(0.05, 0.05, 0.2, 0.2, Some("LOCAL")),
                    detection(0.4, 0.4, 0.2, 0.2, None),
                ],
                Binarizer::GlobalHistogram => vec![
                    detection(0.05, 0.05, 0.2, 0.2, Some("LOCAL")),
                    detection(0.6, 0.05, 0.2, 0.2, Some("HIST")),
                ],
                Binarizer::FixedThreshold => {
                    vec![detection(0.05, 0.6, 0.2, 0.2, Some("FIXED"))]
                }
                Binarizer::BoolCast => Vec::new(),
            }
        });

        assert_eq!(
            *calls.borrow(),
            vec![
                Binarizer::LocalAverage,
                Binarizer::GlobalHistogram,
                Binarizer::FixedThreshold,
            ],
            "exhaustive scan must try every binarizer even when LocalAverage decodes"
        );
        assert_eq!(
            merged.len(),
            4,
            "duplicate LOCAL box must be deduplicated: {merged:?}"
        );
        let payloads: Vec<_> = merged.iter().filter_map(|d| d.payload.as_deref()).collect();
        assert!(payloads.contains(&"LOCAL"));
        assert!(payloads.contains(&"HIST"));
        assert!(payloads.contains(&"FIXED"));
        assert!(
            merged
                .iter()
                .any(|d| d.payload.is_none() && (d.rect.x - 0.4).abs() < 1e-6),
            "candidate only visible under LocalAverage must be retained: {merged:?}"
        );
    }

    #[test]
    fn non_exhaustive_scan_stops_early_on_local_average_payload_or_empty() {
        let calls = std::cell::RefCell::new(Vec::new());
        let decoded = decode_full_with(false, &mut |binarizer| {
            calls.borrow_mut().push(binarizer);
            vec![detection(0.05, 0.05, 0.2, 0.2, Some("LOCAL"))]
        });
        assert_eq!(*calls.borrow(), vec![Binarizer::LocalAverage]);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].payload.as_deref(), Some("LOCAL"));

        let calls = std::cell::RefCell::new(Vec::new());
        let empty = decode_full_with(false, &mut |binarizer| {
            calls.borrow_mut().push(binarizer);
            Vec::new()
        });
        assert!(empty.is_empty());
        assert_eq!(*calls.borrow(), vec![Binarizer::LocalAverage]);
    }

    #[test]
    fn non_exhaustive_scan_retries_candidates_and_keeps_richer_results() {
        // 局部平均只有候选（解码失败），全局直方图解出内容：遇到第一个有效结果即返回。
        let calls = std::cell::RefCell::new(Vec::new());
        let decoded = decode_full_with(false, &mut |binarizer| {
            calls.borrow_mut().push(binarizer);
            match binarizer {
                Binarizer::LocalAverage => vec![detection(0.4, 0.4, 0.2, 0.2, None)],
                Binarizer::GlobalHistogram => vec![detection(0.05, 0.05, 0.2, 0.2, Some("HIST"))],
                Binarizer::FixedThreshold => vec![detection(0.6, 0.6, 0.2, 0.2, Some("FIXED"))],
                Binarizer::BoolCast => Vec::new(),
            }
        });
        assert_eq!(
            *calls.borrow(),
            vec![Binarizer::LocalAverage, Binarizer::GlobalHistogram],
            "non-exhaustive scan should stop at the first valid alternative"
        );
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].payload.as_deref(), Some("HIST"));

        // 所有二值化器都只有候选：全部尝试，并保留候选更多的结果。
        let calls = std::cell::RefCell::new(Vec::new());
        let candidates = decode_full_with(false, &mut |binarizer| {
            calls.borrow_mut().push(binarizer);
            match binarizer {
                Binarizer::LocalAverage => vec![detection(0.05, 0.05, 0.2, 0.2, None)],
                Binarizer::GlobalHistogram => vec![
                    detection(0.05, 0.05, 0.2, 0.2, None),
                    detection(0.6, 0.6, 0.2, 0.2, None),
                ],
                Binarizer::FixedThreshold => vec![detection(0.3, 0.3, 0.1, 0.1, None)],
                Binarizer::BoolCast => Vec::new(),
            }
        });
        assert_eq!(
            *calls.borrow(),
            vec![
                Binarizer::LocalAverage,
                Binarizer::GlobalHistogram,
                Binarizer::FixedThreshold,
            ]
        );
        assert_eq!(candidates.len(), 2);
        assert!(
            candidates
                .iter()
                .any(|d| (d.rect.x - 0.6).abs() < 1e-6 && (d.rect.y - 0.6).abs() < 1e-6),
            "richer candidate set should be kept: {candidates:?}"
        );
    }
}
