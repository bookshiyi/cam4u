//! 单个相机的采集线程：nokhwa 取帧、解码、发布和录像。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver as CommandReceiver;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use nokhwa::Buffer;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::FrameFormat;

use super::CameraCommand;
use super::decode;
use super::fps::FpsMeter;
use super::frame_size::expected_frame_size;
use super::nokhwa::{
    exact_request, from_camera_control, from_camera_format, open_camera, read_capabilities,
    to_camera_format, to_control_setter, to_known_control,
};
use super::profile::PreviewProfiler;
use super::recording::FfmpegRecorder;
use super::session::FramePublisher;
use crate::domain::camera::{CameraCapabilities, CameraInfo, CameraStatus, PixelFormat};
use crate::domain::detection::{ScanFormats, empty_detections};
use crate::domain::error::{CaptureError, Issue};
use crate::domain::frame::{Frame, swap_red_blue};
use crate::domain::recording::RecordingState;
use crate::platform::CameraMetrics;
use crate::util::{env_flag, format_bytes, panic_message};
use crate::vision::VisionWorker;
use rust_i18n::t;

pub(super) fn run(
    info: CameraInfo,
    publisher: FramePublisher,
    stop: Arc<AtomicBool>,
    recording_rx: CommandReceiver<CameraCommand>,
    scan_formats: ScanFormats,
    metrics: Arc<CameraMetrics>,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        capture_loop(
            &info,
            &publisher,
            &stop,
            recording_rx,
            scan_formats,
            &metrics,
        )
    }));

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) if !stop.load(Ordering::Relaxed) => {
            // 线程退出时录像已经由 `FfmpegRecorder::drop` 收尾；必须同时把
            // 录像状态收敛，否则 UI 会一直认为该相机仍在录像，全局录像和
            // 更新入口都会永久卡住。
            publisher.set_recording(RecordingState::Idle);
            // 打开相机失败时保留 `CaptureError` 的结构化摘要/建议；
            // 其他采集错误（取帧、解码等）用带相机名的通用文案。
            let issue = match error.downcast_ref::<CaptureError>() {
                Some(capture) => {
                    let mut issue = capture.issue();
                    if issue.hint.is_none() {
                        issue = issue.with_hint(t!("capture.stopped_hint"));
                    }
                    issue
                }
                None => Issue::error(
                    t!("capture.stopped", camera = info.short_name()),
                    format!("{error:#}"),
                )
                .with_hint(t!("capture.stopped_hint")),
            };
            issue.log();
            // 致命错误只通过 CameraStatus 传递，避免磁贴和通知面板重复展示同一条错误。
            publisher.set_status(CameraStatus::Error(issue));
        }
        Ok(Err(_)) => {}
        Err(payload) if !stop.load(Ordering::Relaxed) => {
            publisher.set_recording(RecordingState::Idle);
            let detail = panic_message(payload.as_ref());
            let issue = Issue::error(
                t!("capture.thread_exited", camera = info.short_name()),
                detail,
            )
            .with_hint(t!("capture.thread_exited_hint"));
            issue.log();
            publisher.set_status(CameraStatus::Error(issue));
        }
        Err(_) => {}
    }
}

/// 记录一条非致命错误，同时同步给 UI。
///
/// 日志和界面使用同一份 `Issue`，避免两边对同一个错误有不同描述。
fn report(publisher: &FramePublisher, issue: Issue) {
    issue.log();
    publisher.report_issue(issue);
}

/// 读取能力、把读取中遇到的问题交给通知面板，并发布新能力。
fn publish_capabilities(
    camera: &mut nokhwa::Camera,
    info: &CameraInfo,
    publisher: &FramePublisher,
) -> Arc<CameraCapabilities> {
    let (capabilities, issues) = read_capabilities(camera, &info.name);
    for issue in issues {
        report(publisher, issue);
    }
    let capabilities = Arc::new(capabilities);
    publisher.set_capabilities(Arc::clone(&capabilities));
    capabilities
}

