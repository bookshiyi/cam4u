//! 条码识别内容的叠加绘制：底色、文字与随四角框旋转的定位。
//!
//! 标签沿条码的读取方向（四角框的本地宽度边）旋转，优先放在框外上方，
//! 空间不足时换到另一侧；旋转后的包围盒会夹在预览画面内。

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::{FRAC_PI_2, PI};
use std::sync::{Arc, Once};

use gpui_kit::{
    App, Bounds, Font, IndentAdjustment, LineFragment, PathBuilder, Pixels, Radians, ShapedLine,
    SharedString, TextAlign, TextRun, TransformationMatrix, Window, font as text_font, point, px,
    quad,
};

use crate::domain::detection::NormalizedQuad;
use crate::ui::theme;

/// 识别内容的旋转放置结果。
#[derive(Clone, Copy)]
struct LabelPlacement {
    center: gpui_kit::Point<Pixels>,
    /// 与条码长边（读取方向）一致的角度，弧度。
    angle: f32,
}

/// 标签内边距。
const LABEL_PADDING: f32 = 4.0;
/// 复制按钮的图标边长及其与文字之间的间距。
const COPY_ICON_SIZE: f32 = 12.0;
const COPY_ICON_GAP: f32 = 4.0;
/// 标签除文字列之外的固定宽度：左右内边距 + 复制图标 + 图标间距。
const LABEL_CHROME_WIDTH: f32 = LABEL_PADDING * 2.0 + COPY_ICON_GAP + COPY_ICON_SIZE;
/// 悬停提示（tooltip）的字号、内边距和与标签的间距。
const HINT_FONT_SIZE: f32 = 11.0;
const HINT_PADDING_X: f32 = 8.0;
const HINT_PADDING_Y: f32 = 4.0;
const HINT_GAP: f32 = 6.0;
const HINT_MARGIN: f32 = 8.0;

const MAX_LABEL_LINES: usize = 6;
/// 避免不同条码文本/画面宽度的组合无限增长。
const MAX_CACHED_LAYOUTS: usize = 128;

#[derive(Clone, PartialEq, Eq, Hash)]
struct LabelKey {
    text: String,
    /// 使用原始 f32 位模式，保证 key 相同则排版输入完全相同。
    wrap_width_bits: u32,
    font_size_bits: u32,
    color: [u32; 4],
    scale: u32,
    /// 字体真正解析后的 id；字体回退/主题解析完成后缓存自动失效。
    font_id: usize,
}

struct LabelLayout {
    lines: Vec<ShapedLine>,
    text_width: Pixels,
    line_height: Pixels,
}

struct LabelStyle {
    font: Font,
    font_size: Pixels,
    text_color: gpui_kit::Hsla,
}

/// 预先排好版、等待绘制的识别标签。
///
/// 排版和命中区域在 prepaint 阶段完成，绘制在 paint 阶段完成；整个标签的
/// 点击命中框因此在 prepaint 中注册时就能拿到最终的画面坐标。
pub(super) struct LabelRender {
    layout: Arc<LabelLayout>,
    placement: LabelPlacement,
    label_width: Pixels,
    label_height: Pixels,
    text_color: gpui_kit::Hsla,
    /// 旋转后标签矩形的轴对齐包围盒，用于注册鼠标命中。
    pub(super) hit_bounds: Bounds<Pixels>,
    /// 旋转后标签的四角（窗口坐标），用于把命中范围收紧到标签本身。
    pub(super) corners: [(f32, f32); 4],
    /// 点击复制时写入剪贴板的原文（保留换行）。
    pub(super) payload: String,
}

thread_local! {
    // 当前没有运行期 add_fonts/主题切换；若未来支持，需要在这些入口清空缓存。
    static LABEL_CACHE: RefCell<HashMap<LabelKey, Arc<LabelLayout>>> =
        RefCell::new(HashMap::new());
}

/// 按文本、可用宽度、字号、颜色、DPI 和解析后的字体缓存换行 + 字形整形结果。
fn label_layout(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    wrap_width: Pixels,
    style: &LabelStyle,
    scale: u32,
) -> Arc<LabelLayout> {
    let key = LabelKey {
        text: text.to_string(),
        wrap_width_bits: wrap_width.as_f32().to_bits(),
        font_size_bits: style.font_size.as_f32().to_bits(),
        color: [
            style.text_color.h.to_bits(),
            style.text_color.s.to_bits(),
            style.text_color.l.to_bits(),
            style.text_color.a.to_bits(),
        ],
        scale,
        font_id: window.text_system().resolve_font(&style.font).0,
    };
    if let Some(layout) = LABEL_CACHE.with(|cache| cache.borrow().get(&key).cloned()) {
        return layout;
    }

    let layout = Arc::new(build_label_layout(window, cx, text, wrap_width, style));
    LABEL_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CACHED_LAYOUTS {
            cache.clear();
        }
        cache.insert(key, Arc::clone(&layout));
    });
    layout
}

