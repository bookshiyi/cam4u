use super::*;
use crate::domain::detection::{NormalizedPoint, NormalizedQuad};

fn detection(format: ScanFormat, payload: &str) -> Detection {
    rect_detection(format, payload, 0.1, 0.1, 0.8, 0.8)
}

fn rect_detection(
    format: ScanFormat,
    payload: &str,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
) -> Detection {
    Detection {
        rect: NormalizedRect {
            x,
            y,
            width,
            height,
        },
        quad: Some(NormalizedQuad {
            top_left: NormalizedPoint::new(x, y),
            top_right: NormalizedPoint::new(x + width, y),
            bottom_right: NormalizedPoint::new(x + width, y + height),
            bottom_left: NormalizedPoint::new(x, y + height),
        }),
        kind: if format == ScanFormat::QrCode {
            DetectionKind::QrCode
        } else {
            DetectionKind::Barcode
        },
        format: Some(format),
        payload: Some(payload.to_string()),
    }
}

fn roi_at(x: f32, y: f32, width: f32, height: f32) -> Detection {
    Detection {
        rect: NormalizedRect {
            x,
            y,
            width,
            height,
        },
        quad: None,
        kind: DetectionKind::Roi,
        format: None,
        payload: None,
    }
}

fn camera() -> CameraId {
    CameraId::from("cam0")
}

fn observe(
    tracker: &mut ScanTracker,
    camera: &CameraId,
    detections: &[Detection],
    now: Instant,
) -> Vec<ScanKey> {
    tracker.observe(camera, detections, now)
}

fn payloads(keys: &[ScanKey]) -> Vec<&str> {
    keys.iter().map(|key| key.payload.as_str()).collect()
}

#[test]
fn first_sighting_is_reported_once_while_continuously_visible() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "https://example.com/a");

    assert_eq!(
        payloads(&observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start
        )),
        ["https://example.com/a"]
    );
    for offset in [100, 500, 1_000, 1_900] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&barcode),
                start + Duration::from_millis(offset),
            )
            .is_empty(),
            "still visible at {offset}ms must not produce a new event"
        );
    }
    assert_eq!(tracker.len(), 1);
}

#[test]
fn reappearance_after_the_window_reports_again() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = detection(ScanFormat::Code128, "CAM4U-123456");

    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start
        )
        .len(),
        1
    );
    // 窗口边界本身就算“已经离开”，因为保留条件是严格小于窗口。
    assert_eq!(
        observe(&mut tracker, &camera(), &[barcode], start + DEDUP_WINDOW,).len(),
        1
    );
}

#[test]
fn two_identical_detections_in_one_snapshot_report_once() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "same-frame");

    assert_eq!(
        observe(&mut tracker, &camera(), &[barcode.clone(), barcode], now,).len(),
        1
    );
    assert_eq!(tracker.len(), 1);
}

#[test]
fn stale_identity_is_replaced_when_another_code_decodes_at_the_same_spot() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let first = rect_detection(ScanFormat::Code128, "A", 0.3, 0.3, 0.2, 0.2);
    let second = rect_detection(ScanFormat::Code128, "B", 0.3, 0.3, 0.2, 0.2);
    let yellow = roi_at(0.3, 0.3, 0.2, 0.2);

    assert_eq!(
        payloads(&observe(&mut tracker, &camera(), &[first], start)),
        ["A"]
    );
    // A 离开后，同位置只剩 B 的黄框（此时无法区分，先续命 A）。
    for offset in [1_500, 2_500, 3_500] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&yellow),
                start + Duration::from_millis(offset),
            )
            .is_empty()
        );
    }
    // B 解码成功：应报告 B 并把同位置的旧身份 A 替换掉。
    assert_eq!(
        payloads(&observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&second),
            start + Duration::from_millis(4_000),
        )),
        ["B"]
    );
    assert_eq!(tracker.len(), 1, "stale identity A must be retired");

    // 之后 B 一直以黄框存在，再次解码不能重复报告。
    for offset in [5_500, 6_500, 7_500] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&yellow),
                start + Duration::from_millis(offset),
            )
            .is_empty(),
            "offset {offset}"
        );
    }
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[second],
            start + Duration::from_millis(8_500),
        )
        .is_empty()
    );
}

#[test]
fn same_snapshot_duplicate_of_an_existing_target_reports_nothing() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = rect_detection(ScanFormat::QrCode, "existing", 0.3, 0.3, 0.2, 0.2);

    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start,
        )
        .len(),
        1
    );
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[barcode.clone(), barcode],
            start + Duration::from_millis(500),
        )
        .is_empty()
    );
    assert_eq!(tracker.len(), 1);
}

