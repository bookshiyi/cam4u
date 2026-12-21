//! 端到端识别测试：真实 Code 128 图片 → ROI/条码结果。
//!
//! 测试图片由 zint 生成：`zint -b 20 -d 'CAM4U-123456' ...`。

use cam4u::domain::detection::{DetectionKind, ScanFormats};
use cam4u::domain::frame::Frame;
use cam4u::vision::{analyze, analyze_with_formats};

/// 从仓库根目录定位 fixture；不依赖测试进程的当前目录。
fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// 测试图片是 RGBA；`Frame::from_rgba` 负责转换成 BGRA。
fn frame_from_rgba(width: u32, height: u32, pixels: Vec<u8>) -> Frame {
    Frame::from_rgba(width, height, pixels, 30.0)
}

#[test]
fn decodes_code128_fixture() {
    let image = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let (width, height) = image.dimensions();
    let frame = frame_from_rgba(width, height, image.into_raw());

    let detections = analyze(&frame);
    assert!(
        detections.iter().any(|detection| {
            detection.kind == DetectionKind::Barcode
                && detection.payload.as_deref() == Some("CAM4U-123456")
        }),
        "no decoded barcode in {detections:?}"
    );
}

#[test]
fn one_barcode_produces_one_box() {
    let image = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let (width, height) = image.dimensions();
    let frame = frame_from_rgba(width, height, image.into_raw());

    let detections = analyze(&frame);
    let decoded: Vec<_> = detections
        .iter()
        .filter(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
        .collect();
    assert_eq!(
        decoded.len(),
        1,
        "one physical barcode must produce one decoded box: {detections:?}"
    );

    // 同一条码的解码结果不应该再伴随重叠的候选框。
    let rect = decoded[0].rect;
    assert!(
        detections.iter().all(|detection| {
            detection.payload.is_some() || rect.intersection_area(detection.rect) <= 0.0
        }),
        "duplicate candidate boxes for the same barcode: {detections:?}"
    );
}

#[test]
fn decodes_rotated_barcode() {
    let barcode = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let rotated = image::imageops::rotate90(&barcode);
    let (width, height) = rotated.dimensions();

    let frame = frame_from_rgba(width, height, rotated.into_raw());

    let detections = analyze(&frame);
    let detection = detections
        .iter()
        .find(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
        .unwrap_or_else(|| panic!("no decoded rotated barcode in {detections:?}"));

    // 旋转后四角框不应再是横平竖直的：左右两个角点的 y 应明显不同。
    let quad = detection.quad.expect("rotated barcode should have a quad");
    assert!(
        (quad.top_left.y - quad.top_right.y).abs() > 0.05
            || (quad.top_left.x - quad.bottom_left.x).abs() > 0.05,
        "expected an oriented box, got {quad:?}"
    );

    let top = (
        quad.top_right.x - quad.top_left.x,
        quad.top_right.y - quad.top_left.y,
    );
    let left = (
        quad.bottom_left.x - quad.top_left.x,
        quad.bottom_left.y - quad.top_left.y,
    );
    assert!(
        (top.0 * left.0 + top.1 * left.1).abs() < 1e-3,
        "expected right angles, got {quad:?}"
    );
}

#[test]
fn tiny_blurry_barcode_does_not_create_a_giant_false_roi() {
    let barcode = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let tiny = image::imageops::resize(&barcode, 120, 48, image::imageops::FilterType::Triangle);

    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &tiny, 580, 336);

    let frame = frame_from_rgba(1280, 720, canvas.into_raw());

    let detections = analyze(&frame);
    // 上游检测不到就返回空，不再手搓一个覆盖大半画面的假 ROI。
    // 如果确实返回候选框，它应该是一个小区域，而不是整屏。
    assert!(
        detections
            .iter()
            .all(|detection| detection.rect.width < 0.5 && detection.rect.height < 0.5),
        "unexpected giant false ROI: {detections:?}"
    );
}

#[test]
fn decodes_small_barcode_inside_a_large_frame() {
    let barcode = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let small = image::imageops::resize(&barcode, 400, 160, image::imageops::FilterType::Nearest);

    // 模拟 HIK 相机里条码只占画面一小块的情况。
    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &small, 440, 280);

    let frame = frame_from_rgba(1280, 720, canvas.into_raw());

    let detections = analyze(&frame);
    assert!(
        detections.iter().any(|detection| {
            detection.kind == DetectionKind::Barcode
                && detection.payload.as_deref() == Some("CAM4U-123456")
        }),
        "no decoded small barcode in {detections:?}"
    );
}

