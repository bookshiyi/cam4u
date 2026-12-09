//! 单个相机磁贴：图像绘制、状态与检测叠加框。

use std::collections::VecDeque;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::chart::LineChart;
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    AnyElement, App, Bounds, Context, Corners, Hsla, ObjectFit, Pixels, RenderImage, SharedString,
    canvas, div, point, prelude::*, px, quad, size,
};
use image::{Frame as ImageFrame, RgbaImage};

use crate::app::Cam4uApp;
use crate::camera::{CameraInfo, CameraSnapshot, CameraStatus, RecordingState, StreamInfo};
use crate::metrics::CameraMetrics;
use crate::ui::theme;
use crate::vision::{Detection, DetectionKind, NormalizedRect};

/// 每个相机保留的历史采样点数（1 秒一个点，即最近一分钟）。
const HISTORY_LEN: usize = 60;

/// 一个时间点的资源采样。
#[derive(Clone, Copy)]
struct MetricSample {
    fps: f32,
    cpu: f32,
    ram_bytes: u64,
}

/// 相机磁贴的显示状态。
///
/// 采集会话由 [`Cam4uApp`] 持有，这里只保存 UI 需要的镜像数据。
pub struct CameraTile {
    pub info: CameraInfo,
    status: CameraStatus,
    image: Option<Arc<RenderImage>>,
    detections: Vec<Detection>,
    recording: RecordingState,
    capture_fps: f32,
    /// 采集线程的 CPU/内存指标；启动失败或占位磁贴为 `None`。
    metrics: Option<Arc<CameraMetrics>>,
    history: VecDeque<MetricSample>,
    cpu_percent: f32,
    memory_bytes: u64,
    show_metrics: bool,
}

impl CameraTile {
    pub fn new(info: CameraInfo, metrics: Option<Arc<CameraMetrics>>) -> Self {
        Self {
            info,
            status: CameraStatus::Connecting,
            image: None,
            detections: Vec::new(),
            recording: RecordingState::Idle,
            capture_fps: 0.0,
            metrics,
            history: VecDeque::with_capacity(HISTORY_LEN),
            cpu_percent: 0.0,
            memory_bytes: 0,
            show_metrics: false,
        }
    }

    /// 采集线程启动失败（例如线程创建失败）时使用的占位磁贴。
    pub fn failed(info: CameraInfo, message: String) -> Self {
        Self {
            status: CameraStatus::Error(message),
            ..Self::new(info, None)
        }
    }

    /// 采样一次该相机的 CPU/内存，并追加到历史曲线。
    pub fn sample_metrics(&mut self) {
        let Some(metrics) = self.metrics.as_ref() else {
            return;
        };

        metrics.sample_cpu();
        self.cpu_percent = metrics.cpu_percent();
        self.memory_bytes = metrics.memory_bytes();

        if !self.status.is_live() {
            return;
        }

        if self.history.len() >= HISTORY_LEN {
            self.history.pop_front();
        }
        self.history.push_back(MetricSample {
            fps: self.capture_fps,
            cpu: self.cpu_percent,
            ram_bytes: self.memory_bytes,
        });
    }

    pub fn toggle_metrics(&mut self) {
        self.show_metrics = !self.show_metrics;
    }

    pub fn status(&self) -> &CameraStatus {
        &self.status
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_recording()
    }

    pub fn image(&self) -> Option<Arc<RenderImage>> {
        self.image.clone()
    }

    pub fn has_image(&self) -> bool {
        self.image.is_some()
    }

    /// 应用采集线程发来的快照。
    ///
    /// 旧贴图会从 GPUI 的 sprite atlas 中移除，避免逐帧预览时显存持续增长。
    pub fn apply(&mut self, snapshot: CameraSnapshot, cx: &mut App) {
        self.status = snapshot.status;
        self.recording = snapshot.recording;

        let Some(frame) = snapshot.frame else {
            return;
        };

        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.pixels.len() != expected {
            log::warn!(
                "camera {}: invalid frame size {} (expected {expected})",
                self.info.device.display(),
                frame.pixels.len()
            );
            return;
        }

        let Some(buffer) = RgbaImage::from_raw(frame.width, frame.height, frame.pixels) else {
            return;
        };

        if let Some(previous) = self
            .image
            .replace(Arc::new(RenderImage::new(vec![ImageFrame::new(buffer)])))
        {
            cx.drop_image(previous, None);
        }

        self.capture_fps = frame.capture_fps;
        self.detections = frame.detections;
        log::trace!(
            "camera {}: applied frame {}x{} ({:.1} fps)",
            self.info.device.display(),
            frame.width,
            frame.height,
            frame.capture_fps
        );
    }

    /// 释放贴图资源（移除相机或重试相机时调用）。
    pub fn release(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
        self.detections.clear();
    }

