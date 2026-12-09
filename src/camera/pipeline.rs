//! 单个相机的采集线程：打开设备、协商格式、循环取帧并解码。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver as CommandReceiver;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use libc::POLLIN;
use v4l::Format;
use v4l::buffer::Type;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::CaptureStream;
use v4l::prelude::Device;
use v4l::video::Capture;
use v4l::video::capture::Parameters;

use super::decode;
use super::format::{self, CaptureLimits};
use super::recording::{FfmpegRecorder, RecordingCommand, RecordingState};
use super::session::FramePublisher;
use super::{CameraInfo, CameraStatus, Frame, PixelFormat, StreamInfo};

/// 等待首帧的时间；首帧超时说明设备状态异常，直接报错交给 UI 重试。
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(2);
/// 正常运行时每次 poll 的等待时间，用于定期检查停止标志。
const IDLE_POLL_MS: i32 = 100;
const BUFFER_COUNT: u32 = 4;

pub(super) fn run(
    info: CameraInfo,
    publisher: FramePublisher,
    stop: Arc<AtomicBool>,
    recording_rx: CommandReceiver<RecordingCommand>,
) {
    if let Err(error) = capture_loop(&info, &publisher, &stop, recording_rx) {
        // 主动停止（Drop）时不要把错误状态发给已经离开的 UI。
        if !stop.load(Ordering::Relaxed) {
            log::error!("camera {}: {error:#}", info.device.display());
            publisher.set_status(CameraStatus::Error(format!("{error:#}")));
        }
    }
}