fn build_label_layout(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    wrap_width: Pixels,
    style: &LabelStyle,
) -> LabelLayout {
    let lines = {
        let mut wrapper = cx
            .text_system()
            .line_wrapper(style.font.clone(), style.font_size);
        let fragments = [LineFragment::text(text)];
        let mut lines = Vec::new();
        let mut start = 0;
        for boundary in wrapper.wrap_line(&fragments, wrap_width, IndentAdjustment::NoIndent) {
            let end = boundary.ix.min(text.len());
            if end > start {
                let line = text[start..end].trim_end();
                if !line.is_empty() {
                    lines.push(line.to_string());
                }
                start = end;
            }
        }
        if start < text.len() {
            let line = text[start..].trim_end();
            if !line.is_empty() {
                lines.push(line.to_string());
            }
        }
        if lines.is_empty() {
            lines.push(text.to_string());
        }
        if lines.len() > MAX_LABEL_LINES {
            lines.truncate(MAX_LABEL_LINES);
            if let Some(last) = lines.last_mut() {
                last.push('…');
            }
        }
        lines
    };

    let lines: Vec<_> = lines
        .iter()
        .map(|line| {
            let text = SharedString::from(line.as_str());
            window.text_system().shape_line(
                text.clone(),
                style.font_size,
                &[TextRun {
                    len: text.len(),
                    font: style.font.clone(),
                    color: style.text_color,
                    ..TextRun::default()
                }],
                None,
            )
        })
        .collect();
    let line_height = lines
        .first()
        .map_or(px(0.0), |line| line.ascent + line.descent);
    let text_width = lines
        .iter()
        .map(|line| line.width())
        .fold(px(0.0), |max, width| max.max(width));

    LabelLayout {
        lines,
        text_width,
        line_height,
    }
}

/// 计算识别标签的排版、放置位置和复制按钮命中区域。
///
/// 文字和底色框都沿条码长边旋转；优先放在框外上方，上方放不下时放下方。
/// 底色框等于「文字尺寸 + 复制图标 + 内边距」；复制图标固定在文字右侧。
pub(super) fn layout_label(
    window: &mut Window,
    cx: &mut App,
    detection: Bounds<Pixels>,
    quad: Option<NormalizedQuad>,
    frame: Bounds<Pixels>,
    other_quads: &[[(f32, f32); 4]],
    payload: &str,
) -> Option<LabelRender> {
    let padding = px(LABEL_PADDING);
    let gap = px(4.0);
    let style = LabelStyle {
        font: text_font(".SystemUIFont"),
        font_size: px(12.0),
        text_color: theme::text().into(),
    };

    // 只在文字会超出当前画面可用宽度时换行；短文本保持单行、贴着绿框。
    // 标签会随条码旋转，所以同时考虑角度投影后的横/纵可用空间。
    let angle = reading_angle(quad, frame);
    let (sin, cos) = angle.sin_cos();
    let (abs_sin, abs_cos) = (sin.abs(), cos.abs());
    let frame_width = frame.size.width.as_f32();
    let frame_height = frame.size.height.as_f32();
    let margin = 8.0;
    let estimated_label_height = style.font_size.as_f32() * 2.0 + padding.as_f32() * 2.0;
    let available_width = if abs_cos > 1e-3 {
        ((frame_width - margin * 2.0) - estimated_label_height * abs_sin) / abs_cos
    } else {
        f32::INFINITY
    };
    let available_height = if abs_sin > 1e-3 {
        ((frame_height - margin * 2.0) - estimated_label_height * abs_cos) / abs_sin
    } else {
        f32::INFINITY
    };
    let max_content_width = (available_width.min(available_height) - LABEL_CHROME_WIDTH)
        .max(style.font_size.as_f32() * 2.0);
    let wrap_width = px(max_content_width);
    let sanitized = payload.replace(['\n', '\r'], " ");
    if sanitized.trim().is_empty() {
        return None;
    }

    let scale = (window.scale_factor() * 100.0).round() as u32;
    let layout = label_layout(window, cx, &sanitized, wrap_width, &style, scale);
    let line_height = layout.line_height;
    // 复制图标占用文字右侧的固定宽度，避免长文本把它挤出底色框。
    let label_width = label_outer_width(layout.text_width);
    let label_height = line_height * layout.lines.len() as f32 + padding * 2.0;

    let Some(placement) = (match quad {
        Some(quad) => {
            placement_from_quad(&quad, frame, label_width, label_height, gap, other_quads)
        }
        None => placement_from_points(
            rect_points(detection),
            frame,
            label_width,
            label_height,
            gap,
            other_quads,
        ),
    }) else {
        // 两侧都会压住检测框时宁可不画文字，也不遮挡框线。
        return None;
    };

    let corners = rotated_corners(
        (placement.center.x.as_f32(), placement.center.y.as_f32()),
        label_width.as_f32(),
        label_height.as_f32(),
        placement.angle,
    );

    Some(LabelRender {
        layout,
        placement,
        label_width,
        label_height,
        text_color: style.text_color,
        hit_bounds: bounds_of_corners(&corners),
        corners,
        payload: payload.to_string(),
    })
}

