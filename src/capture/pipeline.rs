//! 单个相机的采集线程：nokhwa 取帧、解码、发布和录像。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver as CommandReceiver;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use nokhwa::Buffer;
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{FrameFormat, Resolution};

use super::CameraCommand;
use super::decode;
use super::fps::FpsMeter;
use super::frame_size::expected_frame_size;
use super::nokhwa::{
    exact_request, from_camera_control, from_camera_format, open_camera, probe_capabilities,
    read_capabilities, to_camera_format, to_control_setter, to_known_control,
};
use super::profile::PreviewProfiler;
use super::recording::FfmpegRecorder;
use super::session::FramePublisher;
use crate::domain::camera::{
    CameraCapabilities, CameraInfo, CameraStatus, PixelFormat, StreamFormat,
};
use crate::domain::detection::{ScanFormats, empty_detections};
use crate::domain::error::{CaptureError, Issue};
use crate::domain::frame::{Frame, swap_red_blue};
use crate::domain::recording::RecordingState;
use crate::platform::CameraMetrics;
use crate::util::{env_flag, format_bytes, panic_message};
use crate::vision::VisionWorker;
use rust_i18n::t;

/// 连续解码失败达到这个时长才结束采集线程。
///
/// 只针对“非空但解不开”的帧：设备空占位帧代表没有输入信号，是采集卡的
/// 正常状态，不能因此停流。用时间而不是帧数判断，避免低帧率相机要等很久。
const DECODE_FAILURE_TIMEOUT: Duration = Duration::from_secs(15);
/// 连续解码失败达到这个数量才可能判定为持续故障，避免一帧坏帧就停流。
const DECODE_FAILURE_MIN_FRAMES: u64 = 10;
/// 没有有效画面约 2 秒后提示用户一次。
const NO_PICTURE_NOTICE_AFTER: Duration = Duration::from_secs(2);
/// 两次“没有画面”提示之间至少间隔 30 秒。
///
/// 间歇性有效帧会不断重置“没有画面”的计时；没有冷却时，这种流每 2 秒就会
/// 重新弹一次通知。
const NO_PICTURE_NOTICE_COOLDOWN: Duration = Duration::from_secs(30);

/// 采集循环里需要跨 panic 边界保留的状态。
///
/// 录像必须在 `catch_unwind` 之外收尾：否则相机掉线/线程 panic 时，
/// `FfmpegRecorder` 会在 Drop 里静默结束，用户既看不到已保存的文件，
/// 也看不到失败原因。扫码码制与录像属于同一条循环的可变状态，一起放置。
struct CaptureRuntime {
    scan_formats: ScanFormats,
    recorder: Option<FfmpegRecorder>,
}

/// 采集线程的帧健康度：区分偶发坏帧、设备空帧和持续解码故障。
///
/// - 空帧（设备占位帧）永不致命：没有 HDMI 信号时采集卡就是这种状态，
///   保持连接才能等信号恢复后自动出图；
/// - 解码失败连续超过 [`DECODE_FAILURE_TIMEOUT`] 才结束线程；
/// - 提示按“距上次有效画面”的时间触发，并带冷却，避免混合坏帧刷屏。
#[derive(Debug, Default)]
struct FrameHealth {
    /// 距离最近一次成功解码的时间；有效帧会清空。
    no_valid_since: Option<Instant>,
    /// 自上次有效帧以来的坏帧总数（空帧 + 解码失败）。
    bad_frames: u64,
    /// 连续空帧数，仅用于日志。
    empty_frames: u64,
    /// 连续解码失败数；空帧会打断它（用于提示和日志）。
    decode_failures: u64,
    /// 自上次有效帧以来的解码失败总数；空帧不会打断它。
    ///
    /// 用来识别“空帧 + 坏帧混合”的故障流：既不能让无信号卡（只有空帧）
    /// 停流，也不能让混合流永远停在 Streaming、没有有效画面。
    decode_failures_since_valid: u64,
    /// 当前这段“没有画面”是否已经提示过。
    notice_sent: bool,
    /// 上一次提示时间；有效帧不会重置，用于跨多段坏帧冷却。
    last_notice_at: Option<Instant>,
}

/// 触发提示的坏帧类型，用于选择文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BadFrameKind {
    Empty,
    Decode,
}