#[test]
fn adjacent_decoded_code_keeps_target_still_visible_as_roi() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.25, 0.3, 0.1, 0.4);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.40, 0.3, 0.1, 0.4);
    let a_roi = roi_at(0.25, 0.3, 0.1, 0.4);

    assert_eq!(
        payloads(&observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&a),
            start,
        )),
        ["A"]
    );
    // B 在 A 旁边 0.15 处首次解码，A 本帧只以黄框出现：不能把 A 退役掉。
    assert_eq!(
        payloads(&observe(
            &mut tracker,
            &camera(),
            &[b.clone(), a_roi],
            start + Duration::from_millis(1_000),
        )),
        ["B"]
    );
    assert_eq!(tracker.len(), 2);
    let b_target = tracker
        .targets
        .iter()
        .find(|target| target.identity.payload == "B")
        .expect("B target");
    assert!(
        (b_target.rect.x - 0.40).abs() < 1e-6,
        "A's ROI must not overwrite B's rect"
    );

    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[a, b],
            start + Duration::from_millis(1_600),
        )
        .is_empty()
    );
}

#[test]
fn adjacent_neighbor_without_a_detection_is_not_retired() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.25, 0.3, 0.1, 0.4);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.40, 0.3, 0.1, 0.4);

    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&a), start,).len(),
        1
    );
    // B 在 A 旁边首次解码；A 本帧恰好完全没框（短暂丢框），不能被误判成旧身份替换。
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&b),
            start + Duration::from_millis(1_000),
        )
        .len(),
        1
    );
    assert_eq!(tracker.len(), 2);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[a, b],
            start + Duration::from_millis(1_600),
        )
        .is_empty()
    );
}

#[test]
fn roi_without_overlap_beyond_distance_threshold_does_not_keep_alive() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let decoded = rect_detection(ScanFormat::QrCode, "center", 0.1, 0.1, 0.1, 0.1);

    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&decoded),
            start,
        )
        .len(),
        1
    );
    // 中心距离 0.30：超过阈值 0.25 后必须视为无关目标。
    let far_roi = roi_at(0.40, 0.10, 0.10, 0.10);
    for offset in [1_500, 2_500, 3_500] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&far_roi),
                start + Duration::from_millis(offset),
            )
            .is_empty()
        );
    }
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[decoded],
            start + Duration::from_millis(4_000),
        )
        .len(),
        1
    );
}

#[test]
fn roi_assignment_is_independent_of_detection_order() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.00, 0.45, 0.10, 0.10);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.37, 0.45, 0.10, 0.10);
    // ROI1 离 B 略近（0.18）但离 A 也不远（0.19）；ROI2 只匹配 B。
    let roi1 = roi_at(0.19, 0.45, 0.10, 0.10);
    let roi2 = roi_at(0.37, 0.45, 0.10, 0.10);

    assert_eq!(
        observe(&mut tracker, &camera(), &[a.clone(), b.clone()], start).len(),
        2
    );
    for (offset, rois) in [
        (1_500, [roi1.clone(), roi2.clone()]),
        (2_500, [roi2.clone(), roi1.clone()]),
        (3_500, [roi1, roi2]),
    ] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                &rois,
                start + Duration::from_millis(offset),
            )
            .is_empty()
        );
    }
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[a, b],
            start + Duration::from_millis(3_600),
        )
        .is_empty()
    );
}

#[test]
fn cameras_are_tracked_independently() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "same-content");
    let other = CameraId::from("cam1");

    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&barcode), now,).len(),
        1
    );
    assert_eq!(
        observe(&mut tracker, &other, std::slice::from_ref(&barcode), now).len(),
        1
    );
    assert!(observe(&mut tracker, &camera(), std::slice::from_ref(&barcode), now).is_empty());
    assert_eq!(tracker.active_decoded(&camera(), now).len(), 1);
    assert_eq!(tracker.active_decoded(&other, now).len(), 1);
}

#[test]
fn format_and_payload_are_part_of_the_key() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();

    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[detection(ScanFormat::Ean13, "1234567890128")],
            now,
        )
        .len(),
        1
    );
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[detection(ScanFormat::QrCode, "1234567890128")],
            now,
        )
        .len(),
        1
    );
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[detection(ScanFormat::Ean13, "9999999999999")],
            now,
        )
        .len(),
        1
    );
}

#[test]
fn stale_entries_are_pruned() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "prune");
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start
        )
        .len(),
        1
    );
    observe(
        &mut tracker,
        &camera(),
        &[],
        start + DEDUP_WINDOW + Duration::from_millis(1),
    );
    assert_eq!(tracker.len(), 0);
}

