//! 相机画面、检测框和识别标签的绘制。
//!
//! 这一层只处理 `RenderImage` 与归一化检测坐标到屏幕坐标的映射，
//! 不持有相机状态；磁贴生命周期仍由 [`super::camera_tile::CameraTile`] 管理。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{
    AnyElement, Bounds, ClipboardItem, ContentMask, Corners, CursorStyle, DispatchPhase, Hitbox,
    HitboxBehavior, Hsla, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, ObjectFit,
    PathBuilder, Pixels, RenderImage, Window, canvas, point, prelude::*, px, quad, size,
};
use rust_i18n::t;

use super::detection_label;
use crate::domain::detection::{Detection, NormalizedPoint, NormalizedRect};
use crate::ui::theme;

/// 调试坐标日志的节流时间。
static LAST_DETECTION_LOG: Mutex<Option<Instant>> = Mutex::new(None);

/// 复制成功的通知 key；连续点击时替换上一条，避免堆叠。
struct CopyNotification;

/// prepaint 阶段算好的叠加内容：识别标签和整块标签的鼠标命中框。
#[derive(Default)]
struct OverlayRender {
    labels: Vec<(Hitbox, detection_label::LabelRender)>,
}

/// 指针下最上层的识别标签。
///
/// 命中框负责遮挡与粗筛，旋转后的四角把范围收紧到标签本身；绘制、悬停和
/// 点击三处共用同一判定，避免条件漂移。
fn label_at<'a>(
    labels: &'a [(Hitbox, detection_label::LabelRender)],
    window: &Window,
    position: gpui_kit::Point<Pixels>,
) -> Option<&'a (Hitbox, detection_label::LabelRender)> {
    labels.iter().rev().find(|(hitbox, label)| {
        hitbox.is_hovered(window)
            && detection_label::quad_contains(
                &label.corners,
                position.x.as_f32(),
                position.y.as_f32(),
            )
    })
}

