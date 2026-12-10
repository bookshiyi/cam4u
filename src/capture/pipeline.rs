//! 单个相机的采集线程：nokhwa 取帧、解码、发布和录像。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver as CommandReceiver;
use std::time::Instant;

use anyhow::{Result, anyhow};
use nokhwa::Buffer;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{FrameFormat, RequestedFormat, RequestedFormatType};

use super::CameraCommand;
use super::decode;
use super::fps::FpsMeter;
use super::frame_size::expected_frame_size;
use super::nokhwa::{
    from_camera_control, from_camera_format, open_camera, read_capabilities, to_camera_format,
    to_control_setter, to_known_control,
};
use super::profile::{PreviewProfiler, env_flag};
use super::recording::FfmpegRecorder;
use super::session::FramePublisher;
use crate::domain::camera::{CameraInfo, CameraStatus, PixelFormat, StreamInfo};
use crate::domain::frame::{Frame, swap_red_blue};
use crate::domain::recording::RecordingState;
use crate::vision::VisionWorker;

pub(super) fn run(
    info: CameraInfo,
    publisher: FramePublisher,
    stop: Arc<AtomicBool>,
    recording_rx: CommandReceiver<CameraCommand>,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        capture_loop(&info, &publisher, &stop, recording_rx)
    }));

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) if !stop.load(Ordering::Relaxed) => {
            log::error!("camera {}: {error:#}", info.name);
            publisher.set_status(CameraStatus::Error(format!("{error:#}")));
        }
        Ok(Err(_)) => {}
        Err(_) if !stop.load(Ordering::Relaxed) => {
            log::error!("camera {}: capture thread panicked", info.name);
            publisher.set_status(CameraStatus::Error(
                "camera capture thread panicked".to_string(),
            ));
        }
        Err(_) => {}
    }
}

