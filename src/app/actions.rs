//! 应用层动作：截图、录像、重试。
//!
//! 这些方法只处理「用户意图 → 会话命令 / 文件写入 → 通知」，
//! 不参与布局，便于和视图代码分开维护。

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::{Context, Window};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use super::notices;
use crate::capture::{recording_path, snapshot_path};
use crate::domain::camera::{CameraId, CameraStatus};
use crate::domain::detection::Detection;
use crate::domain::error::{Issue, io_hint};
use crate::domain::frame::{Frame, swap_red_blue};
use crate::util::panic_message;
use rust_i18n::t;

/// 相机仍在打开（`Connecting`）时用户选了新格式：只在终态消费该标记。
///
/// 打开失败会先发布 `Connecting` + 新 capabilities，再发布 `Error`；如果在
/// `Connecting` 快照上就消费标记，用户意图会在两次通知之间丢失。
///
/// 返回 `true` 表示打开失败、应按新格式重连；出流时只是丢弃标记（排队的
/// `SetFormat` 会生效），仍在打开时保留。
pub(super) fn consume_pending_retry(
    status: &CameraStatus,
    pending: &mut BTreeSet<CameraId>,
    id: &CameraId,
) -> bool {
    if status.is_error() {
        pending.remove(id)
    } else {
        if status.is_live() {
            pending.remove(id);
        }
        false
    }
}

/// 一次「保存全部截图」的后台结果。
///
/// PNG 编码和磁盘写入在后台线程完成，UI 线程只移交共享源帧句柄并展示结果，
/// 避免多台 4K 相机同时截图时卡住 GPUI 主线程。
pub(crate) struct SnapshotReport {
    pub(crate) saved: usize,
    /// 成功写入的文件；最后一项用于通知里的“打开所在文件夹”。
    pub(crate) saved_paths: Vec<PathBuf>,
    pub(crate) failed: Vec<Issue>,
}

impl SnapshotReport {
    fn record_saved(&mut self, path: PathBuf) {
        self.saved += 1;
        self.saved_paths.push(path);
    }
}

/// 已从 UI 线程移交给后台线程的截图任务。
///
/// 使用磁贴保留的完整分辨率源帧（像素是 `Arc`，UI 线程 `Clone` 只移动句柄），
/// 不依赖预览纹理分辨率。后台线程编码 PNG 时仍需要一份 RGBA 整帧副本：
/// 有检测时由 `annotated_png` 在内部构造，无检测时在后台线程显式复制源帧后
/// 交换红蓝通道；源帧本身始终保持只读。
struct SnapshotJob {
    camera: String,
    path: PathBuf,
    frame: Frame,
    detections: Arc<Vec<Detection>>,
}

impl Cam4uApp {
    /// 对所有有画面的相机执行截图；编码/写入交给后台线程，结果回到 UI 后通知一次。
    pub(crate) fn save_all_snapshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 截图期间禁用入口，避免重复点击产生多个 writer 和重复通知。
        if self.snapshot_in_flight {
            return;
        }

        let jobs: Vec<SnapshotJob> = self.cameras.iter().filter_map(snapshot_job).collect();

        if jobs.is_empty() {
            notices::info(t!("actions.no_frame")).push(window, cx);
            return;
        }

        let (tx, rx) = async_channel::bounded(1);
        let job_count = jobs.len();
        self.snapshot_in_flight = true;
        let spawned = std::thread::Builder::new()
            .name("snapshot-writer".to_string())
            .spawn(move || {
                // panic 也要变成一份失败报告，否则 UI 会一直停在“截图进行中”。
                let report = catch_unwind(AssertUnwindSafe(|| write_snapshots(jobs)))
                    .unwrap_or_else(|payload| SnapshotReport {
                        saved: 0,
                        saved_paths: Vec::new(),
                        failed: vec![
                            Issue::error(
                                t!("actions.snapshot_all_failed", failed = 1),
                                panic_message(payload.as_ref()),
                            )
                            .with_hint(t!("actions.snapshot_hint")),
                        ],
                    });
                let _ = tx.send_blocking(report);
            });
        if let Err(error) = spawned {
            self.snapshot_in_flight = false;
            // 线程创建失败时任务已经丢失，只能明确报告；不要在 UI 线程退回同步编码。
            let issue = Issue::error(
                t!("actions.snapshot_all_failed", failed = job_count),
                error.to_string(),
            )
            .with_hint(t!("actions.snapshot_hint"));
            self.report_issue(issue);
            cx.notify();
            return;
        }

