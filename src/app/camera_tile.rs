//! 单个相机磁贴：图像绘制、状态与检测叠加框。

use std::collections::VecDeque;
use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, Context, Corners, Hsla, ObjectFit, PathBuilder, Pixels,
    RenderImage, SharedString, TextAlign, TextRun, Window, canvas, div, font as text_font, point,
    prelude::*, px, quad, size,
};
use image::{Frame as ImageFrame, RgbaImage};

use super::Cam4uApp;
use crate::capture::CameraSnapshot;
use crate::domain::camera::{CameraCapabilities, CameraInfo, CameraStatus, StreamInfo};
use crate::domain::detection::{Detection, NormalizedPoint, NormalizedRect};
use crate::domain::frame::Frame;
use crate::domain::recording::RecordingState;
use crate::platform::metrics::CameraMetrics;
use crate::ui::metrics::{MetricsPoint, chart_data, format_bytes, metric_card};
use crate::ui::theme;

/// 每个相机保留的历史采样点数（1 秒一个点，即最近一分钟）。
const HISTORY_LEN: usize = 60;

/// 相机磁贴的显示状态。
///
/// 采集会话由 [`Cam4uApp`] 持有，这里只保存 UI 需要的镜像数据。
pub struct CameraTile {
    pub info: CameraInfo,
    status: CameraStatus,
    image: Option<Arc<RenderImage>>,
    detections: Vec<Detection>,
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    capture_fps: f32,
    /// 采集线程的 CPU/内存指标；启动失败或占位磁贴为 `None`。
    metrics: Option<Arc<CameraMetrics>>,
    history: VecDeque<MetricsPoint>,
    cpu_percent: f32,
    gpu_percent: f32,
    gpu_available: bool,
    memory_bytes: u64,
    /// `None` 表示自动：网格里收起，聚焦视图里展开。
    show_metrics: Option<bool>,
    /// 单击延时确认用的令牌；双击时递增，取消待执行的单击动作。
    click_token: u64,
}

impl CameraTile {
    pub fn new(info: CameraInfo, metrics: Option<Arc<CameraMetrics>>) -> Self {
        Self {
            info,
            status: CameraStatus::Connecting,
            image: None,
            detections: Vec::new(),
            recording: RecordingState::Idle,
            capabilities: None,
            capture_fps: 0.0,
            metrics,
            history: VecDeque::with_capacity(HISTORY_LEN),
            cpu_percent: 0.0,
            gpu_percent: 0.0,
            gpu_available: false,
            memory_bytes: 0,
            // 网格里默认收起历史曲线，避免多相机/小窗口时压掉预览；
            // 进入单相机聚焦视图时会自动展开。
            show_metrics: None,
            click_token: 0,
        }
    }

    /// 采集线程启动失败（例如线程创建失败）时使用的占位磁贴。
    pub fn failed(info: CameraInfo, message: String) -> Self {
        Self {
            status: CameraStatus::Error(message),
            ..Self::new(info, None)
        }
    }

    /// 该相机在 GPU 分摊中的权重：分辨率 × 帧率。
    ///
    /// 进程级 GPU 占用无法直接拆分到相机，UI 按实际预览吞吐量分摊。
    pub fn gpu_weight(&self) -> f64 {
        if !self.status.is_live() {
            return 0.0;
        }
        let Some(stream) = self.stream_info() else {
            return 0.0;
        };
        (stream.width as f64) * (stream.height as f64) * (self.capture_fps.max(0.0) as f64)
    }

    /// 采样一次该相机的 CPU/GPU/内存，并追加到历史曲线。
    ///
    /// `gpu_share` 是进程 GPU 占用中分摊给这个相机的部分。
    pub fn sample_metrics(&mut self, gpu_share: Option<f32>) -> MetricsPoint {
        let Some(metrics) = self.metrics.as_ref() else {
            return MetricsPoint::default();
        };

        metrics.sample_cpu();
        self.cpu_percent = metrics.cpu_percent();
        self.memory_bytes = metrics.memory_bytes();
        self.gpu_percent = gpu_share.unwrap_or(0.0);
        self.gpu_available = gpu_share.is_some();

        let live = self.status.is_live();
        let sample = MetricsPoint {
            fps: if live { self.capture_fps } else { 0.0 },
            cpu: self.cpu_percent,
            gpu: self.gpu_percent,
            ram_bytes: self.memory_bytes,
            gpu_available: self.gpu_available,
        };

        if live {
            if self.history.len() >= HISTORY_LEN {
                self.history.pop_front();
            }
            self.history.push_back(sample);
        }

        sample
    }

    pub fn toggle_metrics(&mut self, auto_show: bool) {
        let shown = self.show_metrics.unwrap_or(auto_show);
        self.show_metrics = Some(!shown);
    }

