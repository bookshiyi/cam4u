//! 单个相机磁贴：状态、工具条与布局外壳。
//!
//! 画面和检测框的绘制在 [`super::camera_overlay`]。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Div, RenderImage, SharedString, div, prelude::*, px,
};
use image::{Frame as ImageFrame, RgbaImage};

use super::Cam4uApp;
use super::format_select::{FormatField, FormatOptions, dropdown, options_for};
use crate::capture::CameraSnapshot;
use crate::domain::camera::{CameraCapabilities, CameraId, CameraInfo, CameraStatus};
use crate::domain::detection::{Detection, empty_detections};
use crate::domain::error::Issue;
use crate::domain::frame::Frame;
use crate::domain::metrics::{MetricsHistory, MetricsPoint};
use crate::domain::recording::RecordingState;
use crate::platform::CameraMetrics;
use crate::ui::metrics::{format_gpu, metrics_row};
use crate::ui::theme;
use rust_i18n::t;

/// 次要画面缩略图的最长边。220×160 的显示区域在 2x DPI 下也够用。
const THUMBNAIL_MAX_DIM: u32 = 480;
/// 缩略图刷新间隔；缩略图不需要跟随采集帧率。
const THUMBNAIL_INTERVAL: Duration = Duration::from_millis(100);
/// 超过这个时间没有新帧，就认为采集已停住，FPS 显示 0 而不是冻结在旧值。
const FRAME_STALE_AFTER: Duration = Duration::from_secs(3);