        cx.spawn(async move |this, cx| {
            if let Ok(report) = rx.recv().await {
                let _ = this.update(cx, |app, cx| {
                    app.pending_snapshot_reports.push_back(report);
                    cx.notify();
                });
            } else {
                log::error!("snapshot writer exited without sending a report");
                let _ = this.update(cx, |app, cx| {
                    app.snapshot_in_flight = false;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// 在渲染时把后台截图结果转成通知；成功分支用 defer，失败分支先入队再立即 flush。
    /// 不依赖 `Render::render` 中其他 flush 调用的顺序。
    pub(crate) fn flush_snapshot_reports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_snapshot_reports.is_empty() {
            return;
        }

        self.snapshot_in_flight = false;
        let reports: Vec<SnapshotReport> = self.pending_snapshot_reports.drain(..).collect();
        for report in reports {
            if report.failed.is_empty() {
                let saved = report.saved;
                let paths = report.saved_paths;
                window.defer(cx, move |window, cx| {
                    if saved == 0 {
                        notices::info(t!("actions.no_frame")).push(window, cx);
                    } else {
                        log::info!("saved {saved} snapshots");
                        notices::snapshot_saved(saved, paths).push(window, cx);
                    }
                });
            } else {
                self.report_issue(snapshot_issue(report.saved, report.failed));
            }
        }

        // 失败分支只负责入队；这里立即交给通知系统，避免依赖调用顺序。
        self.flush_notices(window, cx);
    }

    /// 对全部相机统一开始/停止录像。
    ///
    /// 只要有任意相机在录像，就停止全部；否则对所有正在出流的相机开始录像。
    pub(crate) fn toggle_all_recordings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recording_count = self.recording_count();

        if recording_count > 0 {
            let mut failures = Vec::new();
            for session in self.sessions.values() {
                if let Err(error) = session.stop_recording() {
                    failures.push(error.issue());
                }
            }
            if failures.is_empty() {
                notices::info(t!("actions.stopping_recordings", count = recording_count))
                    .push(window, cx);
            } else {
                self.report_command_failures(&t!("actions.stop_recording"), None, failures);
            }
        } else {
            let mut started = 0usize;
            let mut failures = Vec::new();
            for tile in &self.cameras {
                if tile.status().is_live()
                    && let Some(session) = self.sessions.get(&tile.info.id)
                {
                    match session.start_recording(recording_path(tile.info.index)) {
                        Ok(()) => started += 1,
                        Err(error) => failures.push(error.issue()),
                    }
                }
            }

            if started > 0 {
                // 新一次录像从 0 开始累计，上一次停止留下的保存结果不再混入。
                self.recording_saved.clear();
            }

            if !failures.is_empty() {
                self.report_command_failures(
                    &t!("actions.start_recording"),
                    Some(started),
                    failures,
                );
            } else if started == 0 {
                notices::warning(t!("actions.no_live_camera")).push(window, cx);
            } else {
                notices::info(t!("actions.recording_count", count = started)).push(window, cx);
            }
        }

        cx.notify();
    }

    /// 命令没有送到采集线程时统一记录日志并显示通知。
    fn report_command_failures(
        &mut self,
        action: &str,
        completed: Option<usize>,
        failures: Vec<Issue>,
    ) {
        let detail = failures
            .iter()
            .map(Issue::log_text)
            .collect::<Vec<_>>()
            .join("; ");
        let summary = match completed {
            Some(completed) if completed > 0 => t!(
                "actions.command_result",
                action = action,
                completed = completed,
                failed = failures.len()
            ),
            _ => t!(
                "actions.command_failed",
                action = action,
                failed = failures.len()
            ),
        };
        let issue = Issue::error(summary, detail).with_hint(t!("actions.command_hint"));
        self.report_issue(issue);
    }

    pub(crate) fn retry_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let Some(id) = self.tile(device).map(|tile| tile.info.id.clone()) else {
            return;
        };
        let had_session = self.sessions.contains_key(device);

        // 旧会话交给 reaper；如果确实有会话，`remove_camera` 的完成回调会在
        // 设备真正关闭后调用 `sync_sessions` 重启它。不要在另一个任务里再等
        // 同一个完成通道：async-channel 的一条消息只会交给一个接收者。
        self.remove_camera(device, cx);
        if had_session {
            // 磁贴已经移除，但设备要等 reaper 关闭后才重启；先刷新界面，
            // 避免旧磁贴一直留在屏幕上。
            cx.notify();
            return;
        }

        // 没有会话时没有需要等待的设备关闭，直接重开占位/失败的磁贴。
        if !self.registry.is_enabled(&id) {
            return;
        }
        let Some(info) = self.registry.discovered().get(&id).cloned() else {
            return;
        };
        self.start_camera(info, cx);
        self.sort_cameras();
        cx.notify();
    }

    /// 重启所有处于 Error 状态的已启用相机（例如带宽释放后）。
    pub(crate) fn retry_errored(&mut self, cx: &mut Context<Self>) {
        let errored: Vec<CameraId> = self
            .cameras
            .iter()
            .filter(|tile| tile.status().is_error() && self.registry.is_enabled(&tile.info.id))
            .map(|tile| tile.info.id.clone())
            .collect();

        for device in errored {
            self.retry_camera(&device, cx);
        }
    }
}

/// 把磁贴当前完整分辨率源帧移交给后台截图线程；没有画面时跳过。
fn snapshot_job(tile: &CameraTile) -> Option<SnapshotJob> {
    Some(SnapshotJob {
        camera: tile.info.short_name().to_string(),
        path: snapshot_path(tile.info.index),
        frame: tile.latest_frame()?,
        detections: tile.detections(),
    })
}

fn no_frame_issue(camera: &str) -> Issue {
    Issue::warning(
        t!("actions.camera_no_frame", camera = camera),
        t!("actions.frame_incomplete").to_string(),
    )
    .with_hint(t!("actions.wait_for_frame"))
}

fn write_snapshots(jobs: Vec<SnapshotJob>) -> SnapshotReport {
    let mut report = SnapshotReport {
        saved: 0,
        saved_paths: Vec::new(),
        failed: Vec::new(),
    };

    for job in jobs {
        match write_snapshot_job(job) {
            Ok(path) => report.record_saved(path),
            Err(issue) => report.failed.push(issue),
        }
    }

    report
}

fn write_snapshot_job(job: SnapshotJob) -> Result<PathBuf, Issue> {
    let SnapshotJob {
        camera,
        path,
        frame,
        detections,
    } = job;
    if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
        return Err(no_frame_issue(&camera));
    }
    // 源帧像素与采集/视觉共享且保持只读：有检测时 `annotated_png` 只读取 BGRA
    // 输入并在内部构造 RGBA 副本；无检测时才在写入函数里复制一份像素做红蓝交换。
    let Frame {
        width,
        height,
        pixels,
        ..
    } = frame;

    write_snapshot_png(&camera, width, height, &pixels, &detections, &path)?;
    Ok(path)
}

fn write_snapshot_png(
    camera: &str,
    width: u32,
    height: u32,
    pixels: &[u8],
    detections: &[Detection],
    path: &Path,
) -> Result<(), Issue> {
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        let parent = parent.display().to_string();
        let mut issue = Issue::error(t!("actions.mkdir_failed", path = parent), error.to_string());
        if let Some(hint) = io_hint(error.kind()) {
            issue = issue.with_hint(hint);
        }
        return Err(issue);
    }