#[test]
fn decodes_barcode_after_fast_downscale() {
    let barcode = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let large = image::imageops::resize(&barcode, 700, 280, image::imageops::FilterType::Nearest);

    // 宽 3000 超过 MAX_ANALYSIS_DIM，分析前会走快速缩放路径。
    let mut canvas = image::RgbaImage::from_pixel(3000, 1000, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &large, 900, 320);
    let frame = frame_from_rgba(3000, 1000, canvas.into_raw());

    let detections = analyze(&frame);
    assert!(
        detections.iter().any(|detection| {
            detection.kind == DetectionKind::Barcode
                && detection.payload.as_deref() == Some("CAM4U-123456")
        }),
        "no decoded barcode after downscale in {detections:?}"
    );
}

#[test]
fn decodes_qr_after_fast_downscale() {
    let qr = image::open(fixture("qr.png"))
        .expect("qr fixture")
        .to_rgba8();
    let large = image::imageops::resize(&qr, 700, 700, image::imageops::FilterType::Nearest);

    // 宽 3000 超过 MAX_ANALYSIS_DIM，分析前会走快速缩放路径。
    let mut canvas = image::RgbaImage::from_pixel(3000, 1000, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &large, 1150, 150);
    let frame = frame_from_rgba(3000, 1000, canvas.into_raw());

    let detections = analyze(&frame);
    assert!(
        detections.iter().any(|detection| {
            detection.kind == DetectionKind::QrCode
                && detection.payload.as_deref() == Some("CAM4U-QR")
        }),
        "no decoded QR after downscale in {detections:?}"
    );
}

#[test]
fn scan_formats_filter_barcode_and_qr() {
    let barcode = image::open(fixture("code128.png"))
        .expect("fixture image")
        .to_rgba8();
    let (width, height) = barcode.dimensions();
    let barcode_frame = frame_from_rgba(width, height, barcode.into_raw());
    assert!(
        analyze_with_formats(&barcode_frame, ScanFormats::BARCODES_ONLY)
            .iter()
            .any(|detection| detection.payload.as_deref() == Some("CAM4U-123456")),
        "barcode formats should still decode Code 128"
    );
    assert!(
        analyze_with_formats(&barcode_frame, ScanFormats::QR_ONLY).is_empty(),
        "QR-only formats should not report a 1D barcode"
    );

    let qr = image::open(fixture("qr.png"))
        .expect("qr fixture")
        .to_rgba8();
    let (width, height) = qr.dimensions();
    let qr_frame = frame_from_rgba(width, height, qr.into_raw());
    assert!(
        analyze_with_formats(&qr_frame, ScanFormats::QR_ONLY)
            .iter()
            .any(|detection| detection.payload.as_deref() == Some("CAM4U-QR")),
        "QR-only formats should decode the QR fixture"
    );
    assert!(
        analyze_with_formats(&qr_frame, ScanFormats::BARCODES_ONLY).is_empty(),
        "barcode-only formats should not report a QR code"
    );
    assert!(
        analyze_with_formats(&qr_frame, ScanFormats::NONE).is_empty(),
        "empty formats should not run any detection"
    );
}

#[test]
fn decodes_qr_and_keeps_a_square_box() {
    let image = image::open(fixture("qr.png"))
        .expect("qr fixture")
        .to_rgba8();
    let (width, height) = image.dimensions();
    let frame = frame_from_rgba(width, height, image.into_raw());

    let detections = analyze(&frame);
    let detection = detections
        .iter()
        .find(|detection| detection.payload.as_deref() == Some("CAM4U-QR"))
        .unwrap_or_else(|| panic!("no QR detection in {detections:?}"));
    assert_eq!(detection.kind, DetectionKind::QrCode);
    assert!(
        (detection.rect.width - detection.rect.height).abs() < 0.15,
        "QR box should stay square: {detection:?}"
    );
}
