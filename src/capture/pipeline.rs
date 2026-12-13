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
use crate::domain::camera::{CameraInfo, CameraStatus, PixelFormat, StreamInfo};
use crate::domain::detection::ScanFormats;
use crate::domain::error::{CaptureError, Issue};
use crate::domain::frame::{Frame, swap_red_blue};
use crate::domain::recording::RecordingState;
use crate::platform::metrics::CameraMetrics;
use crate::util::{env_flag, format_bytes, panic_message};
use crate::vision::VisionWorker;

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
            // 打开相机失败时保留 `CaptureError` 的结构化摘要/建议；
            // 其他采集错误（取帧、解码等）用带相机名的通用文案。
            let issue = match error.downcast_ref::<CaptureError>() {
                Some(capture) => {
                    let mut issue = capture.issue();
                    if issue.hint.is_none() {
                        issue = issue.with_hint(
                            "请检查设备连接，然后点击画面上的“重试”；如果带宽不足，可以先停用其他相机。",
                        );
                    }
                    issue
                }
                None => Issue::error(
                    format!("相机 {} 已停止", info.short_name()),
                    format!("{error:#}"),
                )
                .with_hint(
                    "请检查设备连接，然后点击画面上的“重试”；如果带宽不足，可以先停用其他相机。",
                ),
            };
            issue.log();
            // 致命错误只通过 CameraStatus 传递，避免磁贴和通知面板重复展示同一条错误。
            publisher.set_status(CameraStatus::Error(issue));
        }
        Ok(Err(_)) => {}
        Err(payload) if !stop.load(Ordering::Relaxed) => {
            let detail = panic_message(payload.as_ref());
            let issue = Issue::error(
                format!("相机 {} 的采集线程异常退出", info.short_name()),
                detail,
            )
            .with_hint("请点击“重试”重新打开相机；如果问题重复出现，请查看日志并反馈。");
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
    publisher.set_status(CameraStatus::Streaming(StreamInfo::from_format(&format)));

    let mut capabilities = Arc::new(read_capabilities(&mut camera, &info.name));
    publisher.set_capabilities(Arc::clone(&capabilities));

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
                        format!("相机 {} 的条码识别不可用", info.short_name()),
                        format!("无法创建视觉分析线程：{error}"),
                    )
                    .with_hint("预览、截图和录像不受影响；如需识别，请重启应用后重试。"),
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
                                format!("相机 {} 的上一段录像未能正常收尾", info.short_name()),
                                error.to_string(),
                            )
                            .with_hint("上一段录像文件可能不完整，但不会影响新的录像。"),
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
                                path,
                                started_at: Instant::now(),
                            });
                        }
                        Err(error) => {
                            let issue = Issue::error(
                                format!("相机 {} 无法开始录像", info.short_name()),
                                format!("{}：{error}", path.display()),
                            )
                            .with_hint(
                                "请确认已安装 ffmpeg 并位于 PATH 中，同时检查输出目录是否可写。",
                            );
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
                                    format!("相机 {} 的录像文件写入失败", info.short_name()),
                                    error.to_string(),
                                )
                                .with_hint(
                                    "录像可能不完整。请检查磁盘空间和输出目录权限，然后重新录像。",
                                );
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
                                format!("相机 {} 切换格式前未能正常结束录像", info.short_name()),
                                error.to_string(),
                            )
                            .with_hint("录像文件可能不完整，请检查磁盘和 ffmpeg 状态。"),
                        );
                    }
                    // 无论之前是否在录像，都清掉可能残留的录制错误状态。
                    publisher.set_recording(RecordingState::Idle);

                    if let Err(error) = camera.stop_stream() {
                        report(
                            publisher,
                            Issue::warning(
                                format!("相机 {} 切换格式时无法停止旧视频流", info.short_name()),
                                error.to_string(),
                            )
                            .with_hint("会继续尝试切换格式；如果画面异常，请点击“重试”重连相机。"),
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
                                publisher.set_status(CameraStatus::Streaming(
                                    StreamInfo::from_format(&format),
                                ));
                                capabilities = Arc::new(read_capabilities(&mut camera, &info.name));
                                publisher.set_capabilities(Arc::clone(&capabilities));
                                // 旧分辨率的检测结果不能套到新画面上。
                                if let Some(vision) = &vision {
                                    vision.clear();
                                }
                            }
                            Err(error) => {
                                return Err(anyhow!("reopen stream after format change: {error}"));
                            }
                        },
                        Err(error) => {
                            report(
                                publisher,
                                Issue::error(
                                    format!("相机 {} 切换格式失败", info.short_name()),
                                    format!("{requested}：{error}"),
                                )
                                .with_hint(
                                    "该组合可能不被驱动支持，或正被其他程序占用。请换一个格式，或关闭占用相机的程序。",
                                ),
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
                                format!("相机 {} 的部分控制项无法恢复默认值", info.short_name()),
                                failures.join("; "),
                            )
                            .with_hint("这些控制项可能被驱动锁定；其余控制项已正常恢复。"),
                        );
                    }
                    capabilities = Arc::new(read_capabilities(&mut camera, &info.name));
                    publisher.set_capabilities(Arc::clone(&capabilities));
                }
                CameraCommand::SetControl { id, value } => {
                    let nokhwa_id = to_known_control(id);
                    if let Err(error) =
                        camera.set_camera_control(nokhwa_id, to_control_setter(value))
                    {
                        report(
                            publisher,
                            Issue::warning(
                                format!("相机 {} 的控制项修改失败", info.short_name()),
                                format!("{id:?}：{error}"),
                            )
                            .with_hint("该控制项可能被驱动锁定，或当前格式下不可用。"),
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
        let mut decoded = match frame_format {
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
                decode::DecodedFrame {
                    width,
                    height,
                    pixels: image.into_raw(),
                }
            }
        };
        // 解码器输出 RGBA；`Frame` 与 GPUI `RenderImage` 统一使用 BGRA。
        swap_red_blue(&mut decoded.pixels);
        let decode_elapsed = decode_started.elapsed();

        if let Some(active) = recorder.as_mut()
            && let Err(error) = active.push_frame(
                mjpeg_payload.unwrap_or_else(|| buffer.buffer()),
                &decoded.pixels,
            )
        {
            report(
                publisher,
                Issue::error(
                    format!("相机 {} 的录像已中断", info.short_name()),
                    format!("{error:#}"),
                )
                .with_hint("请检查 ffmpeg 进程和磁盘空间，然后重新开始录像。"),
            );
            publisher.set_recording(RecordingState::Error);
            recorder = None;
        }

        frame_count += 1;
        let mut frame = Frame {
            width: decoded.width,
            height: decoded.height,
            pixels: decoded.pixels,
            capture_fps: fps_meter.tick(),
            detections: Frame::empty_detections(),
        };

        // 分析走独立线程，队列容量为 1；每帧都提交，工作线程忙时自然丢弃旧请求，
        // 保证尽量用最新画面识别，同时不拖慢取帧。
        let vision_started = Instant::now();
        if let Some(vision) = &vision
            && !scan_formats.is_empty()
        {
            vision.submit(&frame, scan_formats);
            frame.detections = vision.latest();
        }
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
        publisher.publish(frame);
        profiler.record(
            capture_wait,
            decode_elapsed,
            vision_elapsed,
            publish_started.elapsed(),
            loop_started.elapsed(),
        );
    }
}