    // 先写临时文件再改名：进程在编码中途退出时不会留下截断的最终 PNG。
    let temp_path = path.with_extension("png.tmp");
    if detections.is_empty() {
        // 源帧内部是 BGRA，PNG 需要 RGBA；在后台线程复制一份像素后再交换通道，
        // 避免修改采集线程和其他消费者共享的源帧。
        let mut rgba = pixels.to_vec();
        swap_red_blue(&mut rgba);
        let save_result = image::save_buffer_with_format(
            &temp_path,
            &rgba,
            width,
            height,
            image::ColorType::Rgba8,
            image::ImageFormat::Png,
        );
        if let Err(error) = save_result {
            let _ = std::fs::remove_file(&temp_path);
            return Err(image_write_issue(camera, path, error));
        }
    } else {
        // `annotated_png` 只读取 BGRA 输入，并在内部完成 RGBA 转换与叠加绘制。
        let png = match crate::overlay::annotated_png(width, height, pixels, detections) {
            Ok(png) => png,
            Err(error) => {
                let _ = std::fs::remove_file(&temp_path);
                let path_text = path.display().to_string();
                return Err(Issue::error(
                    t!("actions.write_failed", camera = camera),
                    t!("actions.write_detail", path = path_text, error = error).to_string(),
                ));
            }
        };
        if let Err(error) = std::fs::write(&temp_path, png) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(image_write_issue(
                camera,
                path,
                image::ImageError::IoError(error),
            ));
        }
    }

    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        let path_text = path.display().to_string();
        let mut issue = Issue::error(
            t!("actions.write_failed", camera = camera),
            t!("actions.write_detail", path = path_text, error = error).to_string(),
        );
        if let Some(hint) = io_hint(error.kind()) {
            issue = issue.with_hint(hint);
        }
        return Err(issue);
    }

    Ok(())
}