/// 绘制已经排好版的识别标签：底色、文字和复制图标。
pub(super) fn paint_label(window: &mut Window, cx: &mut App, render: &LabelRender) {
    paint_background(
        window,
        render.placement,
        render.label_width,
        render.label_height,
    );

    let top_left = point(
        render.placement.center.x - render.label_width / 2.0,
        render.placement.center.y - render.label_height / 2.0,
    );
    let transformation = rotation_about(
        render.placement.center,
        render.placement.angle,
        window.scale_factor(),
    );
    let line_height = render.layout.line_height;
    for (index, line) in render.layout.lines.iter().enumerate() {
        let origin = point(
            top_left.x + px(LABEL_PADDING),
            top_left.y + px(LABEL_PADDING) + line_height * index as f32,
        );
        if let Err(error) = line.paint_transformed(
            origin,
            line_height,
            TextAlign::Center,
            Some(render.layout.text_width),
            transformation,
            window,
            cx,
        ) {
            static PAINT_ERROR: Once = Once::new();
            PAINT_ERROR.call_once(|| {
                log::warn!("failed to paint detection label: {error:#}");
            });
            break;
        }
    }

    let icon_center = copy_icon_center(
        render.placement.center,
        top_left,
        render.layout.text_width,
        render.label_height,
        render.placement.angle,
    );
    paint_copy_icon(
        window,
        icon_center,
        render.placement.angle,
        render.text_color,
    );
}

/// 标签外框宽度：文字列 + 固定 chrome（内边距、图标与间距）。
fn label_outer_width(text_width: Pixels) -> Pixels {
    text_width + px(LABEL_CHROME_WIDTH)
}

/// 复制图标中心：文字右侧 `COPY_ICON_GAP` 处、垂直居中于整个标签，
/// 再随标签绕中心旋转。
fn copy_icon_center(
    label_center: gpui_kit::Point<Pixels>,
    top_left: gpui_kit::Point<Pixels>,
    text_width: Pixels,
    label_height: Pixels,
    angle: f32,
) -> gpui_kit::Point<Pixels> {
    let unrotated = point(
        top_left.x + px(LABEL_PADDING) + text_width + px(COPY_ICON_GAP) + px(COPY_ICON_SIZE / 2.0),
        top_left.y + label_height / 2.0,
    );
    rotate_point(
        label_center,
        angle,
        (unrotated.x - label_center.x).as_f32(),
        (unrotated.y - label_center.y).as_f32(),
    )
}

