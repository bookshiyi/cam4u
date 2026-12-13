//! 单个相机磁贴：图像绘制、状态与检测叠加框。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, App, Bounds, ClickEvent, ContentMask, Context, Corners, Div, Hsla, ObjectFit,
    PathBuilder, Pixels, RenderImage, SharedString, canvas, div, prelude::*, px, quad, size,
};
use image::{Frame as ImageFrame, RgbaImage};

use super::Cam4uApp;
use super::detection_label;
use super::format_select::{FormatField, FormatOptions, dropdown, options_for};
use crate::capture::CameraSnapshot;
use crate::domain::camera::{CameraCapabilities, CameraId, CameraInfo, CameraStatus, StreamInfo};
use crate::domain::detection::{Detection, NormalizedPoint, NormalizedRect};
use crate::domain::error::Issue;
use crate::domain::frame::Frame;
use crate::domain::recording::RecordingState;
use crate::platform::MetricsPoint;
use crate::platform::metrics::CameraMetrics;
use crate::ui::metrics::{HISTORY_LEN, format_gpu, metrics_row};
use crate::ui::theme;

/// 相机磁贴的显示状态。
///
/// 采集会话由 [`Cam4uApp`] 持有，这里只保存 UI 需要的镜像数据。
pub struct CameraTile {
    pub info: CameraInfo,
    status: CameraStatus,
    image: Option<Arc<RenderImage>>,
    /// 用 `Arc` 保存，渲染时克隆指针而不是整个检测结果。
    detections: Arc<Vec<Detection>>,
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    /// 与当前 capabilities 对应的下拉选项；只在能力变化时重建。
    format_options: Option<Arc<FormatOptions>>,
    capture_fps: f32,
    /// 采集线程的 CPU/内存指标；启动失败或占位磁贴为 `None`。
    metrics: Option<Arc<CameraMetrics>>,
    history: VecDeque<MetricsPoint>,
    /// 最近一次采样值：FPS 用实时采集帧率，CPU/RAM 来自采集线程，
    /// GPU 来自应用级进程 GPU 的分摊结果。
    sample: MetricsPoint,
    /// 无效帧只提示一次，避免逐帧错误刷爆通知面板。
    invalid_frame_reported: bool,
}

/// 调试坐标日志的节流时间。
static LAST_DETECTION_LOG: Mutex<Option<Instant>> = Mutex::new(None);
/// 调试开关只读取一次环境变量，避免渲染热路径反复访问环境。
static DEBUG_DETECTIONS: OnceLock<bool> = OnceLock::new();

/// 一次快照应用后需要应用层处理的结果。
pub struct AppliedSnapshot {
    /// 需要展示的诊断信息。
    pub issue: Option<Issue>,
    /// 相机能力是否变化；用于同步控件滑动条。
    pub capabilities_changed: bool,
}

impl CameraTile {
    pub fn new(info: CameraInfo, metrics: Option<Arc<CameraMetrics>>) -> Self {
        Self {
            info,
            status: CameraStatus::Connecting,
            image: None,
            detections: Frame::empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            format_options: None,
            capture_fps: 0.0,
            metrics,
            history: VecDeque::with_capacity(HISTORY_LEN),
            sample: MetricsPoint::default(),
            invalid_frame_reported: false,
        }
    }

