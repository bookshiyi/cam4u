//! 单个相机的采集线程：nokhwa 取帧、解码、发布和录像。

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver as CommandReceiver;
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow};
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{
    CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use nokhwa::{Buffer, Camera};

use super::decode;
use super::recording::{FfmpegRecorder, RecordingState};
use super::session::FramePublisher;
use super::{
    CameraCapabilities, CameraCommand, CameraInfo, CameraStatus, ControlInfo, Frame, StreamInfo,
};

const PREFERRED_WIDTH: u32 = 1280;
const PREFERRED_HEIGHT: u32 = 720;
const PREFERRED_FPS: u32 = 30;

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

fn open_camera(index: &CameraIndex) -> Result<Camera> {
    let mut last_error = None;
    for format in [
        FrameFormat::MJPEG,
        FrameFormat::YUYV,
        FrameFormat::NV12,
        FrameFormat::GRAY,
        FrameFormat::RAWRGB,
        FrameFormat::RAWBGR,
    ] {
        let requested =
            RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(CameraFormat::new(
                Resolution::new(PREFERRED_WIDTH, PREFERRED_HEIGHT),
                format,
                PREFERRED_FPS,
            )));

        match Camera::new(index.clone(), requested) {
            Ok(camera) => return Ok(camera),
            Err(error) => last_error = Some(error),
        }
    }

    Err(anyhow!(
        "no supported camera format: {}",
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn capture_loop(
    info: &CameraInfo,
    publisher: &FramePublisher,
    stop: &AtomicBool,
    recording_rx: CommandReceiver<CameraCommand>,
) -> Result<()> {
    let mut camera =
        open_camera(&info.nokhwa_index).with_context(|| format!("open camera {}", info.name))?;

    let initial_format = camera.camera_format();
    let mut source_format = initial_format.format();
    let mut width = initial_format.resolution().width_x;
    let mut height = initial_format.resolution().height_y;
    let mut actual_fps = initial_format.frame_rate() as f32;

    camera
        .open_stream()
        .with_context(|| format!("open camera stream {}", info.name))?;

    log::info!(
        "camera {} streaming {}x{} {} @ {:.0} fps",
        info.name,
        width,
        height,
        source_format,
        actual_fps
    );
    publisher.set_status(CameraStatus::Streaming(StreamInfo {
        width,
        height,
        format: source_format.to_string(),
    }));

    let mut capabilities = Arc::new(read_capabilities(&mut camera));
    publisher.set_capabilities(Arc::clone(&capabilities));

    let mut fps_meter = FpsMeter::default();
    let mut frame_count = 0u64;
    let mut recorder: Option<FfmpegRecorder> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        while let Ok(command) = recording_rx.try_recv() {
            match command {
                CameraCommand::StartRecording(path) => {
                    if let Some(mut previous) = recorder.take() {
                        let _ = previous.finalize();
                    }

                    match FfmpegRecorder::create(
                        &path,
                        source_format == FrameFormat::MJPEG,
                        width,
                        height,
                        actual_fps,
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

                    let previous_format = camera.camera_format();
                    if let Err(error) = camera.stop_stream() {
                        log::warn!(
                            "camera {}: failed to stop stream before format change: {error}",
                            info.name
                        );
                    }

                    let formats = [requested.format()];
                    let request = RequestedFormat::with_formats(
                        RequestedFormatType::Exact(requested),
                        &formats,
                    );

                    match camera.set_camera_requset(request) {
                        Ok(updated) => match camera.open_stream() {
                            Ok(()) => {
                                source_format = updated.format();
                                width = updated.resolution().width_x;
                                height = updated.resolution().height_y;
                                actual_fps = updated.frame_rate() as f32;

                                log::info!(
                                    "camera {} streaming {}x{} {} @ {:.0} fps",
                                    info.name,
                                    width,
                                    height,
                                    source_format,
                                    actual_fps
                                );
                                publisher.set_status(CameraStatus::Streaming(StreamInfo {
                                    width,
                                    height,
                                    format: source_format.to_string(),
                                }));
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
                                    "restore stream after failed format change ({previous_format}): {reopen_error}"
                                ));
                            }
                        }
                    }
                }
                CameraCommand::SetControl { id, value } => {
                    if let Err(error) = camera.set_camera_control(id, value) {
                        log::error!(
                            "camera {}: failed to set control {id:?}: {error}",
                            info.name
                        );
                    }

                    if let Ok(control) = camera.camera_control(id)
                        && let Some(info) = ControlInfo::from_control(&control)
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

        let buffer = match camera.frame() {
            Ok(buffer) => buffer,
            Err(error) => {
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
                return Err(anyhow!("read frame: {error}"));
            }
        };

        let resolution = buffer.resolution();
        let frame_format = buffer.source_frame_format();
        let mjpeg =
            (frame_format == FrameFormat::MJPEG).then(|| decode::mjpeg_payload(buffer.buffer()));
        let decoded = match frame_format {
            FrameFormat::MJPEG => decode::decode_mjpeg(buffer.buffer())?,
            FrameFormat::YUYV => {
                decode::decode_yuyv(buffer.buffer(), resolution.width_x, resolution.height_y)?
            }
            _ => {
                let data = buffer.buffer();
                let needed = expected_frame_size(frame_format, resolution)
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
        frame.detections = crate::vision::analyze(&frame);

        if frame_count == 1 || frame_count.is_multiple_of(60) {
            log::debug!(
                "camera {}: published frame #{frame_count} ({}x{}, {:.1} fps)",
                info.name,
                frame.width,
                frame.height,
                frame.capture_fps
            );
        }

        publisher.publish(frame);
    }
}

fn read_capabilities(camera: &mut Camera) -> CameraCapabilities {
    let current = camera.camera_format();

    let mut best: BTreeMap<(u32, u32, String), CameraFormat> = BTreeMap::new();
    if let Ok(formats) = camera.compatible_camera_formats() {
        for candidate in formats {
            let key = (
                candidate.resolution().width_x,
                candidate.resolution().height_y,
                candidate.format().to_string(),
            );
            match best.get(&key) {
                Some(existing) if existing.frame_rate() >= candidate.frame_rate() => {}
                _ => {
                    best.insert(key, candidate);
                }
            }
        }
    }

    let mut formats: Vec<CameraFormat> = best.into_values().collect();
    formats.sort_by_key(|candidate| {
        (
            candidate.resolution().width_x * candidate.resolution().height_y,
            candidate.format().to_string(),
            candidate.frame_rate(),
        )
    });

    let mut controls = Vec::new();
    if let Ok(ids) = camera.supported_camera_controls() {
        for id in ids {
            if let Ok(control) = camera.camera_control(id)
                && let Some(info) = ControlInfo::from_control(&control)
            {
                controls.push(info);
            }
        }
    }

    CameraCapabilities {
        current,
        formats,
        controls,
    }
}

fn expected_frame_size(format: FrameFormat, resolution: Resolution) -> Option<usize> {
    let pixels = resolution.width_x as usize * resolution.height_y as usize;
    match format {
        FrameFormat::NV12 => Some(pixels * 3 / 2),
        FrameFormat::GRAY => Some(pixels),
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => Some(pixels * 3),
        FrameFormat::MJPEG | FrameFormat::YUYV => None,
    }
}

/// 平滑帧率统计，避免 UI 上的数字频繁跳动。
#[derive(Default)]
struct FpsMeter {
    last: Option<Instant>,
    fps: f32,
}

impl FpsMeter {
    fn tick(&mut self) -> f32 {
        let now = Instant::now();
        if let Some(last) = self.last {
            let delta = now.duration_since(last).as_secs_f32();
            if delta > 0.0 && delta < 2.0 {
                let instant = 1.0 / delta;
                self.fps = if self.fps == 0.0 {
                    instant
                } else {
                    self.fps * 0.85 + instant * 0.15
                };
            }
        }
        self.last = Some(now);
        self.fps
    }
}