#[test]
fn clear_drops_active_targets() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "clear-me");
    observe(&mut tracker, &camera(), std::slice::from_ref(&barcode), now);
    tracker.clear();
    assert_eq!(tracker.active_decoded(&camera(), now).len(), 0);
    assert_eq!(observe(&mut tracker, &camera(), &[barcode], now).len(), 1);
}

#[test]
fn whitespace_only_and_roi_payloads_are_ignored() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();
    let blank = detection(ScanFormat::Code128, " \t\n");
    let roi = roi_at(0.1, 0.1, 0.2, 0.2);

    assert!(observe(&mut tracker, &camera(), &[blank, roi], now).is_empty());
    assert_eq!(tracker.len(), 0);
    assert!(tracker.active_decoded(&camera(), now).is_empty());
}

#[test]
fn active_decoded_only_returns_targets_for_the_requested_camera() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let now = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "shared");
    let other = CameraId::from("cam1");
    observe(&mut tracker, &camera(), std::slice::from_ref(&barcode), now);
    observe(&mut tracker, &other, std::slice::from_ref(&barcode), now);

    let active = tracker.active_decoded(&camera(), now);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].camera, camera());
}
#[test]
fn decoded_boxes_that_move_are_still_deduped() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let first = rect_detection(ScanFormat::QrCode, "moving", 0.20, 0.20, 0.15, 0.15);
    let moved = rect_detection(ScanFormat::QrCode, "moving", 0.30, 0.25, 0.15, 0.15);

    assert_eq!(observe(&mut tracker, &camera(), &[first], start).len(), 1);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[moved],
            start + Duration::from_millis(500),
        )
        .is_empty()
    );
}

#[test]
fn roi_follows_a_moving_target() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let decoded = rect_detection(ScanFormat::QrCode, "moving-roi", 0.10, 0.20, 0.10, 0.10);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&decoded),
            start
        )
        .len(),
        1
    );
    // 目标每帧向右移动 0.08，用连续黄框跟随超过原始 2 秒窗口。
    for (offset, x) in [(1_000, 0.18), (2_000, 0.26), (3_000, 0.34)] {
        let yellow = roi_at(x, 0.20, 0.10, 0.10);
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&yellow),
                start + Duration::from_millis(offset),
            )
            .is_empty()
        );
    }
    let final_box = rect_detection(ScanFormat::QrCode, "moving-roi", 0.34, 0.20, 0.10, 0.10);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[final_box],
            start + Duration::from_millis(3_200),
        )
        .is_empty(),
        "ROI tracking should keep the moving target alive past the original window"
    );
}

#[test]
fn a_short_gap_without_any_box_still_dedupes() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = rect_detection(ScanFormat::QrCode, "gap", 0.20, 0.20, 0.15, 0.15);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start
        )
        .len(),
        1
    );
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[],
            start + Duration::from_millis(1_000),
        )
        .is_empty()
    );
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[barcode],
            start + Duration::from_millis(1_600),
        )
        .is_empty()
    );
}

#[test]
fn one_roi_refreshes_only_one_of_two_identical_targets() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "same", 0.00, 0.40, 0.10, 0.10);
    let b = rect_detection(ScanFormat::QrCode, "same", 0.37, 0.40, 0.10, 0.10);
    let a_roi = roi_at(0.00, 0.40, 0.10, 0.10);

    assert_eq!(
        observe(&mut tracker, &camera(), &[a.clone(), b.clone()], start).len(),
        2
    );
    assert_eq!(tracker.len(), 2);
    for offset in [1_000, 2_000, 2_500] {
        assert!(
            observe(
                &mut tracker,
                &camera(),
                std::slice::from_ref(&a_roi),
                start + Duration::from_millis(offset),
            )
            .is_empty()
        );
    }
    // A 被连续黄框续命；B 没有框续命，超过窗口后重新解码应产生新事件。
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[b],
            start + Duration::from_millis(2_600),
        )
        .len(),
        1
    );
    assert_eq!(tracker.len(), 2);
}

#[test]
fn overlapping_different_payloads_each_get_a_target() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.20, 0.20, 0.30, 0.30);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.22, 0.22, 0.30, 0.30);

    assert_eq!(
        payloads(&observe(
            &mut tracker,
            &camera(),
            &[a.clone(), b.clone()],
            start,
        )),
        ["A", "B"]
    );
    assert_eq!(tracker.len(), 2);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[a, b],
            start + Duration::from_millis(500),
        )
        .is_empty()
    );
    assert_eq!(tracker.len(), 2);
}