    /// 采集线程启动失败（例如线程创建失败）时使用的占位磁贴。
    pub fn failed(info: CameraInfo, issue: Issue) -> Self {
        Self {
            status: CameraStatus::Error(issue),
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

    /// 读取采集线程写入的 CPU/内存并追加到历史曲线。
    ///
    /// CPU 由采集线程每秒采样一次；相机停止出流后采集线程不再更新，
    /// 这里直接归零，避免错误磁贴一直显示最后的占用值。
    /// `gpu_share` 是进程 GPU 占用中分摊给这个相机的部分。
    pub fn sample_metrics(&mut self, gpu_share: Option<f32>) {
        let Some(metrics) = self.metrics.as_ref() else {
            return;
        };

        let live = self.status.is_live();
        let sample = MetricsPoint {
            fps: if live { self.capture_fps } else { 0.0 },
            cpu: if live {
                metrics.cpu_percent_fresh()
            } else {
                0.0
            },
            gpu: gpu_share.unwrap_or(0.0),
            ram_bytes: metrics.memory_bytes(),
            gpu_available: gpu_share.is_some(),
        };
        self.sample = sample;

        if live {
            if self.history.len() >= HISTORY_LEN {
                self.history.pop_front();
            }
            self.history.push_back(sample);
        }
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
    /// 帧数据异常或能力变化时通过 [`AppliedSnapshot`] 交给应用层处理。
    pub fn apply(&mut self, snapshot: CameraSnapshot, cx: &mut App) -> AppliedSnapshot {
        self.status = snapshot.status;
        self.recording = snapshot.recording;

        let capabilities_changed = self.capabilities.as_ref().map(Arc::as_ptr)
            != snapshot.capabilities.as_ref().map(Arc::as_ptr);
        if capabilities_changed && self.formats_differ(snapshot.capabilities.as_ref()) {
            self.format_options = snapshot
                .capabilities
                .as_ref()
                .map(|capabilities| Arc::new(options_for(capabilities, &capabilities.current)));
        }
        self.capabilities = snapshot.capabilities;

        let Some(frame) = snapshot.frame else {
            return AppliedSnapshot {
                issue: None,
                capabilities_changed,
            };
        };

        if !frame.has_valid_pixels() {
            if !self.invalid_frame_reported {
                self.invalid_frame_reported = true;
                let expected = Frame::expected_pixel_len(frame.width, frame.height)
                    .map_or_else(|| "未知（尺寸溢出）".to_string(), |len| len.to_string());
                return AppliedSnapshot {
                    issue: Some(
                        Issue::warning(
                            format!("相机 {} 返回了无效画面", self.info.short_name()),
                            format!(
                                "{}x{} 像素缓冲区为 {} 字节，期望 {expected} 字节。",
                                frame.width,
                                frame.height,
                                frame.pixels.len(),
                            ),
                        )
                        .with_hint("已跳过该帧；如果画面一直不显示，请尝试切换格式或点击“重试”。"),
                    ),
                    capabilities_changed,
                };
            }
            return AppliedSnapshot {
                issue: None,
                capabilities_changed,
            };
        }
        self.invalid_frame_reported = false;

        // `has_valid_pixels` 已保证长度匹配；这里仍保留可展示的错误分支，
        // 避免 UI 线程因不变量漂移直接 panic。
        let Some(buffer) = RgbaImage::from_raw(frame.width, frame.height, frame.pixels) else {
            return AppliedSnapshot {
                issue: Some(
                    Issue::error(
                        format!("相机 {} 的画面无法显示", self.info.short_name()),
                        "解码后的帧数据与图像尺寸不匹配。".to_string(),
                    )
                    .with_hint("请尝试切换格式或点击“重试”重新连接相机。"),
                ),
                capabilities_changed,
            };
        };
        // 采集解码已输出 BGRA，正好是 GPUI `RenderImage` 的内部字节序。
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
        AppliedSnapshot {
            issue: None,
            capabilities_changed,
        }
    }

    /// 只比较格式相关字段，控制项变化不需要重建下拉选项。
    fn formats_differ(&self, next: Option<&Arc<CameraCapabilities>>) -> bool {
        match (&self.capabilities, next) {
            (Some(old), Some(next)) => old.current != next.current || old.formats != next.formats,
            (None, Some(_)) | (Some(_), None) => true,
            (None, None) => false,
        }
    }

    /// 释放贴图资源（移除相机或重试相机时调用）。
    pub fn release(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
        self.detections = Frame::empty_detections();
    }

    pub fn render(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        self.render_tile_shell(format!("surface-{}", self.info.id), None, cx)
            .child(self.render_footer(cx))
            .into_any_element()
    }

    /// 次要画面的紧凑版本：只保留预览和状态，不显示底部工具条。
    ///
    /// 点击缩略画面会把它切换成主画面；再次点击主画面回到等分网格。
    pub fn render_thumbnail(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        self.render_tile_shell(
            format!("thumb-surface-{}", self.info.id),
            Some(SharedString::from(self.info.short_name().to_string())),
            cx,
        )
        .into_any_element()
    }

    /// 主画面和次要画面共用的磁贴外壳与预览区域。
    fn render_tile_shell(
        &self,
        surface_id: String,
        name_overlay: Option<SharedString>,
        cx: &mut Context<Cam4uApp>,
    ) -> Div {
        let live = self.status.is_live();
        let device = self.info.id.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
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
                    .id(SharedString::from(surface_id))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(gpui_kit::black())
                    .when(live, |element| {
                        element.cursor_pointer().on_click(cx.listener(
                            move |app, event: &ClickEvent, _, cx| {
                                app.handle_camera_click(&device, event.click_count(), cx);
                            },
                        ))
                    })
                    .child(self.render_surface())
                    .child(self.render_badges())
                    .when(!live, |element| element.child(self.render_overlay(cx)))
                    .when_some(name_overlay, |element, name| {
                        element.child(
                            div()
                                .absolute()
                                .left_2()
                                .bottom_2()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(4.0))
                                .bg(gpui_kit::rgba(0x0b0f14cc))
                                .text_xs()
                                .text_color(theme::text())
                                .truncate()
                                .child(name),
                        )
                    }),
            )
    }

    /// FPS / CPU / GPU / RAM 最近一分钟的曲线。
    fn render_metrics_panel(&self) -> AnyElement {
        let gpu_label = format_gpu(self.sample.gpu, self.sample.gpu_available, true);
        // 出流时用实时采集帧率，避免等待下一次 1 秒采样；停流后回到 0。
        let current = MetricsPoint {
            fps: if self.status.is_live() {
                self.capture_fps
            } else {
                0.0
            },
            ..self.sample
        };
        metrics_row(
            self.info.id.as_str(),
            current,
            &self.history,
            30.0,
            gpu_label,
        )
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
                log_detection_coordinates(bounds, image_bounds, detections.as_slice());
                if let Err(error) = window.paint_image(
                    bounds,
                    image_bounds,
                    Corners::default(),
                    image.clone(),
                    0,
                    false,
                ) {
                    static PAINT_ERROR: Once = Once::new();
                    PAINT_ERROR.call_once(|| {
                        log::error!("failed to paint camera frame: {error:#}");
                    });
                }

                // 标签放置需要避开所有检测框，先换算成绝对坐标。
                let detection_quads: Vec<_> = detections
                    .iter()
                    .filter_map(|detection| {
                        detection
                            .quad
                            .map(|quad| detection_label::quad_points(&quad, image_bounds))
                    })
                    .collect();

                // 叠加框和文字只画在实际画面区域内，不越界到 letterbox。
                let mask = ContentMask {
                    bounds: image_bounds,
                };
                window.with_content_mask(Some(mask), |window| {
                    for detection in detections.iter() {
                        // 已解码用绿色；只检测到候选但没解出内容时用黄色警告。
                        let color: Hsla = if detection.payload.is_some() {
                            theme::success().into()
                        } else {
                            theme::warning().into()
                        };
                        let rect = detection_bounds(detection.rect, image_bounds);

                        // 上游返回四角框时绘制旋转框；没有角点时退回轴对齐框。
                        if let Some(quad) = detection.quad {
                            let points =
                                quad.points().map(|point| image_point(point, image_bounds));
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

                        // 识别内容贴着条码长边：优先放上方，空间不足时放下方。
                        if let Some(payload) = detection.payload.as_deref() {
                            detection_label::paint(
                                window,
                                cx,
                                rect,
                                detection.quad,
                                image_bounds,
                                &detection_quads,
                                payload,
                            );
                        }
                    }
                });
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
                    .child("连接中")
                    .into_any_element(),
            ),
            CameraStatus::Streaming(_) => None,
            CameraStatus::Error(_) => Some(
                Tag::danger()
                    .rounded_full()
                    .child("错误")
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
            RecordingState::Error => Some(Tag::danger().rounded_full().child("录像错误")),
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
        let (title, detail, hint) = match &self.status {
            CameraStatus::Connecting => (
                "正在连接相机".to_string(),
                "等待第一帧画面…".to_string(),
                None,
            ),
            CameraStatus::Error(issue) => (
                issue.summary.clone(),
                issue.detail.clone(),
                issue.hint.clone(),
            ),
            CameraStatus::Streaming(_) => (String::new(), String::new(), None),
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
                    .max_w(px(460.0))
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(if is_error {
                        theme::danger()
                    } else {
                        theme::muted()
                    })
                    .child(SharedString::from(title)),
            )
            .when(!detail.is_empty(), |element| {
                element.child(
                    div()
                        .max_w(px(460.0))
                        .text_xs()
                        .text_color(theme::muted())
                        .child(SharedString::from(detail)),
                )
            })
            .when_some(hint, |element, hint| {
                element.child(
                    div()
                        .max_w(px(460.0))
                        .text_xs()
                        .text_color(theme::text())
                        .child(SharedString::from(hint)),
                )
            })
            .when(is_error, |element| {
                element.child(
                    Button::new(format!("retry-{}", self.info.id))
                        .primary()
                        .small()
                        .label("重试")
                        .accessibility_label("重试连接相机")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.retry_camera(&device, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let selectors = self
            .capabilities
            .as_ref()
            .zip(self.format_options.as_ref())
            .map(|(capabilities, options)| {
                let current = capabilities.current;
                let app = cx.entity();
                let id = &self.info.id;
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(dropdown(
                        format!("tile-resolution-{id}"),
                        format!("{}×{}", current.width, current.height),
                        Arc::clone(options),
                        FormatField::Resolution,
                        id,
                        &app,
                        false,
                    ))
                    .child(dropdown(
                        format!("tile-fps-{id}"),
                        format!("{} fps", current.frame_rate),
                        Arc::clone(options),
                        FormatField::FrameRate,
                        id,
                        &app,
                        false,
                    ))
                    .child(dropdown(
                        format!("tile-format-{id}"),
                        current.pixel_format.to_string(),
                        Arc::clone(options),
                        FormatField::PixelFormat,
                        id,
                        &app,
                        false,
                    ))
                    .child(settings_button(id, cx))
                    .into_any_element()
            });

        let metrics = self.metrics.is_some().then(|| self.render_metrics_panel());

        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .border_t_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(self.info.short_name().to_string())),
                    )
                    .child(selectors.unwrap_or_else(|| {
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(SharedString::from(self.info.detail().to_string()))
                                    .into_any_element(),
                            )
                            .child(settings_button(&self.info.id, cx))
                            .into_any_element()
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .when_some(metrics, |element, metrics| element.child(metrics)),
            )
            .into_any_element()
    }

    fn stream_info(&self) -> Option<&StreamInfo> {
        match &self.status {
            CameraStatus::Streaming(stream) => Some(stream),
            _ => None,
        }
    }
}

fn settings_button(device: &CameraId, cx: &mut Context<Cam4uApp>) -> Button {
    let device = device.clone();
    Button::new(format!("tile-settings-{device}"))
        .xsmall()
        .icon(IconName::Settings)
        .accessibility_label("Camera settings")
        .tooltip("Camera settings")
        .on_click(cx.listener(move |app, _, _, cx| {
            app.open_settings(&device, cx);
        }))
}

/// `CAM4U_DEBUG_DETECTIONS=1` 时，每秒打印一次 canvas/image 尺寸和映射后的屏幕坐标。
fn log_detection_coordinates(
    canvas: Bounds<Pixels>,
    image: Bounds<Pixels>,
    detections: &[Detection],
) {
    if !*DEBUG_DETECTIONS.get_or_init(|| crate::util::env_flag("CAM4U_DEBUG_DETECTIONS")) {
        return;
    }
    let Ok(mut last) = LAST_DETECTION_LOG.lock() else {
        return;
    };
    let now = Instant::now();
    if last.is_some_and(|at| now.duration_since(at) < Duration::from_secs(1)) {
        return;
    }
    *last = Some(now);

    let entries: Vec<_> = detections
        .iter()
        .map(|detection| {
            let points = detection
                .quad
                .map(|quad| quad.points().map(|point| image_point(point, image)));
            (
                detection.kind,
                detection.payload.as_deref(),
                detection.rect,
                points,
            )
        })
        .collect();
    log::info!("overlay debug: canvas={canvas:?} image={image:?} detections={entries:?}");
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