/// 处理一帧坏帧后的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameHealthEvent {
    /// 需要向用户提示的坏帧类型；同一段“没有画面”最多提示一次。
    notice: Option<BadFrameKind>,
    /// 是否已经持续解码失败，需要结束采集线程。
    fatal: bool,
}

impl FrameHealth {
    /// 清空统计，但保留提示冷却时间。
    fn reset(&mut self) {
        let last_notice_at = self.last_notice_at;
        *self = Self {
            last_notice_at,
            ..Self::default()
        };
    }

    /// 成功解码一帧：坏帧统计清零，但保留提示冷却时间。
    fn on_valid(&mut self) {
        self.no_valid_since = None;
        self.bad_frames = 0;
        self.empty_frames = 0;
        self.decode_failures = 0;
        self.decode_failures_since_valid = 0;
        self.notice_sent = false;
    }

    /// 一帧设备空帧（有数据但没有图像内容）。
    fn on_empty(&mut self, now: Instant) -> FrameHealthEvent {
        // 空帧说明采集链路仍然活着，只是没有画面；它不应该累积“连续解码失败”，
        // 但也不重置“自上次有效帧以来的解码失败数”（混合流仍要能判故障）。
        self.decode_failures = 0;
        self.empty_frames += 1;
        self.record_bad_frame(now, BadFrameKind::Empty)
    }

    /// 一帧解码失败（数据损坏、截断或格式不兼容）。
    fn on_decode_failure(&mut self, now: Instant) -> FrameHealthEvent {
        // 解码失败说明采集链路还在推进，但这一帧没有画面；清掉空帧连续计数。
        self.empty_frames = 0;
        self.decode_failures += 1;
        self.decode_failures_since_valid += 1;
        let event = self.record_bad_frame(now, BadFrameKind::Decode);
        let since = self.no_valid_since.unwrap_or(now);
        let fatal = self.decode_failures_since_valid >= DECODE_FAILURE_MIN_FRAMES
            && now.saturating_duration_since(since) >= DECODE_FAILURE_TIMEOUT;
        FrameHealthEvent { fatal, ..event }
    }

    fn record_bad_frame(&mut self, now: Instant, kind: BadFrameKind) -> FrameHealthEvent {
        self.bad_frames += 1;
        let since = *self.no_valid_since.get_or_insert(now);
        let due = now.saturating_duration_since(since) >= NO_PICTURE_NOTICE_AFTER;
        let cooled = self
            .last_notice_at
            .is_none_or(|at| now.saturating_duration_since(at) >= NO_PICTURE_NOTICE_COOLDOWN);
        let notice = if !self.notice_sent && due && cooled {
            self.notice_sent = true;
            self.last_notice_at = Some(now);
            Some(kind)
        } else {
            None
        };
        FrameHealthEvent {
            notice,
            fatal: false,
        }
    }

    /// 自上次有效帧以来累计的坏帧数（用于结束线程时的日志）。
    fn bad_frames(&self) -> u64 {
        self.bad_frames
    }
}

pub(super) fn run(
    info: CameraInfo,
    publisher: FramePublisher,
    stop: Arc<AtomicBool>,
    recording_rx: CommandReceiver<CameraCommand>,
    scan_formats: ScanFormats,
    preferred: Option<StreamFormat>,
    metrics: Arc<CameraMetrics>,
) {
    // 录像归属采集线程之外：正常停止、取帧错误和 panic 退出都要让录像到达
    // 可上报的终态，而不是在 Drop 里静默收尾。
    let mut runtime = CaptureRuntime {
        scan_formats,
        recorder: None,
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        capture_loop(
            &info,
            &publisher,
            &stop,
            recording_rx,
            preferred,
            &metrics,
            &mut runtime,
        )
    }));

    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) if !stop.load(Ordering::Relaxed) => {
            // 录像会在函数末尾统一收尾（成功置 Idle，失败置 Error）。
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
            // 采集线程已经退出：控制项无法写回，清掉以免设置面板看起来可用。
            publisher.clear_controls();
            // 致命错误只通过 CameraStatus 传递，避免磁贴和通知面板重复展示同一条错误。
            publisher.set_status(CameraStatus::Error(issue));
        }
        Ok(Err(error)) => {
            log::debug!(
                "camera {}: capture stopped during shutdown: {error:#}",
                info.name
            );
        }
        Err(payload) if !stop.load(Ordering::Relaxed) => {
            let detail = panic_message(payload.as_ref());
            let issue = Issue::error(
                t!("capture.thread_exited", camera = info.short_name()),
                detail,
            )
            .with_hint(t!("capture.thread_exited_hint"));
            issue.log();
            publisher.clear_controls();
            publisher.set_status(CameraStatus::Error(issue));
        }
        Err(payload) => {
            log::debug!(
                "camera {}: capture thread panicked during shutdown: {}",
                info.name,
                panic_message(payload.as_ref())
            );
        }
    }

    // 统一收尾：成功置 Idle，失败置 Error；此时相机状态已经确定。
    finish_leftover_recording(runtime.recorder.take(), &publisher, &info);
}

