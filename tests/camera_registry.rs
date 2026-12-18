//! 集成测试：通过公开 API 验证相机注册表的差量行为。

use cam4u::app::registry::CameraRegistry;
use cam4u::domain::camera::CameraInfo;

fn camera(id: &str, index: u32) -> CameraInfo {
    CameraInfo::new(
        id,
        index,
        format!("Camera {index}"),
        format!("description {index}"),
        format!("/dev/video{index}"),
        format!("index:{index}"),
    )
}

#[test]
fn scan_adds_enables_and_removes_cameras() {
    let mut registry = CameraRegistry::new();

    let diff = registry.apply_scan(vec![camera("a", 0), camera("b", 1)], |_| false);
    assert_eq!(diff.added.len(), 2);
    assert_eq!(registry.discovered().len(), 2);
    assert!(registry.is_enabled(&"a".into()));
    assert!(registry.is_enabled(&"b".into()));

    let diff = registry.apply_scan(vec![camera("a", 0)], |_| false);
    assert_eq!(diff.removed.len(), 1);
    assert_eq!(registry.discovered().len(), 1);
    assert!(!registry.contains(&"b".into()));
}

#[test]
fn user_selection_is_preserved_across_scans() {
    let mut registry = CameraRegistry::new();
    registry.apply_scan(vec![camera("a", 0), camera("b", 1)], |_| false);

    assert!(registry.set_enabled(&"a".into(), false));
    registry.apply_scan(vec![camera("a", 0), camera("b", 1)], |_| false);

    assert!(!registry.is_enabled(&"a".into()));
    assert!(registry.is_enabled(&"b".into()));
}

#[test]
fn live_camera_survives_a_single_failed_enumeration() {
    let mut registry = CameraRegistry::new();
    registry.apply_scan(vec![camera("a", 0)], |_| false);

    let diff = registry.apply_scan(Vec::new(), |id| id.as_str() == "a");

    assert!(diff.removed.is_empty());
    assert!(registry.contains(&"a".into()));
}