#[test]
fn tracked_target_moving_onto_stale_identity_retires_it() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.10, 0.10, 0.10, 0.10);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.30, 0.10, 0.10, 0.10);
    assert_eq!(
        observe(&mut tracker, &camera(), &[a, b.clone()], start).len(),
        2
    );
    assert_eq!(tracker.len(), 2);

    // B 已有目标，随后移动到 A 的旧位置；A 本帧未出现，应被退役。
    let moved_b = rect_detection(ScanFormat::QrCode, "B", 0.10, 0.10, 0.10, 0.10);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[moved_b],
            start + Duration::from_millis(500),
        )
        .is_empty()
    );
    assert_eq!(tracker.len(), 1);
    assert_eq!(
        tracker.targets[0].identity.payload, "B",
        "stale identity A must be retired after B moves onto it"
    );
}

#[test]
fn retire_conflicting_checks_same_identity_visibility_spatially() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let old_a = rect_detection(ScanFormat::QrCode, "A", 0.10, 0.10, 0.10, 0.10);
    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&old_a), start).len(),
        1
    );

    // A 的另一份同身份检测出现在远处；B 在 A 的旧位置解码。
    // 远处 A 是独立目标，但不能因此保留 A 的旧位置残留目标。
    let far_a = rect_detection(ScanFormat::QrCode, "A", 0.70, 0.70, 0.10, 0.10);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.10, 0.10, 0.10, 0.10);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[far_a, b],
            start + Duration::from_millis(500),
        )
        .len(),
        2
    );
    assert_eq!(tracker.len(), 2);
    assert_eq!(
        tracker
            .targets
            .iter()
            .filter(|target| target.identity.payload == "A")
            .count(),
        1,
        "stale A at the old position must be retired while far A remains"
    );
}

#[test]
fn decoded_box_with_its_own_overlapping_roi_retires_stale_identity() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.30, 0.30, 0.20, 0.20);
    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&a), start).len(),
        1
    );

    // 必须在窗口内出现，才能验证 retire_conflicting 对“新目标自身 ROI”的处理，
    // 而不是让 A 直接因过期被清理。
    assert_eq!(tracker.len(), 1);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.30, 0.30, 0.20, 0.20);
    let b_roi = roi_at(0.30, 0.30, 0.20, 0.20);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[b, b_roi],
            start + Duration::from_millis(500),
        )
        .len(),
        1
    );
    assert_eq!(tracker.len(), 1);
    assert_eq!(tracker.targets[0].identity.payload, "B");
}

#[test]
fn expired_active_targets_are_not_replayed() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = rect_detection(ScanFormat::QrCode, "expire", 0.20, 0.20, 0.10, 0.10);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&barcode),
            start
        )
        .len(),
        1
    );
    assert!(
        tracker
            .active_decoded(&camera(), start + DEDUP_WINDOW)
            .is_empty()
    );
}

#[test]
fn remove_camera_drops_its_targets_immediately() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let barcode = detection(ScanFormat::QrCode, "removed");
    observe(
        &mut tracker,
        &camera(),
        std::slice::from_ref(&barcode),
        start,
    );
    tracker.remove_camera(&camera());
    assert_eq!(tracker.len(), 0);
    assert_eq!(observe(&mut tracker, &camera(), &[barcode], start).len(), 1);
}

#[test]
fn overlap_threshold_matches_exactly_at_and_rejects_below_min_overlap() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "overlap", 0.00, 0.40, 0.50, 0.04);
    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&a), start).len(),
        1
    );
    // 宽扁框：中心距离 0.45 > 0.25，只能靠 overlap_coefficient == 0.1 匹配。
    let exact = rect_detection(ScanFormat::QrCode, "overlap", 0.45, 0.40, 0.50, 0.04);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[exact],
            start + Duration::from_millis(500),
        )
        .is_empty(),
        "overlap coefficient exactly 0.1 must match"
    );

    let mut below = ScanTracker::new(DEDUP_WINDOW);
    let a = rect_detection(ScanFormat::QrCode, "overlap", 0.00, 0.40, 0.50, 0.04);
    assert_eq!(
        observe(&mut below, &camera(), std::slice::from_ref(&a), start).len(),
        1
    );
    let just_below = rect_detection(ScanFormat::QrCode, "overlap", 0.451, 0.40, 0.50, 0.04);
    assert_eq!(
        observe(
            &mut below,
            &camera(),
            &[just_below],
            start + Duration::from_millis(500),
        )
        .len(),
        1,
        "overlap coefficient just below 0.1 must be treated as a new target"
    );
}