/// 记录一条非致命错误，同时同步给 UI。
///
/// 日志和界面使用同一份 `Issue`，避免两边对同一个错误有不同描述。
fn report(publisher: &FramePublisher, issue: Issue) {
    issue.log();
    publisher.report_issue(issue);
}

/// 把一帧坏帧转换成用户提示；空帧和解码失败使用不同文案。
fn report_bad_frame(
    publisher: &FramePublisher,
    camera: &str,
    kind: BadFrameKind,
    frame_format: FrameFormat,
    error: Option<&anyhow::Error>,
) {
    let issue = match kind {
        BadFrameKind::Empty => Issue::warning(
            t!("capture.empty_frames", camera = camera),
            t!("capture.empty_frames_detail", format = frame_format),
        )
        .with_hint(t!("capture.empty_frames_hint")),
        BadFrameKind::Decode => Issue::warning(
            t!("capture.frame_decode_failed", camera = camera),
            t!(
                "capture.frame_decode_failed_detail",
                error = error.map(|error| format!("{error:#}")).unwrap_or_default()
            ),
        )
        .with_hint(t!("capture.frame_decode_failed_hint")),
    };
    report(publisher, issue);
}

/// 把一帧设备缓冲解码成 BGRA。
///
/// MJPEG / YUYV 走本项目的高速路径；其他格式由 nokhwa 通用解码器处理。
/// 调用方负责决定解码失败时是跳过还是结束采集。
fn decode_frame(
    frame_format: FrameFormat,
    buffer: &Buffer,
    mjpeg_payload: Option<&[u8]>,
    resolution: Resolution,
) -> Result<decode::DecodedFrame> {
    match frame_format {
        FrameFormat::MJPEG => {
            let Some(payload) = mjpeg_payload else {
                return Err(anyhow!("MJPEG frame has no payload"));
            };
            decode::decode_mjpeg(payload)
        }
        FrameFormat::YUYV => {
            decode::decode_yuyv(buffer.buffer(), resolution.width_x, resolution.height_y)
        }
        _ => {
            let data = buffer.buffer();
            let needed = expected_frame_size(frame_format, resolution.width_x, resolution.height_y)
                .map_or(data.len(), |expected| expected.min(data.len()));
            let normalized = Buffer::new(resolution, &data[..needed], frame_format);
            let image = normalized
                .decode_image::<RgbAFormat>()
                .map_err(|error| anyhow!("decode {frame_format}: {error}"))?;
            let (width, height) = image.dimensions();
            let mut pixels = image.into_raw();
            swap_red_blue(&mut pixels);
            Ok(decode::DecodedFrame {
                width,
                height,
                pixels,
            })
        }
    }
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
    preferred: Option<StreamFormat>,
    metrics: &CameraMetrics,
    runtime: &mut CaptureRuntime,
) -> Result<()> {
    let (mut camera, mut format) = match open_camera(info, preferred) {
        Ok(opened) => opened,
        Err(error) => {
            // 打不开时也把设备支持的格式发给 UI：带宽不足是最常见的失败原因，
            // 用户需要能先选一个更小的分辨率/帧率，再点击重试或直接由选择触发重试。
            // 关闭中不再探测，避免退出时多打开一次设备。
            if !stop.load(Ordering::Relaxed)
                && let Some(capabilities) = probe_capabilities(info, preferred)
            {
                publisher.set_capabilities(Arc::new(capabilities));
            }
            return Err(anyhow::Error::from(error));
        }
    };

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
    let mut frame_health = FrameHealth::default();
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
                    if let Some(previous) = runtime.recorder.take()
                        && let Err(error) = finish_recording(previous, publisher, info)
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
                            runtime.recorder = Some(created);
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
                    if let Some(active) = runtime.recorder.take() {
                        match finish_recording(active, publisher, info) {
                            Ok(()) => publisher.set_recording(RecordingState::Idle),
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
                    runtime.scan_formats = requested;
                    if let Some(vision) = &vision {
                        vision.clear();
                    }
                }
                CameraCommand::SetFormat(requested) => {
                    match runtime.recorder.take() {
                        Some(active) => match finish_recording(active, publisher, info) {
                            Ok(()) => publisher.set_recording(RecordingState::Idle),
                            Err(error) => {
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
                                // 收尾失败的文件可能未封装/已损坏，磁贴不能显示正常 Idle。
                                publisher.set_recording(RecordingState::Error);
                            }
                        },
                        None => publisher.set_recording(RecordingState::Idle),
                    }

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
                                // 新格式是新的视频流，健康度统计从零开始。
                                frame_health.reset();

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
                                // 恢复旧格式后同样从新流开始统计。
                                frame_health.reset();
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
                            frame_health.reset();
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

        // 空 MJPEG 帧是设备用来补齐上报帧率的占位数据，不是坏帧：
        // 跳过即可，既不发布画面，也不计入帧率。没有输入信号时采集卡会一直
        // 发送空帧，因此这里只提示、不停流，等信号恢复后自动继续出图。
        if let Some(payload) = mjpeg_payload
            && decode::is_empty_mjpeg(payload)
        {
            let event = frame_health.on_empty(Instant::now());
            if let Some(kind) = event.notice {
                log::debug!(
                    "camera {}: no picture after {} empty frames ({frame_format})",
                    info.name,
                    frame_health.empty_frames
                );
                report_bad_frame(publisher, info.short_name(), kind, frame_format, None);
            }
            continue;
        }

        let decoded = match decode_frame(frame_format, &buffer, mjpeg_payload, resolution) {
            Ok(decoded) => {
                frame_health.on_valid();
                decoded
            }
            Err(error) => {
                let event = frame_health.on_decode_failure(Instant::now());
                if event.notice.is_some() || frame_health.decode_failures == 1 {
                    log::debug!(
                        "camera {}: skipped undecodable {frame_format} frame #{}: {error:#}",
                        info.name,
                        frame_health.decode_failures
                    );
                }
                if let Some(kind) = event.notice {
                    report_bad_frame(
                        publisher,
                        info.short_name(),
                        kind,
                        frame_format,
                        Some(&error),
                    );
                }
                if event.fatal {
                    return Err(CaptureError::camera(
                        info.short_name().to_string(),
                        format!(
                            "no decodable {frame_format} frame for {}s ({} bad frames): {error:#}",
                            DECODE_FAILURE_TIMEOUT.as_secs(),
                            frame_health.bad_frames()
                        ),
                    )
                    .into());
                }
                continue;
            }
        };
        let decode_elapsed = decode_started.elapsed();
        let capture_fps = fps_meter.tick();
        let frame = Frame::from_bgra(decoded.width, decoded.height, decoded.pixels, capture_fps);
        frame_count += 1;

        if let Some(active) = runtime.recorder.as_mut()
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
            // 中断错误已经上报；这里只回收进程并尽量保留已写入的文件，
            // 不再重复发「空录像」或「未收尾」通知，状态保持 Error。
            salvage_interrupted_recording(runtime.recorder.take(), publisher, info);
            publisher.set_recording(RecordingState::Error);
        }

        // 分析走独立线程，队列容量为 1；采集线程按 10Hz 提交，工作线程忙时直接
        // 跳过准备，保证尽量用最新画面识别，同时不拖慢取帧。
        let vision_started = Instant::now();
        let detections = if let Some(vision) = &vision
            && !runtime.scan_formats.is_empty()
        {
            vision.submit(&frame, runtime.scan_formats);
            if let Some(error) = vision.take_error() {
                report(
                    publisher,
                    Issue::warning(
                        t!("capture.vision_failed", camera = info.short_name()),
                        t!("capture.vision_failed_detail", error = error),
                    )
                    .with_hint(t!("capture.vision_failed_hint")),
                );
            }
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

/// 写入过程中已经上报 `recording_interrupted`：静默回收进程，已写入的帧尽量保留。
fn salvage_interrupted_recording(
    recorder: Option<FfmpegRecorder>,
    publisher: &FramePublisher,
    info: &CameraInfo,
) {
    let Some(active) = recorder else {
        return;
    };
    if active.frames() == 0 {
        active.discard();
        return;
    }
    if let Err(error) = finish_recording(active, publisher, info) {
        log::debug!(
            "camera {}: interrupted recording could not be finalized: {error:#}",
            info.name
        );
    }
}

/// 采集线程退出时仍有录像在写：统一收尾并上报，避免用户数据静默结束。
fn finish_leftover_recording(
    recorder: Option<FfmpegRecorder>,
    publisher: &FramePublisher,
    info: &CameraInfo,
) {
    let Some(active) = recorder else {
        return;
    };
    match finish_recording(active, publisher, info) {
        Ok(()) => publisher.set_recording(RecordingState::Idle),
        Err(error) => {
            report(
                publisher,
                Issue::warning(
                    t!("capture.recording_unfinalized", camera = info.short_name()),
                    error.to_string(),
                )
                .with_hint(t!("capture.recording_unfinalized_hint")),
            );
            // 收尾失败时保留 Error，避免磁贴看起来像正常结束。
            publisher.set_recording(RecordingState::Error);
        }
    }
}

/// 收尾一段录像：成功时记录日志并把结果交给 UI，失败时由调用方按场景提示。
fn finish_recording(
    mut active: FfmpegRecorder,
    publisher: &FramePublisher,
    info: &CameraInfo,
) -> std::io::Result<()> {
    if active.frames() == 0 {
        // 快速开始/停止（或队列一直满）时 ffmpeg 收不到任何帧。它会以
        // "Output file does not contain any stream" 失败；这里提前丢弃，
        // 给用户一条准确的提示，而不是内部错误。
        let path = active.path().to_path_buf();
        active.discard();
        log::info!(
            "camera {}: discarded empty recording {}",
            info.name,
            path.display()
        );
        report(
            publisher,
            Issue::warning(
                t!("capture.recording_empty", camera = info.short_name()),
                t!(
                    "capture.recording_empty_detail",
                    path = path.display().to_string()
                ),
            )
            .with_hint(t!("capture.recording_empty_hint")),
        );
        return Ok(());
    }
    let summary = active.finalize()?;
    log::info!(
        "camera {}: recording saved to {} ({} frames, {} dropped, {:.1}s, {})",
        info.name,
        summary.path.display(),
        summary.frames,
        summary.dropped,
        summary.duration.as_secs_f32(),
        format_bytes(summary.bytes)
    );
    // 成功收尾才报告；失败分支用 Issue 通知，避免同时弹两条。
    publisher.report_recording_saved(summary);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 按固定间隔喂坏帧，返回（提示类型列表, 是否致命）。
    fn feed(
        health: &mut FrameHealth,
        start: Instant,
        total: Duration,
        step: Duration,
        empty: bool,
    ) -> (Vec<BadFrameKind>, bool) {
        let mut notices = Vec::new();
        let mut fatal = false;
        let mut t = Duration::ZERO;
        while t <= total {
            let event = if empty {
                health.on_empty(start + t)
            } else {
                health.on_decode_failure(start + t)
            };
            if let Some(kind) = event.notice {
                notices.push(kind);
            }
            fatal |= event.fatal;
            t += step;
        }
        (notices, fatal)
    }

    #[test]
    fn placeholder_only_stream_stays_open_and_notifies_once() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        // 没有 HDMI 信号时采集卡会持续发送空帧：必须保持连接，等信号恢复。
        let (notices, fatal) = feed(
            &mut health,
            start,
            Duration::from_secs(120),
            Duration::from_secs(1),
            true,
        );

        assert_eq!(notices, vec![BadFrameKind::Empty]);
        assert!(!fatal, "placeholder-only stream must not stop the camera");
    }

    #[test]
    fn alternating_valid_and_empty_never_notifies_or_stops() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let mut notices = Vec::new();
        let mut fatal = false;

        // MS2109 1080p@60 的真实形态：有效帧与空帧交替。
        for i in 0..240u64 {
            let at = start + Duration::from_millis(i * 500);
            let empty = health.on_empty(at);
            notices.extend(empty.notice);
            fatal |= empty.fatal;

            health.on_valid();
        }

        assert!(notices.is_empty());
        assert!(!fatal);
    }

    #[test]
    fn intermittent_valid_frames_do_not_repeat_notifications() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let mut notices = Vec::new();

        notices.extend(
            feed(
                &mut health,
                start,
                Duration::from_secs(2),
                Duration::from_secs(1),
                true,
            )
            .0,
        );
        health.on_valid();

        // 3 秒后再坏：已经过了 2 秒阈值，但仍在 30 秒冷却内。
        notices.extend(
            feed(
                &mut health,
                start + Duration::from_secs(3),
                Duration::from_secs(2),
                Duration::from_secs(1),
                true,
            )
            .0,
        );
        health.on_valid();

        // 冷却结束后再次坏帧，才允许第二次提示。
        notices.extend(
            feed(
                &mut health,
                start + Duration::from_secs(40),
                Duration::from_secs(2),
                Duration::from_secs(1),
                true,
            )
            .0,
        );

        assert_eq!(
            notices,
            vec![BadFrameKind::Empty, BadFrameKind::Empty],
            "notifications must be rate limited across intermittent valid frames"
        );
    }

    #[test]
    fn mixed_empty_and_corrupt_frames_notify_then_stop() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let mut notices = Vec::new();
        let mut fatal = false;

        for i in 0..120u64 {
            let at = start + Duration::from_millis(i * 500);
            let event = if i % 2 == 0 {
                health.on_empty(at)
            } else {
                health.on_decode_failure(at)
            };
            if let Some(kind) = event.notice {
                notices.push(kind);
            }
            fatal |= event.fatal;
        }

        // 混合坏帧既要提示，也不能因为空帧打断“连续解码失败”而永远停不下来。
        assert!(!notices.is_empty());
        assert!(fatal);
    }

    #[test]
    fn decode_failures_within_the_grace_period_do_not_stop() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let (_, fatal) = feed(
            &mut health,
            start,
            Duration::from_secs(2),
            Duration::from_millis(100),
            false,
        );

        assert!(
            !fatal,
            "10+ failures alone must not stop before the timeout"
        );
    }

    #[test]
    fn format_switch_reset_keeps_the_notice_cooldown() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let (notices, _) = feed(
            &mut health,
            start,
            Duration::from_secs(2),
            Duration::from_secs(1),
            true,
        );
        assert_eq!(notices, vec![BadFrameKind::Empty]);

        health.reset();
        let (notices, _) = feed(
            &mut health,
            start + Duration::from_secs(3),
            Duration::from_secs(2),
            Duration::from_secs(1),
            true,
        );
        assert!(
            notices.is_empty(),
            "a format switch must not bypass the notification cooldown"
        );
    }

    #[test]
    fn sustained_decode_failures_stop_after_timeout() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        let (_, fatal) = feed(
            &mut health,
            start,
            Duration::from_secs(20),
            Duration::from_millis(500),
            false,
        );

        assert!(fatal, "a stream of undecodable frames must eventually fail");
    }

    #[test]
    fn fewer_than_the_minimum_bad_frames_never_stops() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        for i in 0..3u64 {
            health.on_decode_failure(start + Duration::from_secs(i * 100));
        }
        assert!(
            !health
                .on_decode_failure(start + Duration::from_secs(300))
                .fatal
        );
    }

    #[test]
    fn valid_frame_clears_bad_counters() {
        let start = Instant::now();
        let mut health = FrameHealth::default();
        for i in 0..5u64 {
            health.on_decode_failure(start + Duration::from_secs(i));
        }
        health.on_valid();

        assert_eq!(health.bad_frames(), 0);
        assert!(health.no_valid_since.is_none());
        assert_eq!(health.decode_failures, 0);
        assert_eq!(health.decode_failures_since_valid, 0);
    }
}