fn capture_loop(
    info: &CameraInfo,
    publisher: &FramePublisher,
    stop: &AtomicBool,
    recording_rx: CommandReceiver<RecordingCommand>,
) -> Result<()> {
    let device = Device::with_path(&info.device)
        .with_context(|| format!("open {}", info.device.display()))?;

    let negotiated = format::negotiate(&device, &CaptureLimits::default())
        .with_context(|| format!("negotiate format for {}", info.device.display()))?;

    let requested = Format::new(
        negotiated.width,
        negotiated.height,
        negotiated.format.fourcc(),
    );
    let actual = device
        .set_format(&requested)
        .with_context(|| "apply capture format")?;
    let format = PixelFormat::from_fourcc(actual.fourcc).ok_or_else(|| {
        anyhow::anyhow!("driver selected unsupported pixel format {}", actual.fourcc)
    })?;

    // 尽量把帧率设置到协商值；部分驱动不支持该 ioctl，失败时沿用驱动默认值。
    let requested_fps = negotiated.fps.round().clamp(1.0, 240.0) as u32;
    if device
        .set_params(&Parameters::with_fps(requested_fps))
        .is_err()
    {
        log::debug!(
            "camera {}: driver does not support setting frame interval",
            info.device.display()
        );
    }

    let actual_fps = device
        .params()
        .ok()
        .map(|params| fraction_to_fps(params.interval))
        .filter(|fps| fps.is_finite() && *fps > 0.0)
        .unwrap_or(negotiated.fps);

    let mut stream = MmapStream::with_buffers(&device, Type::VideoCapture, BUFFER_COUNT)
        .with_context(|| "start V4L2 mmap stream")?;
    stream.set_timeout(FIRST_FRAME_TIMEOUT);
    let handle = device.handle();

    log::info!(
        "camera {} streaming {}x{} {} @ {:.0} fps",
        info.device.display(),
        actual.width,
        actual.height,
        format.as_str(),
        actual_fps
    );
    publisher.set_status(CameraStatus::Streaming(StreamInfo {
        width: actual.width,
        height: actual.height,
        format,
    }));

    let mut fps_meter = FpsMeter::default();
    let mut first_frame = true;
    let mut frame_count = 0u64;
    let mut recorder: Option<FfmpegRecorder> = None;

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        while let Ok(command) = recording_rx.try_recv() {
            match command {
                RecordingCommand::Start(path) => {
                    if let Some(mut previous) = recorder.take() {
                        let _ = previous.finalize();
                    }

                    match FfmpegRecorder::create(
                        &path,
                        format,
                        actual.width,
                        actual.height,
                        actual_fps,
                    ) {
                        Ok(created) => {
                            log::info!(
                                "camera {}: recording to {}",
                                info.device.display(),
                                path.display()
                            );
                            recorder = Some(created);
                            publisher.set_recording(RecordingState::Recording {
                                path,
                                started_at: Instant::now(),
                            });
                        }
                        Err(error) => {
                            log::error!(
                                "camera {}: failed to start recording {}: {error}",
                                info.device.display(),
                                path.display()
                            );
                            publisher.set_recording(RecordingState::Error(format!(
                                "failed to start recording: {error}"
                            )));
                        }
                    }
                }
                RecordingCommand::Stop => {
                    if let Some(mut active) = recorder.take() {
                        match active.finalize() {
                            Ok(summary) => {
                                log::info!(
                                    "camera {}: recording saved to {} ({} frames, {:.1}s, {:.1} MB)",
                                    info.device.display(),
                                    summary.path.display(),
                                    summary.frames,
                                    summary.duration.as_secs_f32(),
                                    summary.bytes as f64 / 1_048_576.0
                                );
                                publisher.set_recording(RecordingState::Idle);
                            }
                            Err(error) => {
                                log::error!(
                                    "camera {}: failed to finalize recording: {error}",
                                    info.device.display()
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
            }
        }

        // v4l 的 `next()` 内部会先入队上一次的 buffer 再阻塞等待新帧。
        // 如果它等到超时，内部索引状态会停在“已入队”的 buffer 上，
        // 再次调用就会重复入队并得到 EINVAL。因此这里自己先 poll 可读，
        // 保证 `next()` 不会在其内部超时；同时用短 poll 维持停止响应。
        if !first_frame {
            match handle.poll(POLLIN, IDLE_POLL_MS) {
                Ok(0) => continue,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("poll camera"),
            }
        }

        match stream.next() {
            Ok((buffer, metadata)) => {
                first_frame = false;
                let used = (metadata.bytesused as usize).min(buffer.len());
                if used == 0 {
                    continue;
                }

                match decode::decode(
                    &buffer[..used],
                    format,
                    actual.width,
                    actual.height,
                    actual.stride,
                ) {
                    Ok(decoded) => {
                        frame_count += 1;

                        if let Some(active) = recorder.as_mut()
                            && let Err(error) = active.push_frame(&buffer[..used], &decoded.pixels)
                        {
                            log::error!(
                                "camera {}: recording failed: {error:#}",
                                info.device.display()
                            );
                            publisher.set_recording(RecordingState::Error(format!(
                                "recording failed: {error:#}"
                            )));
                            recorder = None;
                        }

                        let mut frame = Frame {
                            width: decoded.width,
                            height: decoded.height,
                            pixels: decoded.pixels,
                            capture_fps: fps_meter.tick(),
                            detections: Vec::new(),
                        };
                        // 未来的 ROI / 条码分析阶段；当前返回空结果。
                        frame.detections = crate::vision::analyze(&frame);

                        if frame_count == 1 || frame_count.is_multiple_of(60) {
                            log::debug!(
                                "camera {}: published frame #{frame_count} ({}x{}, {:.1} fps)",
                                info.device.display(),
                                frame.width,
                                frame.height,
                                frame.capture_fps
                            );
                        }

                        publisher.publish(frame);
                    }
                    Err(error) => {
                        log::warn!(
                            "camera {}: dropping undecodable frame: {error:#}",
                            info.device.display()
                        );
                    }
                }
            }
            Err(error) => {
                // 首帧或运行中出错都不再继续复用同一个 stream，避免 V4L2
                // buffer 状态不一致；会话会进入 Error，用户可重试。
                if first_frame {
                    bail!("timed out or failed while waiting for the first frame: {error}");
                }
                return Err(error).context("read frame from device");
            }
        }
    }
}

fn fraction_to_fps(fraction: v4l::fraction::Fraction) -> f32 {
    if fraction.numerator == 0 {
        return 0.0;
    }
    fraction.denominator as f32 / fraction.numerator as f32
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