fn capture_loop(
    info: &CameraInfo,
    publisher: &FramePublisher,
    stop: &AtomicBool,
    recording_rx: CommandReceiver<CameraCommand>,
) -> Result<()> {
    let (mut camera, mut format) = open_camera(info).map_err(|error| anyhow!(error.to_string()))?;

    log::info!(
        "camera {} streaming {} ({} fps)",
        info.name,
        format,
        format.frame_rate
    );
    publisher.set_status(CameraStatus::Streaming(StreamInfo::from_format(&format)));

    let mut capabilities = Arc::new(read_capabilities(&mut camera));
    publisher.set_capabilities(Arc::clone(&capabilities));

    let mut fps_meter = FpsMeter::default();
    let mut frame_count = 0u64;
    let mut recorder: Option<FfmpegRecorder> = None;
    let label = format!("{}-{}", info.index, info.short_name());
    let vision = (!env_flag("CAM4U_DISABLE_VISION")).then(|| VisionWorker::new(label.clone()));
    let mut profiler = PreviewProfiler::from_env(label);

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let loop_started = Instant::now();

        while let Ok(command) = recording_rx.try_recv() {
            match command {
                CameraCommand::StartRecording(path) => {
                    if let Some(mut previous) = recorder.take() {
                        let _ = previous.finalize();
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
                            log::error!(
                                "camera {}: failed to start recording {}: {error}",
                                info.name,
                                path.display()
                            );
                            publisher.set_recording(RecordingState::Error(format!(
                                "failed to start recording: {error}"
                            )));
                        }
                    }
                }
                CameraCommand::StopRecording => {
                    if let Some(mut active) = recorder.take() {
                        match active.finalize() {
                            Ok(summary) => {
                                log::info!(
                                    "camera {}: recording saved to {} ({} frames, {} dropped, {:.1}s, {:.1} MB)",
                                    info.name,
                                    summary.path.display(),
                                    summary.frames,
                                    summary.dropped,
                                    summary.duration.as_secs_f32(),
                                    summary.bytes as f64 / 1_048_576.0
                                );
                                publisher.set_recording(RecordingState::Idle);
                            }
                            Err(error) => {
                                log::error!(
                                    "camera {}: failed to finalize recording: {error}",
                                    info.name
                                );
                                publisher.set_recording(RecordingState::Error(format!(
                                    "failed to finalize recording: {error}"
                                )));
                            }
                        }
                    } else {
                        publisher.set_recording(RecordingState::Idle);
                    }
                }
                CameraCommand::SetFormat(requested) => {
                    if let Some(mut active) = recorder.take() {
                        let _ = active.finalize();
                        publisher.set_recording(RecordingState::Idle);
                    }

                    if let Err(error) = camera.stop_stream() {
                        log::warn!(
                            "camera {}: failed to stop stream before format change: {error}",
                            info.name
                        );
                    }

                    let Some(camera_format) = to_camera_format(&requested) else {
                        log::error!("camera {}: unsupported format {requested}", info.name);
                        if let Err(error) = camera.open_stream() {
                            return Err(anyhow!("restore stream after invalid format: {error}"));
                        }
                        continue;
                    };

                    let formats = [camera_format.format()];
                    let request = RequestedFormat::with_formats(
                        RequestedFormatType::Exact(camera_format),
                        &formats,
                    );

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
                                capabilities = Arc::new(read_capabilities(&mut camera));
                                publisher.set_capabilities(Arc::clone(&capabilities));
                            }
                            Err(error) => {
                                return Err(anyhow!("reopen stream after format change: {error}"));
                            }
                        },
                        Err(error) => {
                            log::error!(
                                "camera {}: failed to set format {requested}: {error}",
                                info.name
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
                    for (id, value) in defaults {
                        if let Err(error) = camera
                            .set_camera_control(to_known_control(id), to_control_setter(value))
                        {
                            log::warn!(
                                "camera {}: failed to reset control {id:?}: {error}",
                                info.name
                            );
                        }
                    }
                    capabilities = Arc::new(read_capabilities(&mut camera));
                    publisher.set_capabilities(Arc::clone(&capabilities));
                }
                CameraCommand::SetControl { id, value } => {
                    let nokhwa_id = to_known_control(id);
                    if let Err(error) =
                        camera.set_camera_control(nokhwa_id, to_control_setter(value))
                    {
                        log::error!(
                            "camera {}: failed to set control {id:?}: {error}",
                            info.name
                        );
                    }

                    if let Ok(control) = camera.camera_control(nokhwa_id)
                        && let Some(info) = from_camera_control(&control)
                    {
                        let active = Arc::make_mut(&mut capabilities);
                        if let Some(existing) =
                            active.controls.iter_mut().find(|item| item.id == id)
                        {
                            *existing = info;
                        }
                        publisher.set_capabilities(Arc::clone(&capabilities));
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
        let mjpeg =
            (frame_format == FrameFormat::MJPEG).then(|| decode::mjpeg_payload(buffer.buffer()));
        let mut decoded = match frame_format {
            FrameFormat::MJPEG => decode::decode_mjpeg(buffer.buffer())?,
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
            && let Err(error) = active.push_frame(mjpeg.unwrap_or(buffer.buffer()), &decoded.pixels)
        {
            log::error!("camera {}: recording failed: {error:#}", info.name);
            publisher.set_recording(RecordingState::Error(format!("recording failed: {error}")));
            recorder = None;
        }

        frame_count += 1;
        let mut frame = Frame {
            width: decoded.width,
            height: decoded.height,
            pixels: decoded.pixels,
            capture_fps: fps_meter.tick(),
            detections: Vec::new(),
        };

        // 分析走独立线程，队列容量为 1；解码/识别慢时只丢分析帧，不拖慢取帧。
        // 隔帧提交即可满足「实时圈出」，同时把 CPU 开销控制在可接受范围。
        let vision_started = Instant::now();
        if let Some(vision) = &vision {
            if frame_count == 1 || frame_count.is_multiple_of(2) {
                vision.submit(&frame);
            }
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