fn capture_loop(
    info: &CameraInfo,
    publisher: &FramePublisher,
    stop: &AtomicBool,
    recording_rx: CommandReceiver<CameraCommand>,
    mut scan_formats: ScanFormats,
    metrics: &CameraMetrics,
) -> Result<()> {
    let (mut camera, mut format) = open_camera(info).map_err(anyhow::Error::from)?;

    log::info!(
        "camera {} streaming {} ({} fps)",
        info.name,
        format,
        format.frame_rate
    );
    publisher.set_status(CameraStatus::Streaming);

    let mut capabilities = publish_capabilities(&mut camera, info, publisher);

    let mut fps_meter = FpsMeter::default();
    let mut frame_count = 0u64;
    let mut recorder: Option<FfmpegRecorder> = None;
    let label = format!("{}-{}", info.index, info.short_name());
    let vision = if env_flag("CAM4U_DISABLE_VISION") {
        None
    } else {
        match VisionWorker::new(label.clone()) {
            Ok(worker) => Some(worker),
            Err(error) => {
                report(
                    publisher,
                    Issue::warning(
                        t!("capture.vision_unavailable", camera = info.short_name()),
                        t!("capture.vision_unavailable_detail", error = error),
                    )
                    .with_hint(t!("capture.vision_unavailable_hint")),
                );
                None
            }
        }
    };
    let mut profiler = PreviewProfiler::from_env(label);
    let mut metrics_tick = Instant::now();

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        // 线程 CPU 采样在自己的采集线程里完成，避免 UI 线程读 /proc。
        if metrics_tick.elapsed() >= Duration::from_secs(1) {
            metrics.sample_cpu();
            metrics_tick = Instant::now();
        }
        let loop_started = Instant::now();

        while let Ok(command) = recording_rx.try_recv() {
            match command {
                CameraCommand::StartRecording(path) => {
                    if let Some(mut previous) = recorder.take()
                        && let Err(error) = previous.finalize()
                    {
                        report(
                            publisher,
                            Issue::warning(
                                t!("capture.recording_unfinalized", camera = info.short_name()),
                                error.to_string(),
                            )
                            .with_hint(t!("capture.recording_unfinalized_hint")),
                        );
                    }

                    match FfmpegRecorder::create(
                        &path,
                        format.pixel_format == PixelFormat::Mjpeg,
                        format.width,
                        format.height,
                        format.frame_rate as f32,
                    ) {
                        Ok(created) => {
                            log::info!("camera {}: recording to {}", info.name, path.display());
                            recorder = Some(created);
                            publisher.set_recording(RecordingState::Recording {
                                started_at: Instant::now(),
                            });
                        }
                        Err(error) => {
                            let path_text = path.display().to_string();
                            let issue = Issue::error(
                                t!("capture.recording_start_failed", camera = info.short_name()),
                                t!(
                                    "capture.recording_start_failed_detail",
                                    path = path_text,
                                    error = error
                                ),
                            )
                            .with_hint(t!("capture.recording_start_failed_hint"));
                            report(publisher, issue);
                            publisher.set_recording(RecordingState::Error);
                        }
                    }
                }
                CameraCommand::StopRecording => {
                    if let Some(mut active) = recorder.take() {
                        match active.finalize() {
                            Ok(summary) => {
                                log::info!(
                                    "camera {}: recording saved to {} ({} frames, {} dropped, {:.1}s, {})",
                                    info.name,
                                    summary.path.display(),
                                    summary.frames,
                                    summary.dropped,
                                    summary.duration.as_secs_f32(),
                                    format_bytes(summary.bytes)
                                );
                                publisher.set_recording(RecordingState::Idle);
                            }
                            Err(error) => {
                                let issue = Issue::error(
                                    t!(
                                        "capture.recording_write_failed",
                                        camera = info.short_name()
                                    ),
                                    error.to_string(),
                                )
                                .with_hint(t!("capture.recording_write_failed_hint"));
                                report(publisher, issue);
                                publisher.set_recording(RecordingState::Error);
                            }
                        }
                    } else {
                        publisher.set_recording(RecordingState::Idle);
                    }
                }
                CameraCommand::SetScanFormats(requested) => {
                    scan_formats = requested;
                    if let Some(vision) = &vision {
                        vision.clear();
                    }
                }
                CameraCommand::SetFormat(requested) => {
                    if let Some(mut active) = recorder.take()
                        && let Err(error) = active.finalize()
                    {
                        report(
                            publisher,
                            Issue::warning(
                                t!(
                                    "capture.format_switch_recording",
                                    camera = info.short_name()
                                ),
                                error.to_string(),
                            )
                            .with_hint(t!("capture.format_switch_recording_hint")),
                        );
                    }
                    // 无论之前是否在录像，都清掉可能残留的录制错误状态。
                    publisher.set_recording(RecordingState::Idle);

                    if let Err(error) = camera.stop_stream() {
                        report(
                            publisher,
                            Issue::warning(
                                t!(
                                    "capture.format_stop_stream_failed",
                                    camera = info.short_name()
                                ),
                                error.to_string(),
                            )
                            .with_hint(t!("capture.format_stop_stream_failed_hint")),
                        );
                    }

                    let request = exact_request(to_camera_format(&requested));

                    match camera.set_camera_requset(request) {
                        Ok(updated) => match camera.open_stream() {
                            Ok(()) => {
                                format = from_camera_format(updated);

                                log::info!(
                                    "camera {} streaming {} ({} fps)",
                                    info.name,
                                    format,
                                    format.frame_rate
                                );
                                publisher.set_status(CameraStatus::Streaming);
                                capabilities = publish_capabilities(&mut camera, info, publisher);
                                // 旧分辨率的检测结果不能套到新画面上。
                                if let Some(vision) = &vision {
                                    vision.clear();
                                }
                            }
                            Err(error) => {
                                // 新格式设置成功但出流失败：按旧格式恢复，避免
                                // 一次驱动抖动把整台相机打进 Error。
                                report(
                                    publisher,
                                    Issue::error(
                                        t!(
                                            "capture.format_switch_failed",
                                            camera = info.short_name()
                                        ),
                                        t!(
                                            "capture.format_switch_failed_detail",
                                            requested = requested,
                                            error = error
                                        ),
                                    )
                                    .with_hint(t!("capture.format_switch_failed_hint")),
                                );
                                camera
                                    .set_camera_requset(exact_request(to_camera_format(&format)))
                                    .map_err(|restore| {
                                        anyhow!(
                                            "restore format after failed reopen ({format}): {restore}"
                                        )
                                    })?;
                                camera.open_stream().map_err(|restore| {
                                    anyhow!(
                                        "restore stream after failed reopen ({format}): {restore}"
                                    )
                                })?;
                            }
                        },
                        Err(error) => {
                            report(
                                publisher,
                                Issue::error(
                                    t!("capture.format_switch_failed", camera = info.short_name()),
                                    t!(
                                        "capture.format_switch_failed_detail",
                                        requested = requested,
                                        error = error
                                    ),
                                )
                                .with_hint(t!("capture.format_switch_failed_hint")),
                            );
                            if let Err(reopen_error) = camera.open_stream() {
                                return Err(anyhow!(
                                    "restore stream after failed format change ({format}): {reopen_error}"
                                ));
                            }
                        }
                    }
                }
                CameraCommand::ResetControls => {
                    let defaults: Vec<_> = capabilities
                        .controls
                        .iter()
                        .map(|control| (control.id, control.default))
                        .collect();
                    let mut failures = Vec::new();
                    for (id, value) in defaults {
                        if let Err(error) = camera
                            .set_camera_control(to_known_control(id), to_control_setter(value))
                        {
                            failures.push(format!("{id:?}: {error}"));
                        }
                    }
                    if !failures.is_empty() {
                        report(
                            publisher,
                            Issue::warning(
                                t!("capture.reset_controls_failed", camera = info.short_name()),
                                failures.join("; "),
                            )
                            .with_hint(t!("capture.reset_controls_failed_hint")),
                        );
                    }
                    capabilities = publish_capabilities(&mut camera, info, publisher);
                }
                CameraCommand::SetControl { id, value } => {
                    let nokhwa_id = to_known_control(id);
                    if let Err(error) =
                        camera.set_camera_control(nokhwa_id, to_control_setter(value))
                    {
                        report(
                            publisher,
                            Issue::warning(
                                t!("capture.set_control_failed", camera = info.short_name()),
                                t!(
                                    "capture.set_control_failed_detail",
                                    control = format!("{id:?}"),
                                    error = error
                                ),
                            )
                            .with_hint(t!("capture.set_control_failed_hint")),
                        );
                    }

                    match camera.camera_control(nokhwa_id) {
                        Ok(control) => {
                            if let Some(control_info) = from_camera_control(&control) {
                                // 始终发布新的 Arc，让 UI 能可靠地通过指针变化刷新控件。
                                let mut updated = (*capabilities).clone();
                                if let Some(existing) =
                                    updated.controls.iter_mut().find(|item| item.id == id)
                                {
                                    *existing = control_info;
                                }
                                capabilities = Arc::new(updated);
                                publisher.set_capabilities(Arc::clone(&capabilities));
                            }
                        }
                        Err(error) => {
                            log::debug!(
                                "camera {}: failed to read back control {id:?}: {error}",
                                info.name
                            );
                        }
                    }
                }
            }
        }

        let capture_started = Instant::now();
        let buffer = match camera.frame() {
            Ok(buffer) => buffer,
            Err(error) => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                return Err(anyhow!("read frame: {error}"));
            }
        };
        let capture_wait = capture_started.elapsed();

        let decode_started = Instant::now();
        let resolution = buffer.resolution();
        let frame_format = buffer.source_frame_format();
        // MJPEG 的 buffer 可能带尾部填充：只截断一次，解码和录像复用同一段数据。
        let mjpeg_payload =
            (frame_format == FrameFormat::MJPEG).then(|| decode::mjpeg_payload(buffer.buffer()));
        let decoded = match frame_format {
            FrameFormat::MJPEG => {
                decode::decode_mjpeg(mjpeg_payload.expect("MJPEG payload is present"))?
            }
            FrameFormat::YUYV => {
                decode::decode_yuyv(buffer.buffer(), resolution.width_x, resolution.height_y)?
            }
            _ => {
                let data = buffer.buffer();
                let needed =
                    expected_frame_size(frame_format, resolution.width_x, resolution.height_y)
                        .map_or(data.len(), |expected| expected.min(data.len()));
                let normalized = Buffer::new(resolution, &data[..needed], frame_format);
                let image = normalized
                    .decode_image::<RgbAFormat>()
                    .map_err(|error| anyhow!("decode {frame_format}: {error}"))?;
                let (width, height) = image.dimensions();
                let mut pixels = image.into_raw();
                swap_red_blue(&mut pixels);
                decode::DecodedFrame {
                    width,
                    height,
                    pixels,
                }
            }
        };
        let decode_elapsed = decode_started.elapsed();
        let capture_fps = fps_meter.tick();
        let frame = Frame::from_bgra(decoded.width, decoded.height, decoded.pixels, capture_fps);
        frame_count += 1;

        if let Some(active) = recorder.as_mut()
            && let Err(error) = active.push_frame(
                mjpeg_payload.unwrap_or_else(|| buffer.buffer()),
                &frame.pixels,
            )
        {
            report(
                publisher,
                Issue::error(
                    t!("capture.recording_interrupted", camera = info.short_name()),
                    format!("{error:#}"),
                )
                .with_hint(t!("capture.recording_interrupted_hint")),
            );
            publisher.set_recording(RecordingState::Error);
            recorder = None;
        }

        // 分析走独立线程，队列容量为 1；采集线程按 10Hz 提交，工作线程忙时直接
        // 跳过准备，保证尽量用最新画面识别，同时不拖慢取帧。
        let vision_started = Instant::now();
        let detections = if let Some(vision) = &vision
            && !scan_formats.is_empty()
        {
            vision.submit(&frame, scan_formats);
            vision.latest()
        } else {
            empty_detections()
        };
        let vision_elapsed = vision_started.elapsed();

        if frame_count == 1 || frame_count.is_multiple_of(60) {
            log::debug!(
                "camera {}: published frame #{frame_count} ({}x{}, {:.1} fps)",
                info.name,
                frame.width,
                frame.height,
                frame.capture_fps
            );
        }

        let publish_started = Instant::now();
        publisher.publish(frame, detections);
        profiler.record(
            capture_wait,
            decode_elapsed,
            vision_elapsed,
            publish_started.elapsed(),
            loop_started.elapsed(),
        );
    }
}
