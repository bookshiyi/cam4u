//! 端到端识别测试：真实 Code 128 图片 → ROI/条码结果。
//!
//! 测试图片由 zint 生成：`zint -b 20 -d 'CAM4U-123456' ...`。

use cam4u::domain::frame::Frame;
use cam4u::vision::{DetectionKind, analyze};

#[test]
fn decodes_code128_fixture() {
    let image = image::open("tests/fixtures/code128.png")
        .expect("fixture image")
        .to_rgba8();
    let (width, height) = image.dimensions();
    let frame = Frame {
        width,
        height,
        pixels: image.into_raw(),
        capture_fps: 30.0,
        detections: Vec::new(),
    };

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
fn decodes_rotated_barcode() {
    let barcode = image::open("tests/fixtures/code128.png")
        .expect("fixture image")
        .to_rgba8();
    let rotated = image::imageops::rotate90(&barcode);
    let (width, height) = rotated.dimensions();

    let frame = Frame {
        width,
        height,
        pixels: rotated.into_raw(),
        capture_fps: 30.0,
        detections: Vec::new(),
    };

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
    let barcode = image::open("tests/fixtures/code128.png")
        .expect("fixture image")
        .to_rgba8();
    let tiny = image::imageops::resize(&barcode, 120, 48, image::imageops::FilterType::Triangle);

    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &tiny, 580, 336);

    let frame = Frame {
        width: 1280,
        height: 720,
        pixels: canvas.into_raw(),
        capture_fps: 30.0,
        detections: Vec::new(),
    };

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
    let barcode = image::open("tests/fixtures/code128.png")
        .expect("fixture image")
        .to_rgba8();
    let small = image::imageops::resize(&barcode, 400, 160, image::imageops::FilterType::Nearest);

    // 模拟 HIK 相机里条码只占画面一小块的情况。
    let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([245, 245, 245, 255]));
    image::imageops::replace(&mut canvas, &small, 440, 280);

    let frame = Frame {
        width: 1280,
        height: 720,
        pixels: canvas.into_raw(),
        capture_fps: 30.0,
        detections: Vec::new(),
    };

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
fn decodes_qr_and_keeps_a_square_box() {
    let image = image::open("tests/fixtures/qr.png")
        .expect("qr fixture")
        .to_rgba8();
    let (width, height) = image.dimensions();
    let frame = Frame {
        width,
        height,
        pixels: image.into_raw(),
        capture_fps: 30.0,
        detections: Vec::new(),
    };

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
