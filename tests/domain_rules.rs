//! 集成测试：领域规则不依赖硬件或 UI。

use cam4u::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};
use cam4u::domain::frame::Frame;

#[test]
fn integer_control_clamps_before_sending_to_camera() {
    let control = ControlInfo {
        id: ControlId::Brightness,
        name: "Brightness".to_string(),
        kind: ControlKind::Integer {
            min: 0,
            max: 255,
            step: 20,
            value: 250,
        },
        default: ControlValue::Integer(128),
    };

    assert_eq!(control.adjust(true), Some(ControlValue::Integer(255)));
}

#[test]
fn frame_validates_bgra_layout() {
    let frame = Frame {
        width: 3,
        height: 2,
        pixels: vec![0; 3 * 2 * 4],
        capture_fps: 30.0,
        detections: Default::default(),
    };
    assert!(frame.has_valid_pixels());
}