/// 绘制当前画面，并在实际画面区域内叠加检测框和识别文字。
///
/// `interactive` 为 false 时（错误/等待遮罩覆盖画面）只画背景帧，不画识别标签，
/// 也不注册复制命中框，避免和遮罩上的按钮冲突。`copy_clicked` 是磁贴与识别标签
/// 覆盖层共享的“这次点击已用于复制”标记，磁贴据此跳过自己的聚焦点击。
pub(super) fn render_surface(
    image: Option<Arc<RenderImage>>,
    detections: Arc<Vec<Detection>>,
    interactive: bool,
    copy_clicked: Rc<Cell<bool>>,
) -> AnyElement {
    let paint_image = image.clone();
    let paint_detections = Arc::clone(&detections);
    let paint_copy_clicked = Rc::clone(&copy_clicked);

    canvas(
        move |bounds, window, cx| {
            if !interactive {
                return OverlayRender::default();
            }
            let Some(image) = image.as_ref() else {
                return OverlayRender::default();
            };

            // 画面按比例居中，叠加框使用同一组坐标，避免 letterbox 偏移。
            let image_bounds = ObjectFit::Contain.get_bounds(bounds, image.size(0));
            let detection_quads: Vec<_> = detections
                .iter()
                .filter_map(|detection| {
                    detection
                        .quad
                        .map(|quad| detection_label::quad_points(&quad, image_bounds))
                })
                .collect();

            // 叠加框和文字只画在实际画面区域内，不越界到 letterbox；
            // 整块标签的命中框也限制在同一块区域。
            let mask = ContentMask {
                bounds: image_bounds,
            };
            let mut render = OverlayRender::default();
            window.with_content_mask(Some(mask), |window| {
                for detection in detections.iter() {
                    let Some(payload) = detection.payload.as_deref() else {
                        continue;
                    };
                    let rect = detection_bounds(detection.rect, image_bounds);
                    let Some(label) = detection_label::layout_label(
                        window,
                        cx,
                        rect,
                        detection.quad,
                        image_bounds,
                        &detection_quads,
                        payload,
                    ) else {
                        continue;
                    };
                    // 命中框只负责悬停/点击判定，不遮挡磁贴；真正的点击用
                    // 旋转后的标签四角二次判定，避免包围盒四角误触。
                    let hitbox = window.insert_hitbox(label.hit_bounds, HitboxBehavior::Normal);
                    render.labels.push((hitbox, label));
                }
            });
            render
        },
        move |bounds, render, window, cx| {
            // 每次按下先清掉“已消费”标记；若按在标签上，下面的复制监听会再置位。
            // 无论当前有没有标签/画面都注册，避免识别结果在按下与松开之间消失时留下残留。
            window.on_mouse_event({
                let copy_clicked = Rc::clone(&paint_copy_clicked);
                move |event: &MouseDownEvent, phase, _window, _cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        copy_clicked.set(false);
                    }
                }
            });

            let Some(image) = paint_image.as_ref() else {
                return;
            };

            let image_bounds = ObjectFit::Contain.get_bounds(bounds, image.size(0));
            log_detection_coordinates(bounds, image_bounds, paint_detections.as_slice());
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

            let mask = ContentMask {
                bounds: image_bounds,
            };
            let OverlayRender { labels } = render;
            let mut hovered_now = false;
            window.with_content_mask(Some(mask), |window| {
                for detection in paint_detections.iter() {
                    // 已解码用绿色；只检测到候选但没解出内容时用黄色警告。
                    let color: Hsla = if detection.payload.is_some() {
                        theme::success().into()
                    } else {
                        theme::warning().into()
                    };
                    let rect = detection_bounds(detection.rect, image_bounds);

                    // 上游返回四角框时绘制旋转框；没有角点时退回轴对齐框。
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
                }

                // 识别内容贴着条码长边：优先放上方，空间不足时放下方。
                for (_, label) in &labels {
                    detection_label::paint_label(window, cx, label);
                }

                // 悬停整个标签时显示手型光标和「点击复制」提示。
                let pointer = window.mouse_position();
                let hovered = label_at(&labels, window, pointer);
                hovered_now = hovered.is_some();
                if let Some((hitbox, label)) = hovered {
                    window.set_cursor_style(CursorStyle::PointingHand, hitbox);
                    detection_label::paint_copy_hint(
                        window,
                        cx,
                        label,
                        image_bounds,
                        &t!("tile.copy_hint"),
                    );
                }
            });

            // 点击整块标签时把识别结果写入剪贴板（按下即复制）；不截断事件，
            // 磁贴的聚焦点击会读取 copy_clicked 后跳过。
            let labels = Rc::new(labels);
            if !labels.is_empty() {
                // 画面暂停/停止出帧时没有新的 paint，悬停手型和提示会停在旧状态。
                // 鼠标进入或离开标签时主动请求一帧；初始状态取自本帧 paint 的结果，
                // 这样离开标签时能判断出状态变化。
                let current_view = window.current_view();
                let was_inside = Rc::new(Cell::new(hovered_now));
                window.on_mouse_event({
                    let labels = Rc::clone(&labels);
                    let was_inside = Rc::clone(&was_inside);
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase != DispatchPhase::Bubble {
                            return;
                        }
                        let inside = label_at(&labels, window, event.position).is_some();
                        if inside != was_inside.get() {
                            was_inside.set(inside);
                            cx.notify(current_view);
                        }
                    }
                });
                window.on_mouse_event({
                    let was_inside = Rc::clone(&was_inside);
                    move |_: &MouseExitEvent, phase, _window, cx| {
                        if phase == DispatchPhase::Bubble && was_inside.replace(false) {
                            cx.notify(current_view);
                        }
                    }
                });

                window.on_mouse_event({
                    let labels = Rc::clone(&labels);
                    let copy_clicked = Rc::clone(&paint_copy_clicked);
                    move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                            return;
                        }
                        let Some((_, label)) = label_at(&labels, window, event.position) else {
                            return;
                        };
                        // 本次按下用于复制；磁贴的 click 会读取并清掉这个标记。
                        copy_clicked.set(true);
                        cx.write_to_clipboard(ClipboardItem::new_string(label.payload.clone()));
                        // 提示放在左下角，避免 toast 遮住右上角相机的预览和标签。
                        window.push_notification(
                            Notification::success(t!("tile.copied"))
                                .placement(gpui_kit::Anchor::BottomLeft)
                                .id1::<CopyNotification>("scan-copy"),
                            cx,
                        );
                        // 不在这里截断事件：让下拉框的“点击外部”等逻辑正常关闭，
                        // 磁贴的聚焦点击会读取 copy_clicked 后跳过。
                    }
                });
            }
        },
    )
    .size_full()
    .into_any_element()
}

/// `CAM4U_DEBUG_DETECTIONS=1` 时，每秒打印一次 canvas/image 尺寸和映射后的屏幕坐标。
fn log_detection_coordinates(
    canvas: Bounds<Pixels>,
    image: Bounds<Pixels>,
    detections: &[Detection],
) {
    if !crate::util::debug_detections() {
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

fn image_point(normalized: NormalizedPoint, frame: Bounds<Pixels>) -> gpui_kit::Point<Pixels> {
    point(
        frame.origin.x + frame.size.width * normalized.x,
        frame.origin.y + frame.size.height * normalized.y,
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