/// 相机磁贴的显示状态。
///
/// 采集会话由 [`Cam4uApp`] 持有，这里只保存 UI 需要的镜像数据。
pub struct CameraTile {
    pub info: CameraInfo,
    status: CameraStatus,
    image: Option<Arc<RenderImage>>,
    /// 焦点模式下给次要画面使用的缩小图；避免为 220×160 的缩略图上传整张
    /// 4K/1080p 纹理。未生成时回退到 `image`。
    thumbnail: Option<Arc<RenderImage>>,
    /// 是否作为焦点布局的次要画面显示；由应用层在焦点变化时同步。
    thumbnail_mode: bool,
    last_thumbnail_at: Option<Instant>,
    /// 用 `Arc` 保存，渲染时克隆指针而不是整个检测结果。
    detections: Arc<Vec<Detection>>,
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    /// 与当前 capabilities 对应的下拉选项；只在能力变化时重建。
    format_options: Option<Arc<FormatOptions>>,
    capture_fps: f32,
    /// 最近一帧到达时间；用于判断 `capture_fps` 是否已经过期。
    last_frame_at: Option<Instant>,
    /// 采集线程的 CPU/内存指标；启动失败或占位磁贴为 `None`。
    metrics: Option<Arc<CameraMetrics>>,
    history: MetricsHistory,
    /// 最近一次采样值：FPS 用实时采集帧率，CPU/RAM 来自采集线程，
    /// GPU 来自应用级进程 GPU 的分摊结果。
    sample: MetricsPoint,
    /// 无效帧只提示一次，避免逐帧错误刷爆通知面板。
    invalid_frame_reported: bool,
    /// 识别标签复制会消费本次点击；磁贴据此跳过聚焦切换。
    /// 必须跨帧保留：渲染每帧都会重新注册鼠标监听和 click 回调。
    copy_clicked: Rc<Cell<bool>>,
}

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
            thumbnail: None,
            thumbnail_mode: false,
            last_thumbnail_at: None,
            detections: empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            format_options: None,
            capture_fps: 0.0,
            last_frame_at: None,
            metrics,
            history: MetricsHistory::new(),
            sample: MetricsPoint::default(),
            invalid_frame_reported: false,
            copy_clicked: Rc::new(Cell::new(false)),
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
        let Some(capabilities) = self.capabilities.as_ref() else {
            return 0.0;
        };
        let stream = capabilities.current;
        (stream.width as f64) * (stream.height as f64) * (self.live_fps() as f64)
    }

    /// 当前可展示的采集帧率；没有新帧时归零，避免停住的相机一直显示旧值。
    fn live_fps(&self) -> f32 {
        if !self.status.is_live() {
            return 0.0;
        }
        let fresh = self
            .last_frame_at
            .is_some_and(|at| at.elapsed() <= FRAME_STALE_AFTER);
        if fresh { self.capture_fps } else { 0.0 }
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
            fps: self.live_fps(),
            cpu: if live {
                metrics.cpu_percent_fresh()
            } else {
                0.0
            },
            // 每相机 CPU 目前只在 Linux 采集；其他平台明确显示 N/A，而不是 0%。
            cpu_available: cfg!(target_os = "linux"),
            gpu: gpu_share.unwrap_or(0.0),
            ram_bytes: metrics.memory_bytes(),
            gpu_available: gpu_share.is_some(),
        };
        self.sample = sample;

        if live {
            self.history.push(sample);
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

    pub fn detections(&self) -> Arc<Vec<Detection>> {
        Arc::clone(&self.detections)
    }

    pub fn has_image(&self) -> bool {
        self.image.is_some()
    }

    /// 切换“次要缩略画面”模式。
    ///
    /// 进入网格/主画面时释放缩略图；进入焦点布局的次要画面时，下一次
    /// `apply` 会按 `THUMBNAIL_INTERVAL` 生成并刷新缩小图。切换时直接丢掉
    /// 旧缩略图，避免重新进入焦点时短暂显示过期画面。
    pub fn set_thumbnail_mode(&mut self, enabled: bool, cx: &mut App) {
        if self.thumbnail_mode == enabled {
            return;
        }
        self.thumbnail_mode = enabled;
        self.last_thumbnail_at = None;
        if let Some(thumbnail) = self.thumbnail.take() {
            cx.drop_image(thumbnail, None);
        }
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
        self.detections = snapshot.detections;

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
                let expected = Frame::expected_pixel_len(frame.width, frame.height).map_or_else(
                    || t!("tile.unknown_overflow").to_string(),
                    |len| len.to_string(),
                );
                return AppliedSnapshot {
                    issue: Some(
                        Issue::warning(
                            t!(
                                "tile.invalid_frame_summary",
                                camera = self.info.short_name()
                            ),
                            t!(
                                "tile.invalid_frame_detail",
                                width = frame.width,
                                height = frame.height,
                                actual = frame.pixels.len(),
                                expected = expected
                            ),
                        )
                        .with_hint(t!("tile.invalid_frame_hint")),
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

        // 次要画面只显示成 220×160 左右，没必要每帧上传整张 4K/1080p 纹理。
        // 缩略图用最近邻采样即可，视觉上够用；单张 4K→480 约 0.5ms，
        // 单路 10Hz 可忽略，多路同时刷新时需要留意。
        let thumbnail_due = self.thumbnail_mode
            && self
                .last_thumbnail_at
                .is_none_or(|at| at.elapsed() >= THUMBNAIL_INTERVAL);
        match thumbnail_refresh(&frame.pixels, frame.width, frame.height, thumbnail_due) {
            ThumbnailRefresh::Skip => {}
            ThumbnailRefresh::Replace(thumbnail) => {
                if let Some(previous) = self
                    .thumbnail
                    .replace(Arc::new(RenderImage::new(vec![ImageFrame::new(thumbnail)])))
                {
                    cx.drop_image(previous, None);
                }
            }
            ThumbnailRefresh::Clear => {
                // 源帧已经不超过缩略图上限（例如切到 480×360）：丢掉旧缩略图，
                // 让渲染回退到逐帧更新的完整画面，避免冻结在切换前的一帧。
                if let Some(previous) = self.thumbnail.take() {
                    cx.drop_image(previous, None);
                }
            }
        }
        if thumbnail_due {
            self.last_thumbnail_at = Some(Instant::now());
        }

        // 上面的 `has_valid_pixels` 已经保证像素长度与尺寸严格匹配。
        let buffer = RgbaImage::from_raw(frame.width, frame.height, frame.pixels)
            .expect("validated frame buffer has exactly width * height * 4 bytes");
        // 采集解码已输出 BGRA，正好是 GPUI `RenderImage` 的内部字节序。
        if let Some(previous) = self
            .image
            .replace(Arc::new(RenderImage::new(vec![ImageFrame::new(buffer)])))
        {
            cx.drop_image(previous, None);
        }

        self.capture_fps = frame.capture_fps;
        self.last_frame_at = Some(Instant::now());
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
        if let Some(thumbnail) = self.thumbnail.take() {
            cx.drop_image(thumbnail, None);
        }
        self.thumbnail_mode = false;
        self.last_thumbnail_at = None;
        self.last_frame_at = None;
        self.detections = empty_detections();
    }

    pub fn render(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        self.render_tile_shell(format!("surface-{}", self.info.id), None, false, cx)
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
            true,
            cx,
        )
        .into_any_element()
    }

    /// 主画面和次要画面共用的磁贴外壳与预览区域。
    fn render_tile_shell(
        &self,
        surface_id: String,
        name_overlay: Option<SharedString>,
        thumbnail: bool,
        cx: &mut Context<Cam4uApp>,
    ) -> Div {
        // 出流后即可点击聚焦；首帧到达前只是额外显示等待遮罩。
        let status_live = self.status.is_live();
        let show_overlay = !self.has_image() || self.status.is_error();
        let labels_interactive = labels_interactive(&self.status, self.has_image());
        // 标签复制会写剪贴板并消费这次点击，磁贴不再进入/退出主画面。
        let copy_clicked = Rc::clone(&self.copy_clicked);
        let click_consumed = Rc::clone(&self.copy_clicked);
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
            .border_color(theme::border())
            .child(
                div()
                    .id(SharedString::from(surface_id))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(gpui_kit::black())
                    .when(status_live, |element| {
                        element.on_click(cx.listener(move |app, event: &ClickEvent, _, cx| {
                            // 识别标签上的点击已经用于复制，不再切换主画面。
                            if click_consumed.replace(false) {
                                return;
                            }
                            app.handle_camera_click(&device, event.click_count(), cx);
                        }))
                    })
                    .child(if thumbnail {
                        self.render_thumbnail_surface(labels_interactive, Rc::clone(&copy_clicked))
                    } else {
                        self.render_surface(labels_interactive, Rc::clone(&copy_clicked))
                    })
                    .child(self.render_badges())
                    .when(show_overlay, |element| {
                        element.child(self.render_overlay(cx))
                    })
                    .when_some(name_overlay, |element, name| {
                        element.child(
                            div()
                                .occlude()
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
            fps: self.live_fps(),
            ..self.sample
        };
        metrics_row(
            self.info.id.as_str(),
            current,
            &self.history,
            20.0,
            gpu_label,
        )
    }

    /// `interactive` 为 false（错误遮罩/等待遮罩覆盖画面）时不注册标签命中框，
    /// 避免复制逻辑抢走 Retry 按钮之类的点击。
    fn render_surface(&self, interactive: bool, copy_clicked: Rc<Cell<bool>>) -> AnyElement {
        super::camera_overlay::render_surface(
            self.image.clone(),
            self.detections.clone(),
            interactive,
            copy_clicked,
        )
    }

    /// 次要画面优先使用缩小图；首帧缩略图还没生成时回退到完整画面。
    ///
    /// 缩略图上的识别标签同样支持点击复制：点击标签优先复制，点击缩略图
    /// 其他区域仍然切换主画面。
    fn render_thumbnail_surface(
        &self,
        interactive: bool,
        copy_clicked: Rc<Cell<bool>>,
    ) -> AnyElement {
        let image = self.thumbnail.clone().or_else(|| self.image.clone());
        super::camera_overlay::render_surface(
            image,
            self.detections.clone(),
            interactive,
            copy_clicked,
        )
    }

    fn render_badges(&self) -> AnyElement {
        let status_tag = match &self.status {
            CameraStatus::Connecting => Some(
                Tag::warning()
                    .rounded_full()
                    .child(t!("tile.connecting").to_string())
                    .into_any_element(),
            ),
            CameraStatus::Streaming => None,
            CameraStatus::Error(_) => Some(
                Tag::danger()
                    .rounded_full()
                    .child(t!("tile.error").to_string())
                    .into_any_element(),
            ),
        };

        let recording = match &self.recording {
            RecordingState::Recording { started_at } => {
                let elapsed = started_at.elapsed().as_secs();
                Some(Tag::danger().rounded_full().child(format!(
                    "REC {:02}:{:02}",
                    elapsed / 60,
                    elapsed % 60
                )))
            }
            RecordingState::Error => Some(
                Tag::danger()
                    .rounded_full()
                    .child(t!("tile.recording_error").to_string()),
            ),
            RecordingState::Idle => None,
        };

        div()
            .occlude()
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
                t!("tile.connecting_camera").to_string(),
                t!("tile.waiting_first_frame").to_string(),
                None,
            ),
            CameraStatus::Streaming => (
                t!("tile.waiting_frame").to_string(),
                t!("tile.waiting_first_frame").to_string(),
                None,
            ),
            CameraStatus::Error(issue) => (
                issue.summary.clone(),
                issue.detail.clone(),
                issue.hint.clone(),
            ),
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
                        .label(t!("tile.retry"))
                        .accessibility_label(t!("tile.retry_tooltip"))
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
                    ))
                    .child(dropdown(
                        format!("tile-fps-{id}"),
                        format!("{} fps", current.frame_rate),
                        Arc::clone(options),
                        FormatField::FrameRate,
                        id,
                        &app,
                    ))
                    .child(dropdown(
                        format!("tile-format-{id}"),
                        current.pixel_format.to_string(),
                        Arc::clone(options),
                        FormatField::PixelFormat,
                        id,
                        &app,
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
}

/// 只有正在出流且有画面时，识别标签才可悬停/点击复制。
///
/// 错误遮罩或重连期间即使还留着上一帧，也隐藏标签，避免复制过期结果，
/// 同时避免标签命中框抢走 Retry 等按钮的点击。
fn labels_interactive(status: &CameraStatus, has_image: bool) -> bool {
    status.is_live() && has_image
}

/// 一次缩略图刷新决策。
enum ThumbnailRefresh {
    /// 本次不刷新。
    Skip,
    /// 用新缩略图替换旧图。
    Replace(RgbaImage),
    /// 源画面已经足够小，清掉旧缩略图并回退到完整画面。
    Clear,
}

fn thumbnail_refresh(pixels: &[u8], width: u32, height: u32, due: bool) -> ThumbnailRefresh {
    if !due {
        return ThumbnailRefresh::Skip;
    }
    match make_thumbnail(pixels, width, height) {
        Some(thumbnail) => ThumbnailRefresh::Replace(thumbnail),
        None => ThumbnailRefresh::Clear,
    }
}

/// 生成缩略图：按最长边缩到 [`THUMBNAIL_MAX_DIM`]，使用最近邻采样。
///
/// 缩略图只用于预览，不参与扫码，因此不需要双线性/面积平均；最近邻的
/// 随机读取量只有输出像素数，单张 4K→480 约 0.5ms。
fn make_thumbnail(pixels: &[u8], width: u32, height: u32) -> Option<RgbaImage> {
    if width == 0 || height == 0 || width.max(height) <= THUMBNAIL_MAX_DIM {
        return None;
    }
    let (thumb_width, thumb_height) = crate::util::fit_within(width, height, THUMBNAIL_MAX_DIM);

    let source_width = width as usize;
    let source_height = height as usize;
    let target_width = thumb_width as usize;
    let target_height = thumb_height as usize;
    let mut thumbnail = vec![0u8; target_width * target_height * 4];
    for y in 0..target_height {
        let source_y = (y * source_height / target_height).min(source_height - 1);
        let source_row = source_y * source_width * 4;
        let target_row = y * target_width * 4;
        for x in 0..target_width {
            let source_x = (x * source_width / target_width).min(source_width - 1);
            let source = source_row + source_x * 4;
            let target = target_row + x * 4;
            thumbnail[target..target + 4].copy_from_slice(&pixels[source..source + 4]);
        }
    }
    RgbaImage::from_raw(thumb_width, thumb_height, thumbnail)
}

fn settings_button(device: &CameraId, cx: &mut Context<Cam4uApp>) -> Button {
    let device = device.clone();
    Button::new(format!("tile-settings-{device}"))
        .xsmall()
        .icon(IconName::Settings)
        .accessibility_label(t!("settings.title"))
        .tooltip(t!("settings.title"))
        .on_click(cx.listener(move |app, _, _, cx| {
            app.toggle_settings(&device, cx);
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_is_downscaled_and_skipped_for_small_frames() {
        let (width, height) = (960u32, 540u32);
        let pixels = vec![9u8; width as usize * height as usize * 4];
        let thumbnail = make_thumbnail(&pixels, width, height).expect("downscaled thumbnail");
        assert_eq!(thumbnail.dimensions(), (480, 270));
        assert_eq!(thumbnail.as_raw().len(), 480 * 270 * 4);

        assert!(make_thumbnail(&pixels, 320, 240).is_none());
    }

    #[test]
    fn stale_frames_report_zero_fps() {
        let info = CameraInfo::new("test", 0, "Test", "description", "", "index:0");
        let mut tile = CameraTile::new(info, None);
        tile.status = CameraStatus::Streaming;
        tile.capture_fps = 30.0;

        tile.last_frame_at = Some(Instant::now() - Duration::from_secs(4));
        assert_eq!(tile.live_fps(), 0.0);

        tile.last_frame_at = Some(Instant::now());
        assert_eq!(tile.live_fps(), 30.0);

        tile.status = CameraStatus::Connecting;
        assert_eq!(tile.live_fps(), 0.0);
    }

    #[test]
    fn thumbnail_refresh_clears_after_the_frame_shrinks() {
        let pixels = vec![9u8; 960 * 540 * 4];
        assert!(matches!(
            thumbnail_refresh(&pixels, 960, 540, true),
            ThumbnailRefresh::Replace(_)
        ));
        // 已有大图缩略图后切到小分辨率：必须清空，不能继续渲染旧图。
        assert!(matches!(
            thumbnail_refresh(&pixels, 320, 240, true),
            ThumbnailRefresh::Clear
        ));
        // 未到刷新时间时不做任何事。
        assert!(matches!(
            thumbnail_refresh(&pixels, 960, 540, false),
            ThumbnailRefresh::Skip
        ));
    }

    #[test]
    fn labels_need_a_live_stream_and_an_image() {
        assert!(!labels_interactive(&CameraStatus::Connecting, false));
        assert!(!labels_interactive(&CameraStatus::Connecting, true));
        assert!(!labels_interactive(&CameraStatus::Streaming, false));
        assert!(labels_interactive(&CameraStatus::Streaming, true));
        assert!(!labels_interactive(
            &CameraStatus::Error(Issue::error("camera failed", "detail")),
            true
        ));
    }
}