    pub fn render(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let live = self.status.is_live();
        let device = self.info.device.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .rounded(px(theme::RADIUS))
            .overflow_hidden()
            .bg(theme::surface())
            .border_1()
            .border_color(if live {
                theme::border_live()
            } else {
                theme::border()
            })
            .child(
                div()
                    .id(SharedString::from(format!(
                        "surface-{}",
                        self.info.device.display()
                    )))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(gpui_kit::black())
                    .when(live, |element| {
                        element.cursor_pointer().on_click(
                            cx.listener(move |app, _, _, cx| app.toggle_focus_camera(&device, cx)),
                        )
                    })
                    .child(self.render_surface())
                    .child(self.render_badges())
                    .when(!self.detections.is_empty(), |element| {
                        element.child(self.render_detection_badge())
                    })
                    .when(!live, |element| element.child(self.render_overlay(cx))),
            )
            .when(self.show_metrics, |element| {
                element.child(self.render_metrics_panel())
            })
            .child(self.render_footer(cx))
            .into_any_element()
    }

    /// FPS / CPU / RAM 最近一分钟的曲线。
    fn render_metrics_panel(&self) -> AnyElement {
        let device = self.info.device.display().to_string();
        let data: Vec<(usize, MetricSample)> = self
            .history
            .iter()
            .enumerate()
            .map(|(index, sample)| (index, *sample))
            .collect();

        let panel = div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme::border());

        if data.len() < 2 {
            return panel
                .child(
                    div()
                        .h(px(64.0))
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_xs()
                        .text_color(theme::muted())
                        .child("Collecting samples…"),
                )
                .into_any_element();
        }

        panel
            .child(metric_card(
                "FPS",
                format!("{:.0}", self.capture_fps),
                theme::success().into(),
                data.clone(),
                metric_fps,
                None,
                format!("fps-chart-{device}"),
            ))
            .child(metric_card(
                "CPU",
                format!("{:.0}%", self.cpu_percent),
                theme::warning().into(),
                data.clone(),
                metric_cpu,
                Some((0.0, 100.0)),
                format!("cpu-chart-{device}"),
            ))
            .child(metric_card(
                "RAM",
                format_bytes(self.memory_bytes),
                theme::qr().into(),
                data,
                metric_ram,
                None,
                format!("ram-chart-{device}"),
            ))
            .into_any_element()
    }

    fn render_surface(&self) -> AnyElement {
        let image = self.image.clone();
        let detections = self.detections.clone();

        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let Some(image) = image.as_ref() else {
                    return;
                };

                // 画面按比例居中，叠加框使用同一组坐标，避免 letterbox 偏移。
                let image_bounds = ObjectFit::Contain.get_bounds(bounds, image.size(0));
                if let Err(error) = window.paint_image(
                    bounds,
                    image_bounds,
                    Corners::default(),
                    image.clone(),
                    0,
                    false,
                ) {
                    log::error!("failed to paint camera frame: {error:#}");
                }

                for detection in &detections {
                    let rect = detection_bounds(detection.rect, image_bounds);
                    window.paint_quad(quad(
                        rect,
                        px(2.0),
                        detection_color(detection.kind).opacity(0.12),
                        px(2.0),
                        detection_color(detection.kind),
                        Default::default(),
                    ));
                }
            },
        )
        .size_full()
        .into_any_element()
    }

    fn render_badges(&self) -> AnyElement {
        let status_tag = match &self.status {
            CameraStatus::Connecting => Tag::warning().child("CONNECTING"),
            CameraStatus::Streaming(_) => Tag::success().child("LIVE"),
            CameraStatus::Error(_) => Tag::danger().child("ERROR"),
        };

        let stats = self.stream_info().map(|stream| {
            format!(
                "{}×{} · {}",
                stream.width,
                stream.height,
                stream.format.as_str()
            )
        });

        let recording = match &self.recording {
            RecordingState::Recording { started_at, .. } => {
                let elapsed = started_at.elapsed().as_secs();
                Some(Tag::danger().rounded_full().child(format!(
                    "REC {:02}:{:02}",
                    elapsed / 60,
                    elapsed % 60
                )))
            }
            RecordingState::Error(_) => Some(Tag::danger().rounded_full().child("REC ERR")),
            RecordingState::Idle => None,
        };

        div()
            .absolute()
            .top_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .child(status_tag.rounded_full())
            .when_some(recording, |element, recording| element.child(recording))
            .when_some(stats, |element, stats| {
                element.child(Tag::secondary().rounded_full().child(stats))
            })
            .into_any_element()
    }

    fn render_overlay(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let is_error = self.status.is_error();
        let (title, detail) = match &self.status {
            CameraStatus::Connecting => ("Connecting", "Waiting for the first frame…".to_string()),
            CameraStatus::Error(message) => ("Camera unavailable", message.clone()),
            CameraStatus::Streaming(_) => ("", String::new()),
        };

        let device = self.info.device.clone();

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .px_6()
            .when(is_error, |element| element.bg(gpui_kit::rgba(0x0b0f14d9)))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(if is_error {
                        theme::danger()
                    } else {
                        theme::muted()
                    })
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .max_w(px(460.0))
                    .text_xs()
                    .text_color(theme::muted())
                    .text_ellipsis()
                    .child(SharedString::from(detail)),
            )
            .when(is_error, |element| {
                element.child(
                    Button::new(format!("retry-{}", self.info.device.display()))
                        .primary()
                        .small()
                        .label("Retry")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.retry_camera(&device, cx);
                        })),
                )
            })
            .into_any_element()
    }

    /// 未来接入条码/二维码后，在画面左下角展示识别结果。
    fn render_detection_badge(&self) -> AnyElement {
        let count = self.detections.len();
        let payload = self
            .detections
            .iter()
            .find_map(|detection| detection.payload.clone());

        div()
            .absolute()
            .bottom_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .child(
                Tag::info()
                    .rounded_full()
                    .child(format!("{count} detection(s)")),
            )
            .when_some(payload, |element, payload| {
                element.child(Tag::secondary().rounded_full().child(payload))
            })
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let device = self.info.device.display().to_string();
        let live = self.status.is_live();
        let has_image = self.image.is_some();
        let is_recording = self.recording.is_recording();

        let snapshot_device = self.info.device.clone();
        let record_device = self.info.device.clone();
        let metrics_device = self.info.device.clone();
        let metrics_shown = self.show_metrics;

        let mut record_button = Button::new(format!("record-{}", device))
            .xsmall()
            .label(if is_recording { "Stop" } else { "REC" })
            .disabled(!live)
            .tooltip(match &self.recording {
                RecordingState::Recording { path, .. } => {
                    format!("Stop recording\n{}", path.display())
                }
                RecordingState::Error(message) => format!("Recording error: {message}"),
                RecordingState::Idle => "Start recording".to_string(),
            });
        if is_recording {
            record_button = record_button.danger();
        }

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(self.info.short_name().to_string())),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .truncate()
                            .child(SharedString::from(device)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_none()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(SharedString::from(format!(
                                "{:.0} fps · {:.0}% · {}",
                                self.capture_fps,
                                self.cpu_percent,
                                format_bytes(self.memory_bytes)
                            ))),
                    )
                    .child(
                        Button::new(format!("metrics-{}", self.info.device.display()))
                            .xsmall()
                            .label(if metrics_shown { "Hide" } else { "Stats" })
                            .tooltip("Toggle CPU / memory charts")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.toggle_metrics(&metrics_device, cx);
                            })),
                    )
                    .child(
                        Button::new(format!("snapshot-{}", self.info.device.display()))
                            .xsmall()
                            .label("PNG")
                            .disabled(!has_image)
                            .tooltip("Save snapshot")
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.save_snapshot(&snapshot_device, window, cx);
                            })),
                    )
                    .child(record_button.on_click(cx.listener(move |app, _, _, cx| {
                        app.toggle_recording(&record_device, cx);
                    }))),
            )
            .into_any_element()
    }

    fn stream_info(&self) -> Option<StreamInfo> {
        match &self.status {
            CameraStatus::Streaming(stream) => Some(*stream),
            _ => None,
        }
    }
}

