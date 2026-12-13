//! 相机画面、检测框和识别标签的绘制。
//!
//! 这一层只处理 `RenderImage` 与归一化检测坐标到屏幕坐标的映射，
//! 不持有相机状态；磁贴生命周期仍由 [`super::camera_tile::CameraTile`] 管理。

use std::sync::{Arc, LazyLock, Mutex, Once};
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, Bounds, ContentMask, Corners, Hsla, ObjectFit, PathBuilder, Pixels, RenderImage,
    canvas, point, prelude::*, px, quad, size,
};

use super::detection_label;
use crate::domain::detection::{Detection, NormalizedPoint, NormalizedRect};
use crate::ui::theme;

/// 调试坐标日志的节流时间。
static LAST_DETECTION_LOG: Mutex<Option<Instant>> = Mutex::new(None);
/// 调试开关只读取一次环境变量，避免渲染热路径反复访问环境。
static DEBUG_DETECTIONS: LazyLock<bool> =
    LazyLock::new(|| crate::util::env_flag("CAM4U_DEBUG_DETECTIONS"));

/// 绘制当前画面，并在实际画面区域内叠加检测框和识别文字。
pub(super) fn render_surface(
    image: Option<Arc<RenderImage>>,
    detections: Arc<Vec<Detection>>,
) -> AnyElement {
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

/// `CAM4U_DEBUG_DETECTIONS=1` 时，每秒打印一次 canvas/image 尺寸和映射后的屏幕坐标。
fn log_detection_coordinates(
    canvas: Bounds<Pixels>,
    image: Bounds<Pixels>,
    detections: &[Detection],
) {
    if !*DEBUG_DETECTIONS {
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