#[test]
fn center_distance_threshold_accepts_boundary_and_rejects_beyond() {
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "distance", 0.00, 0.00, 0.10, 0.10);
    let exact = rect_detection(ScanFormat::QrCode, "distance", 0.25, 0.00, 0.10, 0.10);
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    observe(&mut tracker, &camera(), std::slice::from_ref(&a), start);
    assert!(
        observe(
            &mut tracker,
            &camera(),
            &[exact],
            start + Duration::from_millis(500),
        )
        .is_empty(),
        "center distance exactly 0.25 must match"
    );

    let beyond = rect_detection(ScanFormat::QrCode, "distance", 0.251, 0.00, 0.10, 0.10);
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    observe(&mut tracker, &camera(), std::slice::from_ref(&a), start);
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            &[beyond],
            start + Duration::from_millis(500),
        )
        .len(),
        1,
        "center distance just beyond 0.25 must be treated as a new target"
    );
}

#[test]
fn equal_score_roi_refreshes_the_more_recently_decoded_target() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let a = rect_detection(ScanFormat::QrCode, "A", 0.20, 0.40, 0.10, 0.10);
    let b = rect_detection(ScanFormat::QrCode, "B", 0.40, 0.40, 0.10, 0.10);
    let middle_roi = roi_at(0.30, 0.40, 0.10, 0.10);

    assert_eq!(
        observe(&mut tracker, &camera(), std::slice::from_ref(&a), start).len(),
        1
    );
    assert_eq!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&b),
            start + Duration::from_millis(500),
        )
        .len(),
        1
    );
    // ROI 到两个目标中心距离相同；应优先续命 last_decoded 更新的 B。
    assert!(
        observe(
            &mut tracker,
            &camera(),
            std::slice::from_ref(&middle_roi),
            start + Duration::from_millis(800),
        )
        .is_empty()
    );
    let active = tracker.active_decoded(&camera(), start + Duration::from_millis(2_600));
    assert_eq!(payloads(&active), ["B"]);
}

#[test]
fn detection_kind_is_part_of_the_key() {
    let mut tracker = ScanTracker::new(DEDUP_WINDOW);
    let start = Instant::now();
    let qr = detection(ScanFormat::QrCode, "same");
    let mut barcode_kind = detection(ScanFormat::QrCode, "same");
    barcode_kind.kind = DetectionKind::Barcode;

    assert_eq!(
        observe(&mut tracker, &camera(), &[qr, barcode_kind], start,).len(),
        2
    );
    assert_eq!(tracker.len(), 2);
}

#[test]
fn event_format_uses_scan_format_or_detection_kind_fallback() {
    let time = "2026-12-18T09:15:04.000+08:00".to_string();
    let ean = detection(ScanFormat::Ean13, "1234567890128");
    assert_eq!(
        ScanKey::from_detection(&camera(), &ean)
            .expect("ean key")
            .event("Camera 0", time.clone())
            .format,
        "ean13"
    );

    let mut qr_without_format = detection(ScanFormat::QrCode, "qr");
    qr_without_format.format = None;
    assert_eq!(
        ScanKey::from_detection(&camera(), &qr_without_format)
            .expect("qr key")
            .event("Camera 0", time.clone())
            .format,
        "qr"
    );

    let mut barcode_without_format = detection(ScanFormat::Code128, "barcode");
    barcode_without_format.format = None;
    assert_eq!(
        ScanKey::from_detection(&camera(), &barcode_without_format)
            .expect("barcode key")
            .event("Camera 0", time)
            .format,
        "barcode"
    );
}

#[test]
fn scan_event_requires_all_v1_fields_and_rejects_other_versions() {
    let valid = serde_json::to_vec(
        &ScanKey::from_detection(&camera(), &detection(ScanFormat::QrCode, "ok"))
            .expect("key")
            .event("Camera 0", "2026-12-18T09:15:04.000+08:00".to_string()),
    )
    .expect("json");
    assert!(ScanEvent::from_json_slice(&valid).is_ok());

    let mut unsupported: serde_json::Value = serde_json::from_slice(&valid).expect("json");
    unsupported["v"] = serde_json::json!(2);
    let error = ScanEvent::from_json_slice(unsupported.to_string().as_bytes())
        .expect_err("version 2 must be rejected");
    assert!(error.contains("version 2"), "unexpected error: {error}");

    for field in ["v", "time", "camera_id", "camera", "format", "payload"] {
        let mut incomplete: serde_json::Value = serde_json::from_slice(&valid).expect("json");
        incomplete.as_object_mut().expect("object").remove(field);
        assert!(
            ScanEvent::from_json_slice(incomplete.to_string().as_bytes()).is_err(),
            "missing field {field} must be rejected"
        );
    }
}