fn metric_card(
    title: &str,
    value: String,
    color: Hsla,
    data: Vec<(usize, MetricSample)>,
    value_fn: fn(&(usize, MetricSample)) -> f32,
    domain: Option<(f32, f32)>,
    id: String,
) -> AnyElement {
    let mut chart = LineChart::new(data)
        .id(id)
        .x(|(index, _)| index.to_string())
        .y(value_fn)
        .stroke(color)
        .linear()
        .x_axis(false)
        .grid(false)
        .interactive(false)
        .appear(false)
        .y_padding(2.0, 2.0);
    if let Some((min, max)) = domain {
        chart = chart.y_domain(min, max);
    }

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(SharedString::from(title.to_string())),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(color)
                        .child(SharedString::from(value)),
                ),
        )
        .child(div().h(px(48.0)).w_full().child(chart))
        .into_any_element()
}

fn metric_fps(sample: &(usize, MetricSample)) -> f32 {
    sample.1.fps
}

fn metric_cpu(sample: &(usize, MetricSample)) -> f32 {
    sample.1.cpu
}

fn metric_ram(sample: &(usize, MetricSample)) -> f32 {
    // 图表用 MB，避免大数值影响刻度。
    sample.1.ram_bytes as f32 / 1_048_576.0
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;

    if bytes >= GIB {
        format!("{:.1} GB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes / KIB)
    } else {
        format!("{} B", bytes as u64)
    }
}

fn detection_color(kind: DetectionKind) -> Hsla {
    match kind {
        DetectionKind::Roi => theme::warning().into(),
        DetectionKind::Barcode => theme::success().into(),
        DetectionKind::QrCode => theme::qr().into(),
    }
}

fn detection_bounds(rect: NormalizedRect, frame: Bounds<Pixels>) -> Bounds<Pixels> {
    let rect = rect.clamped();
    let origin = point(
        frame.origin.x + frame.size.width * rect.x,
        frame.origin.y + frame.size.height * rect.y,
    );
    let size = size(
        frame.size.width * rect.width,
        frame.size.height * rect.height,
    );
    Bounds { origin, size }
}