fn image_write_issue(camera: &str, path: &Path, error: image::ImageError) -> Issue {
    let path_text = path.display().to_string();
    let mut issue = Issue::error(
        t!("actions.write_failed", camera = camera),
        t!("actions.write_detail", path = path_text, error = error).to_string(),
    );
    if let image::ImageError::IoError(error) = &error
        && let Some(hint) = io_hint(error.kind())
    {
        issue = issue.with_hint(hint);
    }
    issue
}

fn snapshot_issue(saved: usize, failed: Vec<Issue>) -> Issue {
    let detail = failed
        .iter()
        .map(Issue::log_text)
        .collect::<Vec<_>>()
        .join("; ");
    let summary = if saved > 0 {
        t!(
            "actions.snapshot_result",
            saved = saved,
            failed = failed.len()
        )
    } else {
        t!("actions.snapshot_all_failed", failed = failed.len())
    };
    Issue::error(summary, detail).with_hint(t!("actions.snapshot_hint"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CameraSnapshot;
    use crate::domain::camera::CameraInfo;
    use crate::domain::recording::RecordingState;

    #[test]
    fn pending_retry_is_consumed_only_at_a_final_status() {
        let id = CameraId::from("cam0");
        let mut pending = BTreeSet::from([id.clone()]);

        assert!(
            !consume_pending_retry(&CameraStatus::Connecting, &mut pending, &id),
            "an intermediate Connecting snapshot must not consume the user's format choice"
        );
        assert!(pending.contains(&id));

        pending.insert(id.clone());
        assert!(
            !consume_pending_retry(&CameraStatus::Streaming, &mut pending, &id),
            "a live stream already received the queued SetFormat"
        );
        assert!(!pending.contains(&id));

        pending.insert(id.clone());
        assert!(consume_pending_retry(
            &CameraStatus::Error(Issue::error("failed", "detail")),
            &mut pending,
            &id
        ));
        assert!(!pending.contains(&id));
    }

    fn test_snapshot_job(index: u32, path: PathBuf) -> SnapshotJob {
        let pixels = vec![0, 0, 255, 255];
        SnapshotJob {
            camera: format!("camera-{index}"),
            path,
            frame: Frame::from_bgra(1, 1, pixels, 30.0),
            detections: crate::domain::detection::empty_detections(),
        }
    }

    #[test]
    fn write_snapshots_keeps_a_path_for_every_saved_camera() {
        let directory = std::env::temp_dir().join(format!(
            "cam4u-snapshot-report-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let first = directory.join("snapshot_1.png");
        let second = directory.join("snapshot_2.png");

        let report = write_snapshots(vec![
            test_snapshot_job(1, first.clone()),
            test_snapshot_job(2, second.clone()),
        ]);

        assert_eq!(report.saved, 2);
        assert_eq!(report.saved_paths, vec![first.clone(), second.clone()]);
        assert!(report.failed.is_empty());
        assert!(first.is_file());
        assert!(second.is_file());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn write_snapshots_keeps_only_successful_paths_when_one_camera_fails() {
        let directory = std::env::temp_dir().join(format!(
            "cam4u-snapshot-mixed-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).expect("create test directory");
        let blocker = directory.join("not-a-directory");
        std::fs::write(&blocker, b"file").expect("create blocking file");
        let good = directory.join("snapshot_1.png");
        let bad = blocker.join("snapshot_2.png");

        let report = write_snapshots(vec![
            test_snapshot_job(1, good.clone()),
            test_snapshot_job(2, bad),
        ]);

        assert_eq!(report.saved, 1);
        assert_eq!(report.saved_paths, vec![good.clone()]);
        assert_eq!(report.failed.len(), 1);
        assert!(good.is_file());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn frame_can_move_to_the_snapshot_writer() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Frame>();
    }

    #[test]
    fn snapshot_job_saves_full_resolution_png_after_preview_is_staged_smaller() {
        let info = CameraInfo::new("test", 0, "Test", "description", "", "index:0");
        let mut tile = CameraTile::new(info, None);
        assert!(snapshot_job(&tile).is_none());

        let (width, height) = (640u32, 360u32);
        let pixels = [0u8, 0, 255, 255].repeat(width as usize * height as usize);
        tile.apply(CameraSnapshot {
            status: CameraStatus::Streaming,
            frame: Some(Frame::from_bgra(width, height, pixels, 30.0)),
            detections: crate::domain::detection::empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            issues: Vec::new(),
            recording_reports: Vec::new(),
        });
        assert!(
            tile.stage_preview_for_test(320, 180),
            "preview should be staged at a smaller size than the source frame"
        );

        let mut job = snapshot_job(&tile).expect("tile has a full-resolution frame");
        assert_eq!((job.frame.width, job.frame.height), (width, height));

        let path = std::env::temp_dir().join(format!(
            "cam4u-snapshot-fullres-{}-{:?}.png",
            std::process::id(),
            std::thread::current().id()
        ));
        job.path = path.clone();
        write_snapshot_job(job).expect("write full-resolution snapshot");
        let image = image::open(&path).expect("open snapshot").to_rgba8();
        assert_eq!(image.dimensions(), (width, height));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn snapshot_job_reports_missing_source_frame() {
        let info = CameraInfo::new("test", 0, "Test", "description", "", "index:0");
        let tile = CameraTile::new(info, None);
        assert!(snapshot_job(&tile).is_none());

        // 即使绕过 snapshot_job，writer 也会把无效源帧转成失败报告而不是写出空文件。
        let path = std::env::temp_dir().join(format!(
            "cam4u-snapshot-missing-{}-{:?}.png",
            std::process::id(),
            std::thread::current().id()
        ));
        let job = SnapshotJob {
            camera: "test".to_string(),
            path: path.clone(),
            frame: Frame::from_bgra(0, 0, Vec::new(), 30.0),
            detections: crate::domain::detection::empty_detections(),
        };
        let issue = write_snapshot_job(job).expect_err("missing frame must report an issue");
        assert_eq!(issue.severity, crate::domain::error::Severity::Warning);
        assert!(issue.hint.is_some());
        assert!(!path.exists());
    }

    #[test]
    fn snapshot_report_keeps_each_successful_path() {
        let mut report = SnapshotReport {
            saved: 0,
            saved_paths: Vec::new(),
            failed: Vec::new(),
        };

        report.record_saved(PathBuf::from("/tmp/snapshot_0_1.png"));
        report.record_saved(PathBuf::from("/tmp/snapshot_1_2.png"));

        assert_eq!(report.saved, 2);
        assert_eq!(
            super::super::notices::reveal_target(&report.saved_paths),
            Some(Path::new("/tmp/snapshot_1_2.png"))
        );
    }

    #[test]
    fn write_snapshot_png_with_detections_renders_overlay() {
        use crate::domain::detection::{
            Detection, DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
        };

        let path = std::env::temp_dir().join(format!(
            "cam4u-snapshot-overlay-test-{}-{:?}.png",
            std::process::id(),
            std::thread::current().id()
        ));
        let width = 120;
        let height = 80;
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&[128, 128, 128, 255]);
        }
        let source = pixels.clone();
        let detection = Detection {
            rect: NormalizedRect {
                x: 0.25,
                y: 0.25,
                width: 0.5,
                height: 0.5,
            },
            quad: Some(NormalizedQuad {
                top_left: NormalizedPoint::new(0.25, 0.25),
                top_right: NormalizedPoint::new(0.75, 0.25),
                bottom_right: NormalizedPoint::new(0.75, 0.75),
                bottom_left: NormalizedPoint::new(0.25, 0.75),
            }),
            kind: DetectionKind::QrCode,
            format: Some(ScanFormat::QrCode),
            payload: Some("overlay".to_string()),
        };

        write_snapshot_png("test", width, height, &pixels, &[detection], &path)
            .expect("write annotated snapshot");
        assert_eq!(
            pixels, source,
            "annotated snapshot must not modify source BGRA"
        );
        let image = image::open(&path).expect("open snapshot").to_rgba8();
        assert_eq!(image.dimensions(), (width, height));
        let has_green = image.pixels().any(|pixel| {
            let [r, g, b, _] = pixel.0;
            g > r.saturating_add(20) && g > b.saturating_add(20)
        });
        assert!(has_green, "expected green ROI overlay in snapshot");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn writes_bgra_pixels_as_rgba_png() {
        let path = std::env::temp_dir().join(format!(
            "cam4u-snapshot-test-{}-{:?}.png",
            std::process::id(),
            std::thread::current().id()
        ));
        // BGRA 红色（B=0, G=0, R=255）；R/B 交换后仍是 RGBA 红色。
        let pixels = vec![0, 0, 255, 255];
        let original = pixels.clone();

        write_snapshot_png("test", 1, 1, &pixels, &[], &path).expect("write snapshot");
        assert_eq!(
            pixels, original,
            "unannotated snapshot must not modify source BGRA"
        );
        let image = image::open(&path).expect("open snapshot").to_rgba8();
        assert_eq!(image.get_pixel(0, 0).0, [255, 0, 0, 255]);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn snapshot_job_with_detections_keeps_shared_source_pixels_untouched() {
        use crate::domain::detection::{DetectionKind, NormalizedRect, ScanFormat};

        let width = 8;
        let height = 4;
        let pixels = std::sync::Arc::new(vec![10u8; width as usize * height as usize * 4]);
        let shared = std::sync::Arc::clone(&pixels);
        let detection = Detection {
            rect: NormalizedRect {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            },
            quad: None,
            kind: DetectionKind::QrCode,
            format: Some(ScanFormat::QrCode),
            payload: Some("shared".to_string()),
        };
        let path = std::env::temp_dir().join(format!(
            "cam4u-snapshot-shared-{}-{:?}.png",
            std::process::id(),
            std::thread::current().id()
        ));
        let job = SnapshotJob {
            camera: "camera".to_string(),
            path: path.clone(),
            frame: Frame::from_bgra_arc(width, height, pixels, 30.0),
            detections: std::sync::Arc::new(vec![detection]),
        };

        write_snapshot_job(job).expect("write snapshot with shared frame");
        assert!(shared.iter().all(|&byte| byte == 10));
        let _ = std::fs::remove_file(path);
    }
}