/// 画一个线框「复制」图标：前后两页纸，随标签一起旋转。
fn paint_copy_icon(
    window: &mut Window,
    center: gpui_kit::Point<Pixels>,
    angle: f32,
    color: gpui_kit::Hsla,
) {
    let half = COPY_ICON_SIZE / 2.0;
    let inset = (COPY_ICON_SIZE * 0.22).max(1.5);
    // 后页（右上）与前页（左下）错开，和常见复制图标一致。
    let back = [
        (-half + inset, -half),
        (half, -half),
        (half, half - inset),
        (-half + inset, half - inset),
    ];
    let front = [
        (-half, -half + inset),
        (half - inset, -half + inset),
        (half - inset, half),
        (-half, half),
    ];

    for corners in [back, front] {
        let points = corners.map(|(x, y)| rotate_point(center, angle, x, y));
        let mut path = PathBuilder::stroke(px(1.2));
        path.add_polygon(&points, true);
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

/// 把以 `center` 为原点的局部坐标按 `angle` 旋转后换算回窗口坐标。
fn rotate_point(
    center: gpui_kit::Point<Pixels>,
    angle: f32,
    x: f32,
    y: f32,
) -> gpui_kit::Point<Pixels> {
    let (sin, cos) = angle.sin_cos();
    point(
        center.x + px(x * cos - y * sin),
        center.y + px(x * sin + y * cos),
    )
}

/// 四角的轴对齐包围盒。
fn bounds_of_corners(corners: &[(f32, f32); 4]) -> Bounds<Pixels> {
    let (left, top, right, bottom) = corners.iter().fold(
        (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ),
        |(left, top, right, bottom), (x, y)| {
            (left.min(*x), top.min(*y), right.max(*x), bottom.max(*y))
        },
    );
    Bounds {
        origin: point(px(left), px(top)),
        size: gpui_kit::size(px(right - left), px(bottom - top)),
    }
}

/// 点是否落在凸四边形内（含边界）。标签是旋转后的矩形，包围盒四角并不都属于标签。
pub(super) fn quad_contains(corners: &[(f32, f32); 4], x: f32, y: f32) -> bool {
    crate::domain::detection::convex_quad_contains(corners, x, y)
}

/// 在标签外绘制悬停提示：优先放到标签下方，空间不足时放到上方。
///
/// 标签绘制在 canvas 里，无法挂载 gpui-component 的 tooltip 元素；这里沿用
/// 标签自身的绘制方式画一个轻量气泡，它不注册命中框，因此不会挡住点击。
pub(super) fn paint_copy_hint(
    window: &mut Window,
    cx: &mut App,
    label: &LabelRender,
    frame: Bounds<Pixels>,
    hint: &str,
) {
    let style = LabelStyle {
        font: text_font(".SystemUIFont"),
        font_size: px(HINT_FONT_SIZE),
        text_color: theme::text().into(),
    };
    let scale = (window.scale_factor() * 100.0).round() as u32;
    let wrap_width =
        px((frame.size.width.as_f32() - 2.0 * (HINT_PADDING_X + HINT_MARGIN)).max(1.0));
    let layout = label_layout(window, cx, hint, wrap_width, &style, scale);
    if layout.lines.is_empty() {
        return;
    }

    let hint_width = layout.text_width + px(HINT_PADDING_X * 2.0);
    let hint_height = layout.line_height * layout.lines.len() as f32 + px(HINT_PADDING_Y * 2.0);
    let bounds = hint_bounds(label.hit_bounds, hint_width, hint_height, frame);

    window.paint_quad(quad(
        bounds,
        px(4.0),
        gpui_kit::rgba(0x0b0f14f2),
        px(1.0),
        theme::border(),
        Default::default(),
    ));

    for (index, line) in layout.lines.iter().enumerate() {
        let origin = point(
            bounds.origin.x + px(HINT_PADDING_X),
            bounds.origin.y + px(HINT_PADDING_Y) + layout.line_height * index as f32,
        );
        if let Err(error) = line.paint(
            origin,
            layout.line_height,
            TextAlign::Left,
            Some(layout.text_width),
            window,
            cx,
        ) {
            static HINT_PAINT_ERROR: Once = Once::new();
            HINT_PAINT_ERROR.call_once(|| {
                log::warn!("failed to paint copy hint: {error:#}");
            });
            break;
        }
    }
}

/// 悬停提示矩形：水平居中对齐标签，竖直方向优先放在标签下方，并夹在画面内。
fn hint_bounds(
    label: Bounds<Pixels>,
    width: Pixels,
    height: Pixels,
    frame: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let frame_left = frame.origin.x.as_f32() + HINT_MARGIN;
    let frame_right = frame.origin.x.as_f32() + frame.size.width.as_f32() - HINT_MARGIN;
    let frame_top = frame.origin.y.as_f32() + HINT_MARGIN;
    let frame_bottom = frame.origin.y.as_f32() + frame.size.height.as_f32() - HINT_MARGIN;

    let max_left = (frame_right - width.as_f32()).max(frame_left);
    let centered = label.origin.x.as_f32() + label.size.width.as_f32() / 2.0 - width.as_f32() / 2.0;
    let left = centered.clamp(frame_left, max_left);

    let below = label.origin.y.as_f32() + label.size.height.as_f32() + HINT_GAP;
    let desired_top = if below + height.as_f32() <= frame_bottom {
        below
    } else {
        label.origin.y.as_f32() - HINT_GAP - height.as_f32()
    };
    let max_top = (frame_bottom - height.as_f32()).max(frame_top);
    let top = desired_top.clamp(frame_top, max_top);

    Bounds {
        origin: point(px(left), px(top)),
        size: gpui_kit::size(width, height),
    }
}

/// 在旋转后的标签矩形上绘制底色。
fn paint_background(
    window: &mut Window,
    placement: LabelPlacement,
    label_width: Pixels,
    label_height: Pixels,
) {
    let background = gpui_kit::rgba(0x0b0f14e6);
    let corners = rotated_corners(
        (placement.center.x.as_f32(), placement.center.y.as_f32()),
        label_width.as_f32(),
        label_height.as_f32(),
        placement.angle,
    )
    .map(|(x, y)| point(px(x), px(y)));
    let mut path = PathBuilder::fill();
    path.add_polygon(&corners, true);
    if let Ok(path) = path.build() {
        window.paint_path(path, background);
    }
}

/// 绕 `center` 旋转 `angle` 的变换矩阵（窗口使用 scaled pixels）。
fn rotation_about(center: gpui_kit::Point<Pixels>, angle: f32, scale: f32) -> TransformationMatrix {
    let center_scaled = center.scale(scale);
    let negative_center = point(px(-center.x.as_f32()), px(-center.y.as_f32())).scale(scale);
    TransformationMatrix::unit()
        .translate(center_scaled)
        .rotate(Radians(angle))
        .translate(negative_center)
}

/// 轴对齐检测框的四角（绝对坐标）。
fn rect_points(bounds: Bounds<Pixels>) -> [(f32, f32); 4] {
    let left = bounds.origin.x.as_f32();
    let top = bounds.origin.y.as_f32();
    let right = left + bounds.size.width.as_f32();
    let bottom = top + bounds.size.height.as_f32();
    [(left, top), (right, top), (right, bottom), (left, bottom)]
}

fn placement_from_quad(
    quad: &NormalizedQuad,
    frame: Bounds<Pixels>,
    label_width: Pixels,
    label_height: Pixels,
    gap: Pixels,
    other_quads: &[[(f32, f32); 4]],
) -> Option<LabelPlacement> {
    placement_from_points(
        quad_points(quad, frame),
        frame,
        label_width,
        label_height,
        gap,
        other_quads,
    )
}

pub(super) fn quad_points(quad: &NormalizedQuad, frame: Bounds<Pixels>) -> [(f32, f32); 4] {
    quad.points().map(|point| {
        (
            frame.origin.x.as_f32() + point.x * frame.size.width.as_f32(),
            frame.origin.y.as_f32() + point.y * frame.size.height.as_f32(),
        )
    })
}

/// 条码读取方向（本地宽度边）的角度；没有四角时按水平处理。
fn reading_angle(quad: Option<NormalizedQuad>, frame: Bounds<Pixels>) -> f32 {
    let Some(quad) = quad else {
        return 0.0;
    };
    let [top_left, top_right, ..] = quad_points(&quad, frame);
    upright_angle((top_right.1 - top_left.1).atan2(top_right.0 - top_left.0))
}

/// 根据检测框四角计算标签中心与旋转角。
///
/// 条码的“长边”是本地宽度方向（读取方向）：上边放不下时换到下边。
fn placement_from_points(
    [top_left, top_right, bottom_right, bottom_left]: [(f32, f32); 4],
    frame: Bounds<Pixels>,
    label_width: Pixels,
    label_height: Pixels,
    gap: Pixels,
    other_quads: &[[(f32, f32); 4]],
) -> Option<LabelPlacement> {
    let center = (
        (top_left.0 + top_right.0 + bottom_right.0 + bottom_left.0) / 4.0,
        (top_left.1 + top_right.1 + bottom_right.1 + bottom_left.1) / 4.0,
    );
    let offset = label_height.as_f32() / 2.0 + gap.as_f32();

    // 先试本地“上方”的长边，再试另一条长边。标签始终与边保持固定法向间距，
    // 不再为了塞进画面而平移到框上；放不下时由画面裁剪。
    let above = edge_candidate(
        top_left,
        top_right,
        center,
        offset,
        label_width.as_f32(),
        label_height.as_f32(),
        frame,
        other_quads,
    );
    if !above.collides && above.fits {
        return Some(above.placement);
    }

    let below = edge_candidate(
        bottom_left,
        bottom_right,
        center,
        offset,
        label_width.as_f32(),
        label_height.as_f32(),
        frame,
        other_quads,
    );
    if !below.collides && below.fits {
        return Some(below.placement);
    }

    if !above.collides {
        return Some(above.placement);
    }
    if !below.collides {
        return Some(below.placement);
    }
    None
}

#[derive(Clone, Copy)]
struct EdgeCandidate {
    placement: LabelPlacement,
    fits: bool,
    collides: bool,
}

#[allow(clippy::too_many_arguments)]
fn edge_candidate(
    start: (f32, f32),
    end: (f32, f32),
    center: (f32, f32),
    offset: f32,
    label_width: f32,
    label_height: f32,
    frame: Bounds<Pixels>,
    other_quads: &[[(f32, f32); 4]],
) -> EdgeCandidate {
    let middle = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    let angle = upright_angle((end.1 - start.1).atan2(end.0 - start.0));
    // 用文字方向的法向做偏移，保证标签近边与检测框边严格相距 gap。
    let normal = (-angle.sin(), angle.cos());
    let outward = if (middle.0 - center.0) * normal.0 + (middle.1 - center.1) * normal.1 >= 0.0 {
        normal
    } else {
        (-normal.0, -normal.1)
    };
    let label_center = (middle.0 + outward.0 * offset, middle.1 + outward.1 * offset);
    let corners = rotated_corners(label_center, label_width, label_height, angle);
    let collides = other_quads
        .iter()
        .any(|quad| polygons_intersect(&corners, quad));

    EdgeCandidate {
        placement: label_placement(label_center, angle),
        fits: fits_frame(label_center, label_width, label_height, angle, frame),
        collides,
    }
}

/// 两个凸四边形是否相交（分离轴定理）。
fn polygons_intersect(a: &[(f32, f32); 4], b: &[(f32, f32); 4]) -> bool {
    for polygon in [a, b] {
        for index in 0..4 {
            let (x1, y1) = polygon[index];
            let (x2, y2) = polygon[(index + 1) % 4];
            let axis = (-(y2 - y1), x2 - x1);
            let (amin, amax) = project(a, axis);
            let (bmin, bmax) = project(b, axis);
            if amax <= bmin + 1e-3 || bmax <= amin + 1e-3 {
                return false;
            }
        }
    }
    true
}

fn project(polygon: &[(f32, f32); 4], axis: (f32, f32)) -> (f32, f32) {
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for (x, y) in polygon {
        let value = x * axis.0 + y * axis.1;
        min = min.min(value);
        max = max.max(value);
    }
    (min, max)
}

fn label_placement(center: (f32, f32), angle: f32) -> LabelPlacement {
    LabelPlacement {
        center: point(px(center.0), px(center.1)),
        angle,
    }
}

/// 让文字保持正立：角度限制在 [-90°, 90°]，接近倒转时翻转 180°。
fn upright_angle(mut angle: f32) -> f32 {
    if angle > FRAC_PI_2 {
        angle -= PI;
    } else if angle < -FRAC_PI_2 {
        angle += PI;
    }
    angle
}

fn fits_frame(
    center: (f32, f32),
    width: f32,
    height: f32,
    angle: f32,
    frame: Bounds<Pixels>,
) -> bool {
    let (left, top, right, bottom) = rotated_aabb(center, width, height, angle);
    left >= frame.origin.x.as_f32()
        && top >= frame.origin.y.as_f32()
        && right <= frame.origin.x.as_f32() + frame.size.width.as_f32()
        && bottom <= frame.origin.y.as_f32() + frame.size.height.as_f32()
}

fn rotated_aabb(center: (f32, f32), width: f32, height: f32, angle: f32) -> (f32, f32, f32, f32) {
    let bounds = bounds_of_corners(&rotated_corners(center, width, height, angle));
    let left = bounds.origin.x.as_f32();
    let top = bounds.origin.y.as_f32();
    (
        left,
        top,
        left + bounds.size.width.as_f32(),
        top + bounds.size.height.as_f32(),
    )
}

fn rotated_corners(center: (f32, f32), width: f32, height: f32, angle: f32) -> [(f32, f32); 4] {
    let (sin, cos) = angle.sin_cos();
    let half_width = width / 2.0;
    let half_height = height / 2.0;
    [
        (-half_width, -half_height),
        (half_width, -half_height),
        (half_width, half_height),
        (-half_width, half_height),
    ]
    .map(|(x, y)| (center.0 + x * cos - y * sin, center.1 + x * sin + y * cos))
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_4;

    use gpui_kit::{Bounds, point, px, size};

    use super::*;
    use crate::domain::detection::NormalizedPoint;

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        }
    }

    fn frame() -> Bounds<Pixels> {
        bounds(0.0, 0.0, 640.0, 480.0)
    }

    fn rect_quad(x: f32, y: f32, width: f32, height: f32) -> [(f32, f32); 4] {
        [
            (x, y),
            (x + width, y),
            (x + width, y + height),
            (x, y + height),
        ]
    }

    fn place(
        points: [(f32, f32); 4],
        label_width: Pixels,
        label_height: Pixels,
        other_quads: &[[(f32, f32); 4]],
    ) -> LabelPlacement {
        placement_from_points(
            points,
            frame(),
            label_width,
            label_height,
            px(4.0),
            other_quads,
        )
        .expect("label placement")
    }

    #[test]
    fn label_keeps_a_stable_gap_from_the_box() {
        let placement = place(
            rect_quad(128.0, 96.0, 384.0, 48.0),
            px(120.0),
            px(22.0),
            &[],
        );

        assert!(placement.angle.abs() < 1e-4);
        assert!((placement.center.x.as_f32() - 320.0).abs() < 1e-3);
        // 标签底边与框顶边之间固定 4px。
        let label_bottom = placement.center.y.as_f32() + 11.0;
        assert!((96.0 - label_bottom - 4.0).abs() < 1e-3);
    }

    #[test]
    fn label_switches_side_when_top_is_clipped() {
        let placement = place(rect_quad(128.0, 0.0, 384.0, 48.0), px(120.0), px(22.0), &[]);

        // 下方：y = 48 + 11 + 4
        assert!((placement.center.y.as_f32() - 63.0).abs() < 1e-3);
    }

    #[test]
    fn label_turns_with_a_vertical_barcode() {
        let placement = place(
            [(256.0, 96.0), (256.0, 384.0), (320.0, 384.0), (320.0, 96.0)],
            px(120.0),
            px(22.0),
            &[],
        );

        assert!((placement.angle - FRAC_PI_2).abs() < 1e-4);
        assert!(placement.center.x.as_f32() < 256.0); // 放在竖条码左侧
    }

    #[test]
    fn label_stays_outside_a_full_frame_box() {
        let placement = place(rect_quad(0.0, 0.0, 640.0, 480.0), px(120.0), px(22.0), &[]);

        // 宁可被画面裁剪，也不把标签压到检测框上。
        assert!(placement.center.y.as_f32() < 0.0);
    }

    #[test]
    fn label_avoids_covering_another_detection_box() {
        let detection = rect_quad(200.0, 200.0, 200.0, 40.0);
        // 上方候选标签会被这个框覆盖，因此应换到下方。
        let other = rect_quad(250.0, 150.0, 100.0, 40.0);
        let placement = place(detection, px(120.0), px(22.0), &[other]);

        assert!((placement.center.y.as_f32() - 255.0).abs() < 1e-3);
    }

    #[test]
    fn label_is_skipped_when_both_sides_collide() {
        let detection = rect_quad(200.0, 200.0, 200.0, 40.0);
        let above = rect_quad(250.0, 150.0, 100.0, 40.0);
        let below = rect_quad(250.0, 250.0, 100.0, 40.0);
        assert!(
            placement_from_points(
                detection,
                frame(),
                px(120.0),
                px(22.0),
                px(4.0),
                &[above, below],
            )
            .is_none()
        );
    }

    #[test]
    fn label_near_the_right_edge_is_clipped_not_moved_onto_the_box() {
        let detection = rect_quad(560.0, 100.0, 60.0, 40.0);
        let placement = place(detection, px(128.0), px(22.0), &[detection]);

        let corners = rotated_corners(
            (placement.center.x.as_f32(), placement.center.y.as_f32()),
            128.0,
            22.0,
            placement.angle,
        );
        assert!(!polygons_intersect(&corners, &detection));
    }

    fn quad(
        top_left: (f32, f32),
        top_right: (f32, f32),
        bottom_right: (f32, f32),
        bottom_left: (f32, f32),
    ) -> NormalizedQuad {
        NormalizedQuad {
            top_left: NormalizedPoint::new(top_left.0, top_left.1),
            top_right: NormalizedPoint::new(top_right.0, top_right.1),
            bottom_right: NormalizedPoint::new(bottom_right.0, bottom_right.1),
            bottom_left: NormalizedPoint::new(bottom_left.0, bottom_left.1),
        }
    }

    #[test]
    fn normalized_quad_placement_matches_absolute_points() {
        let placement = placement_from_quad(
            &quad((0.2, 0.2), (0.8, 0.2), (0.8, 0.3), (0.2, 0.3)),
            frame(),
            px(120.0),
            px(22.0),
            px(4.0),
            &[],
        )
        .expect("label placement");

        assert!(placement.angle.abs() < 1e-4);
        assert!((placement.center.x.as_f32() - 320.0).abs() < 1e-3);
        assert!((placement.center.y.as_f32() - 81.0).abs() < 1e-3); // 96 - 11 - 4
    }

    #[test]
    fn reading_angle_follows_the_barcode_edge() {
        let horizontal = quad((0.2, 0.2), (0.8, 0.2), (0.8, 0.3), (0.2, 0.3));
        assert!(reading_angle(Some(horizontal), frame()).abs() < 1e-4);

        let vertical = quad((0.4, 0.2), (0.4, 0.8), (0.5, 0.8), (0.5, 0.2));
        assert!((reading_angle(Some(vertical), frame()) - FRAC_PI_2).abs() < 1e-4);
    }

    #[test]
    fn upright_angle_flips_near_upside_down() {
        assert!((upright_angle(3.0) - (3.0 - PI)).abs() < 1e-6);
        assert!((upright_angle(-3.0) - (-3.0 + PI)).abs() < 1e-6);
        assert!((upright_angle(0.3) - 0.3).abs() < 1e-6);
    }

    #[test]
    fn copy_icon_sits_after_the_text_inside_the_label() {
        let center = point(px(160.0), px(61.0));
        let top_left = point(px(100.0), px(50.0));
        let text_width = px(80.0);
        let icon = copy_icon_center(center, top_left, text_width, px(22.0), 0.0);

        let icon_left = icon.x.as_f32() - COPY_ICON_SIZE / 2.0;
        let expected_left = 100.0 + LABEL_PADDING + 80.0 + COPY_ICON_GAP;
        assert!((icon_left - expected_left).abs() < 1e-3);
        // 垂直居中于标签。
        assert!((icon.y.as_f32() - 61.0).abs() < 1e-3);
    }

    #[test]
    fn copy_icon_rotates_around_the_label_center() {
        let center = point(px(160.0), px(61.0));
        let top_left = point(px(100.0), px(50.0));
        let icon = copy_icon_center(center, top_left, px(80.0), px(22.0), FRAC_PI_2);

        // 标签中心到图标中心原本“向右”偏 34px，旋转 90° 后变成“向下”。
        assert!((icon.x.as_f32() - 160.0).abs() < 1e-3);
        assert!((icon.y.as_f32() - 95.0).abs() < 1e-3);
    }

    #[test]
    fn bounds_of_rotated_corners_centers_on_the_label() {
        let corners = rotated_corners((100.0, 100.0), 80.0, 20.0, FRAC_PI_4);
        let bounds = bounds_of_corners(&corners);

        // 45° 旋转后的包围盒边长是 (80 + 20) / √2。
        let extent = (80.0 + 20.0) / std::f32::consts::SQRT_2;
        assert!((bounds.size.width.as_f32() - extent).abs() < 1e-2);
        assert!((bounds.size.height.as_f32() - extent).abs() < 1e-2);
        assert!((bounds.origin.x.as_f32() + bounds.size.width.as_f32() / 2.0 - 100.0).abs() < 1e-2);
        assert!(
            (bounds.origin.y.as_f32() + bounds.size.height.as_f32() / 2.0 - 100.0).abs() < 1e-2
        );
    }

    #[test]
    fn quad_contains_ignores_the_aabb_corners_of_a_rotated_label() {
        let corners = rotated_corners((100.0, 100.0), 80.0, 20.0, FRAC_PI_4);

        assert!(quad_contains(&corners, 100.0, 100.0));
        // 沿读取方向的点仍在标签内。
        let along = 40.0 * FRAC_PI_4.cos();
        assert!(quad_contains(&corners, 100.0 + along, 100.0 + along));

        // 包围盒左上角不属于旋转后的细长矩形。
        let bounds = bounds_of_corners(&corners);
        let x = bounds.origin.x.as_f32() + 1.0;
        let y = bounds.origin.y.as_f32() + 1.0;
        assert!(!quad_contains(&corners, x, y));
    }

    #[test]
    fn copy_hint_prefers_below_then_flips_above() {
        let frame = bounds(0.0, 0.0, 640.0, 480.0);
        let label = bounds(200.0, 100.0, 100.0, 22.0);
        let hint = hint_bounds(label, px(120.0), px(22.0), frame);

        // 下方：y = 100 + 22 + 6，水平居中：x = 250 - 60。
        assert!((hint.origin.y.as_f32() - 128.0).abs() < 1e-3);
        assert!((hint.origin.x.as_f32() - 190.0).abs() < 1e-3);

        let near_bottom = bounds(200.0, 440.0, 100.0, 22.0);
        let hint = hint_bounds(near_bottom, px(120.0), px(22.0), frame);
        // 上方：y = 440 - 6 - 22。
        assert!((hint.origin.y.as_f32() - 412.0).abs() < 1e-3);
    }

    #[test]
    fn copy_hint_stays_inside_the_frame_horizontally() {
        let frame = bounds(0.0, 0.0, 640.0, 480.0);
        let left = hint_bounds(bounds(4.0, 100.0, 40.0, 22.0), px(120.0), px(22.0), frame);
        assert!((left.origin.x.as_f32() - HINT_MARGIN).abs() < 1e-3);

        let right = hint_bounds(bounds(600.0, 100.0, 36.0, 22.0), px(120.0), px(22.0), frame);
        assert!(
            (right.origin.x.as_f32() + right.size.width.as_f32() - (640.0 - HINT_MARGIN)).abs()
                < 1e-3
        );
    }

    #[test]
    fn copy_hint_is_pushed_inside_when_the_label_is_above_the_frame() {
        let frame = bounds(0.0, 0.0, 640.0, 480.0);
        let hint = hint_bounds(
            bounds(200.0, -30.0, 100.0, 22.0),
            px(120.0),
            px(22.0),
            frame,
        );

        assert!((hint.origin.y.as_f32() - HINT_MARGIN).abs() < 1e-3);
    }

    #[test]
    fn copy_hint_flips_above_when_the_label_is_below_frame_space() {
        let frame = bounds(0.0, 0.0, 640.0, 480.0);
        let hint = hint_bounds(
            bounds(200.0, 470.0, 100.0, 22.0),
            px(120.0),
            px(22.0),
            frame,
        );

        assert!((hint.origin.y.as_f32() - (470.0 - HINT_GAP - 22.0)).abs() < 1e-3);
    }

    #[test]
    fn copy_hint_keeps_the_left_margin_on_tiny_frames() {
        let frame = bounds(0.0, 0.0, 60.0, 60.0);
        let hint = hint_bounds(bounds(10.0, 20.0, 20.0, 10.0), px(120.0), px(22.0), frame);

        assert!((hint.origin.x.as_f32() - HINT_MARGIN).abs() < 1e-3);
    }

    #[test]
    fn label_outer_width_reserves_the_copy_icon() {
        assert!((label_outer_width(px(80.0)).as_f32() - (80.0 + LABEL_CHROME_WIDTH)).abs() < 1e-3);
    }
}