    fn metrics_visible(&self, auto_show: bool) -> bool {
        self.metrics.is_some() && self.show_metrics.unwrap_or(auto_show)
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

    pub fn capabilities(&self) -> Option<&Arc<CameraCapabilities>> {
        self.capabilities.as_ref()
    }

    /// 应用采集线程发来的快照。
    ///
    /// 旧贴图会从 GPUI 的 sprite atlas 中移除，避免逐帧预览时显存持续增长。
    pub fn apply(&mut self, snapshot: CameraSnapshot, cx: &mut App) {
        self.status = snapshot.status;
        self.recording = snapshot.recording;
        self.capabilities = snapshot.capabilities;

        let Some(frame) = snapshot.frame else {
            return;
        };

        if !frame.has_valid_pixels() {
            log::warn!(
                "camera {}: invalid frame size {} (expected {:?})",
                self.info.id,
                frame.pixels.len(),
                Frame::expected_pixel_len(frame.width, frame.height)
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
            self.info.id,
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

    pub fn render(&self, cx: &mut Context<Cam4uApp>, auto_show_metrics: bool) -> AnyElement {
        let live = self.status.is_live();
        let device = self.info.id.clone();
        let metrics_visible = self.metrics_visible(auto_show_metrics);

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
                    .id(SharedString::from(format!("surface-{}", self.info.id)))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(gpui_kit::black())
                    .when(live, |element| {
                        element.cursor_pointer().on_click(cx.listener(
                            move |app, event: &ClickEvent, window, cx| {
                                app.handle_camera_click(&device, event.click_count(), window, cx);
                            },
                        ))
                    })
                    .child(self.render_surface())
                    .child(self.render_badges())
                    .when(!live, |element| element.child(self.render_overlay(cx))),
            )
            .when(metrics_visible, |element| {
                element.child(self.render_metrics_panel())
            })
            .child(self.render_footer(cx, metrics_visible))
            .into_any_element()
    }

    /// FPS / CPU / GPU / RAM 最近一分钟的曲线。
    fn render_metrics_panel(&self) -> AnyElement {
        let device = self.info.id.to_string();
        let fps_data = chart_data(&self.history, |point| point.fps);
        let cpu_data = chart_data(&self.history, |point| point.cpu);
        let gpu_data = chart_data(&self.history, |point| point.gpu);
        let ram_data = chart_data(&self.history, |point| point.ram_bytes as f32 / 1_048_576.0);

        let panel = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme::border());

        if self.history.len() < 2 {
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

        let gpu_value = if self.gpu_available {
            format!("~{:.1}%", self.gpu_percent)
        } else {
            "N/A".to_string()
        };

        panel
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(metric_card(
                        format!("fps-chart-{device}"),
                        "FPS",
                        format!("{:.0}", self.capture_fps),
                        theme::success().into(),
                        fps_data,
                        None,
                        36.0,
                    ))
                    .child(metric_card(
                        format!("cpu-chart-{device}"),
                        "CPU",
                        format!("{:.0}%", self.cpu_percent),
                        theme::warning().into(),
                        cpu_data,
                        Some((0.0, 100.0)),
                        36.0,
                    ))
                    .child(metric_card(
                        format!("gpu-chart-{device}"),
                        "GPU",
                        gpu_value,
                        theme::qr().into(),
                        gpu_data,
                        Some((0.0, 100.0)),
                        36.0,
                    ))
                    .child(metric_card(
                        format!("ram-chart-{device}"),
                        "RAM",
                        format_bytes(self.memory_bytes),
                        theme::memory().into(),
                        ram_data,
                        None,
                        36.0,
                    )),
            )
            .into_any_element()
    }

    fn render_surface(&self) -> AnyElement {
        let image = self.image.clone();
        let detections = self.detections.clone();

        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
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
                    let color: Hsla = theme::success().into();
                    let rect = detection_bounds(detection.rect, image_bounds);

                    // 上游返回四角框时绘制旋转绿色框；没有角点时退回轴对齐框。
                    if let Some(quad) = detection.quad {
                        let points = quad.points().map(|point| image_point(point, image_bounds));
                        let mut path = PathBuilder::stroke(px(2.0));
                        path.add_polygon(&points, true);
                        if let Ok(path) = path.build() {
                            window.paint_path(path, color);
                        }
                    } else {
                        window.paint_quad(quad(
                            rect,
                            px(2.0),
                            color.opacity(0.12),
                            px(2.0),
                            color,
                            Default::default(),
                        ));
                    }

                    // 识别内容紧贴在 ROI 框上方；顶部空间不足时放到框下方。
                    if let Some(payload) = detection.payload.as_deref() {
                        paint_detection_label(window, cx, rect, payload, color);
                    }
                }
            },
        )
        .size_full()
        .into_any_element()
    }

    fn render_badges(&self) -> AnyElement {
        let status_tag = match &self.status {
            CameraStatus::Connecting => Some(
                Tag::warning()
                    .rounded_full()
                    .child("CONNECTING")
                    .into_any_element(),
            ),
            CameraStatus::Streaming(_) => None,
            CameraStatus::Error(_) => Some(
                Tag::danger()
                    .rounded_full()
                    .child("ERROR")
                    .into_any_element(),
            ),
        };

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
            .when_some(status_tag, |element, tag| element.child(tag))
            .when_some(recording, |element, recording| element.child(recording))
            .into_any_element()
    }

    fn render_overlay(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let is_error = self.status.is_error();
        let (title, detail) = match &self.status {
            CameraStatus::Connecting => ("Connecting", "Waiting for the first frame…".to_string()),
            CameraStatus::Error(message) => ("Camera unavailable", message.clone()),
            CameraStatus::Streaming(_) => ("", String::new()),
        };

        let device = self.info.id.clone();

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
                    Button::new(format!("retry-{}", self.info.id))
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

    fn render_footer(&self, cx: &mut Context<Cam4uApp>, metrics_shown: bool) -> AnyElement {
        let device = self.info.id.to_string();
        let info_line = self
            .stream_info()
            .map(|stream| {
                format!(
                    "{}×{} · {} · {}",
                    stream.width,
                    stream.height,
                    stream.format.as_str(),
                    self.info.id
                )
            })
            .unwrap_or_else(|| self.info.detail().to_string());
        let live = self.status.is_live();
        let has_image = self.image.is_some();
        let is_recording = self.recording.is_recording();

        let snapshot_device = self.info.id.clone();
        let record_device = self.info.id.clone();
        let metrics_device = self.info.id.clone();
        let settings_device = self.info.id.clone();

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
            .flex_col()
            .gap_1()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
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
                                    .child(SharedString::from(info_line)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_none()
                            .child(
                                Button::new(format!("metrics-{}", self.info.id))
                                    .xsmall()
                                    .label(if metrics_shown { "Hide" } else { "Stats" })
                                    .disabled(self.metrics.is_none())
                                    .tooltip("Toggle FPS / CPU / GPU / RAM charts")
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.toggle_metrics(&metrics_device, cx);
                                    })),
                            )
                            .child(
                                Button::new(format!("snapshot-{}", self.info.id))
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
                            })))
                            .child(
                                Button::new(format!("settings-{}", self.info.id))
                                    .xsmall()
                                    .label("Settings")
                                    .disabled(!live)
                                    .tooltip("Camera format and controls")
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.open_settings(&settings_device, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn bump_click_token(&mut self) -> u64 {
        self.click_token = self.click_token.wrapping_add(1);
        self.click_token
    }

    pub(crate) fn click_token(&self) -> u64 {
        self.click_token
    }

    fn stream_info(&self) -> Option<&StreamInfo> {
        match &self.status {
            CameraStatus::Streaming(stream) => Some(stream),
            _ => None,
        }
    }
}

fn image_point(point: NormalizedPoint, frame: Bounds<Pixels>) -> gpui_kit::Point<Pixels> {
    gpui_kit::point(
        frame.origin.x + frame.size.width * point.x,
        frame.origin.y + frame.size.height * point.y,
    )
}

fn detection_bounds(rect: NormalizedRect, frame: Bounds<Pixels>) -> Bounds<Pixels> {
    let rect = rect.clamped();
    let origin = image_point(NormalizedPoint::new(rect.x, rect.y), frame);
    let end = image_point(
        NormalizedPoint::new(rect.x + rect.width, rect.y + rect.height),
        frame,
    );
    Bounds {
        origin,
        size: size(end.x - origin.x, end.y - origin.y),
    }
}

/// 在 ROI 框旁边绘制识别内容。
fn paint_detection_label(
    window: &mut Window,
    cx: &mut App,
    bounds: Bounds<Pixels>,
    payload: &str,
    color: Hsla,
) {
    let font_size = px(12.0);
    let padding = px(4.0);
    let gap = px(4.0);
    let text = SharedString::from(payload.to_string());

    let line = window.text_system().shape_line(
        text.clone(),
        font_size,
        &[TextRun {
            len: text.len(),
            font: text_font(".SystemUIFont"),
            color: theme::text().into(),
            ..TextRun::default()
        }],
        None,
    );

    let label_height = line.ascent + line.descent + padding * 2.0;
    let label_width = line.width() + padding * 2.0;
    let above_y = bounds.origin.y - label_height - gap;
    let y = if above_y >= px(0.0) {
        above_y
    } else {
        bounds.origin.y + bounds.size.height + gap
    };
    let x = bounds.origin.x.max(px(0.0));
    let label_bounds = Bounds {
        origin: point(x, y),
        size: size(label_width, label_height),
    };

    window.paint_quad(quad(
        label_bounds,
        px(4.0),
        gpui_kit::rgba(0x0b0f14e6),
        px(1.0),
        color,
        Default::default(),
    ));

    let origin = point(x + padding, y + padding + line.ascent);
    if let Err(error) = line.paint(origin, label_height, TextAlign::Left, None, window, cx) {
        log::warn!("failed to paint detection label: {error:#}");
    }
}
