//! 单个相机磁贴：图像绘制、状态与检测叠加框。

use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tag::Tag;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    AnyElement, App, Bounds, Context, Corners, Hsla, ObjectFit, Pixels, RenderImage, SharedString,
    canvas, div, point, prelude::*, px, quad, size,
};
use image::{Frame as ImageFrame, RgbaImage};

use crate::app::Cam4uApp;
use crate::camera::{
    CameraCapabilities, CameraInfo, CameraSnapshot, CameraStatus, RecordingState, StreamInfo,
};
use crate::ui::theme;
use crate::vision::{Detection, DetectionKind, NormalizedRect};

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
}

impl CameraTile {
    pub fn new(info: CameraInfo) -> Self {
        Self {
            info,
            status: CameraStatus::Connecting,
            image: None,
            detections: Vec::new(),
            recording: RecordingState::Idle,
            capabilities: None,
            capture_fps: 0.0,
        }
    }

    /// 采集线程启动失败（例如线程创建失败）时使用的占位磁贴。
    pub fn failed(info: CameraInfo, message: String) -> Self {
        Self {
            status: CameraStatus::Error(message),
            ..Self::new(info)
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
    pub fn apply(&mut self, snapshot: CameraSnapshot, cx: &mut App) {
        self.status = snapshot.status;
        self.recording = snapshot.recording;
        self.capabilities = snapshot.capabilities;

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
            .child(self.render_footer(cx))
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
        let detail = self.info.detail().to_string();
        let live = self.status.is_live();
        let has_image = self.image.is_some();
        let is_recording = self.recording.is_recording();

        let snapshot_device = self.info.device.clone();
        let record_device = self.info.device.clone();
        let settings_device = self.info.device.clone();

        let mut record_button = Button::new(format!("record-{}", self.info.device.display()))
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
                            .child(SharedString::from(detail)),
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
                            .text_xs()
                            .text_color(theme::muted())
                            .child(SharedString::from(format!("{:.0} fps", self.capture_fps))),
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
                    })))
                    .child(
                        Button::new(format!("settings-{}", self.info.device.display()))
                            .xsmall()
                            .label("Settings")
                            .disabled(!live)
                            .tooltip("Camera format and controls")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.open_settings(&settings_device, cx);
                            })),
                    ),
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
