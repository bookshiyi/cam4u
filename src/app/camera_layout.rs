//! 相机画面布局与主次切换动画。
//!
//! 布局使用绝对坐标：切换时每台相机都从旧矩形插值到新矩形，
//! 因此能同时看到位置和尺寸的变化。

use std::time::Duration;

use gpui_kit::{Animation, AnimationExt, AnyElement, Context, SharedString, div, prelude::*, px};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use crate::domain::camera::CameraId;
use crate::ui::theme;

/// 主次画面切换动画时长。
const LAYOUT_ANIMATION_MS: u64 = 220;

/// 聚焦布局底部次要画面的高度，以及单张次要画面的最大宽度。
const SECONDARY_TILE_HEIGHT: f32 = 160.0;
const SECONDARY_TILE_MAX_WIDTH: f32 = 220.0;

/// 相机画布内容区尺寸（不含左右栏和页面边距）。
#[derive(Clone, Copy)]
pub(super) struct LayoutSize {
    pub(super) width: f32,
    pub(super) height: f32,
}

#[derive(Clone, Copy)]
struct TileRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl TileRect {
    fn lerp(self, target: Self, delta: f32) -> Self {
        Self {
            x: self.x + (target.x - self.x) * delta,
            y: self.y + (target.y - self.y) * delta,
            width: self.width + (target.width - self.width) * delta,
            height: self.height + (target.height - self.height) * delta,
        }
    }
}

/// 主次布局过渡使用 ease-out，让画面切换更有收束感。
fn layout_ease(delta: f32) -> f32 {
    let remaining = 1.0 - delta;
    1.0 - remaining * remaining * remaining
}

fn grid_columns(count: usize) -> usize {
    match count {
        0 | 1 => 1,
        2..=4 => 2,
        _ => 3,
    }
}

/// 计算一种布局下每台相机的位置。`focus` 为 `None` 时是等分网格，
/// 否则该相机占主体、其余相机在底部排成固定最大宽度的小画面。
///
/// 调用方需保证 `focus` 要么为 `None`，要么存在于 `ids` 中。
fn layout_rects(ids: &[&CameraId], focus: Option<&CameraId>, body: LayoutSize) -> Vec<TileRect> {
    debug_assert!(focus.is_none_or(|focused| ids.contains(&focused)));

    let count = ids.len();
    if let Some(focused) = focus
        && count > 1
    {
        let secondary_count = count - 1;
        let gap = theme::TILE_GAP;
        let available = (body.width - gap * (secondary_count as f32 - 1.0)).max(1.0);
        let tile_width = (available / secondary_count as f32).clamp(1.0, SECONDARY_TILE_MAX_WIDTH);
        let total_width =
            tile_width * secondary_count as f32 + gap * (secondary_count as f32 - 1.0);
        let start_x = ((body.width - total_width) / 2.0).max(0.0);
        let tile_height = SECONDARY_TILE_HEIGHT.min(body.height).max(1.0);
        let primary_height = (body.height - tile_height).max(1.0);
        let secondary_y = (body.height - tile_height).max(0.0);
        let mut secondary_index = 0;

        return ids
            .iter()
            .map(|id| {
                if *id == focused {
                    TileRect {
                        x: 0.0,
                        y: 0.0,
                        width: body.width,
                        height: primary_height,
                    }
                } else {
                    let x = start_x + secondary_index as f32 * (tile_width + gap);
                    secondary_index += 1;
                    TileRect {
                        x,
                        y: secondary_y,
                        width: tile_width,
                        height: tile_height,
                    }
                }
            })
            .collect();
    }

    let columns = grid_columns(count);
    let rows = count.div_ceil(columns).max(1);
    let cell_width = body.width / columns as f32;
    let cell_height = body.height / rows as f32;

    ids.iter()
        .enumerate()
        .map(|(index, _)| TileRect {
            x: (index % columns) as f32 * cell_width,
            y: (index / columns) as f32 * cell_height,
            width: cell_width,
            height: cell_height,
        })
        .collect()
}

/// 计算每台相机磁贴当前目标布局下的内部显示区域（减去磁贴间距留白）。
///
/// 用于按实际显示尺寸选择预览纹理分辨率；动画过渡期间仍按目标布局尺寸，
/// 避免过渡过程反复重建纹理。
pub(super) fn tile_display_areas(
    ids: &[&CameraId],
    focus: Option<&CameraId>,
    body: LayoutSize,
) -> Vec<LayoutSize> {
    let gap = theme::TILE_GAP;
    layout_rects(ids, focus, body)
        .into_iter()
        .map(|rect| LayoutSize {
            width: (rect.width - gap).max(1.0),
            height: (rect.height - gap).max(1.0),
        })
        .collect()
}

/// 用绝对坐标绘制相机；切换布局时每个画面从旧矩形插值到新矩形。
pub(super) fn animated_camera_layout(
    cameras: &[CameraTile],
    target_focus: Option<&CameraId>,
    start_focus: Option<&CameraId>,
    body: LayoutSize,
    animation: u64,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let ids: Vec<&CameraId> = cameras.iter().map(|camera| &camera.info.id).collect();
    let has_focus = |focus: Option<&CameraId>| focus.is_some_and(|focused| ids.contains(&focused));
    let target_focus = target_focus.filter(|_| has_focus(target_focus));
    let start_focus = start_focus.filter(|_| has_focus(start_focus));

    let start_rects = layout_rects(&ids, start_focus, body);
    let target_rects = layout_rects(&ids, target_focus, body);
    let duration = Duration::from_millis(LAYOUT_ANIMATION_MS);
    let padding = px(theme::TILE_GAP / 2.0);

    div()
        .relative()
        .size_full()
        .overflow_hidden()
        .children(
            cameras
                .iter()
                .zip(start_rects)
                .zip(target_rects)
                .map(|((camera, from), to)| {
                    let secondary = target_focus.is_some_and(|focused| &camera.info.id != focused);
                    let tile = if secondary {
                        camera.render_thumbnail(cx)
                    } else {
                        camera.render(cx)
                    };

                    div()
                        .id(SharedString::from(format!(
                            "camera-slot-{}",
                            camera.info.id
                        )))
                        .absolute()
                        .left(px(from.x))
                        .top(px(from.y))
                        .w(px(from.width))
                        .h(px(from.height))
                        // 磁贴范围内的点击不再冒泡到预览区，避免误触“空白处”逻辑。
                        // 画面自身的点击处理已先于这里执行。
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(div().size_full().p(padding).child(tile))
                        .with_animation(
                            format!("camera-layout-{animation}-{}", camera.info.id),
                            Animation::new(duration).with_easing(layout_ease),
                            move |element, delta| {
                                let rect = from.lerp(to, delta);
                                element
                                    .left(px(rect.x))
                                    .top(px(rect.y))
                                    .w(px(rect.width))
                                    .h(px(rect.height))
                            },
                        )
                        .into_any_element()
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(width: f32, height: f32) -> LayoutSize {
        LayoutSize { width, height }
    }

    fn ids(names: &[&str]) -> Vec<CameraId> {
        names.iter().map(|name| CameraId::from(*name)).collect()
    }

    fn rects(ids: &[CameraId], focus: Option<&CameraId>, body: LayoutSize) -> Vec<TileRect> {
        let refs: Vec<&CameraId> = ids.iter().collect();
        layout_rects(&refs, focus, body)
    }

    fn assert_rect(rect: TileRect, x: f32, y: f32, width: f32, height: f32) {
        let close = |actual: f32, expected: f32| (actual - expected).abs() < 0.01;
        assert!(
            close(rect.x, x)
                && close(rect.y, y)
                && close(rect.width, width)
                && close(rect.height, height),
            "rect = ({}, {}, {}, {}), expected ({x}, {y}, {width}, {height})",
            rect.x,
            rect.y,
            rect.width,
            rect.height
        );
    }

    #[test]
    fn grid_uses_equal_cells_and_focus_uses_a_large_primary() {
        let ids = ids(&["a", "b", "c"]);
        let body = body(1_000.0, 700.0);

        let grid = rects(&ids, None, body);
        assert_rect(grid[0], 0.0, 0.0, 500.0, 350.0);
        assert_rect(grid[1], 500.0, 0.0, 500.0, 350.0);
        assert_rect(grid[2], 0.0, 350.0, 500.0, 350.0);

        let focus = rects(&ids, Some(&ids[1]), body);
        assert_rect(focus[1], 0.0, 0.0, 1_000.0, 540.0);
        assert_rect(focus[0], 277.0, 540.0, 220.0, 160.0);
        assert_rect(focus[2], 503.0, 540.0, 220.0, 160.0);
    }

    #[test]
    fn secondary_tiles_shrink_to_fit_narrow_layouts() {
        let ids = ids(&["a", "b", "c"]);
        let rects = rects(&ids, Some(&ids[0]), body(200.0, 300.0));

        assert_rect(rects[0], 0.0, 0.0, 200.0, 140.0);
        assert_rect(rects[1], 0.0, 140.0, 97.0, 160.0);
        assert_rect(rects[2], 103.0, 140.0, 97.0, 160.0);
    }

    #[test]
    fn single_camera_focus_keeps_the_full_canvas() {
        let ids = ids(&["a"]);
        let rects = rects(&ids, Some(&ids[0]), body(800.0, 600.0));

        assert_rect(rects[0], 0.0, 0.0, 800.0, 600.0);
    }

    #[test]
    fn display_areas_track_grid_and_focus_layouts() {
        let ids = ids(&["a", "b", "c"]);
        let body = body(1_000.0, 700.0);
        let refs: Vec<&CameraId> = ids.iter().collect();

        let grid = tile_display_areas(&refs, None, body);
        assert_eq!(grid.len(), 3);
        assert!((grid[0].width - (500.0 - theme::TILE_GAP)).abs() < 0.01);
        assert!((grid[0].height - (350.0 - theme::TILE_GAP)).abs() < 0.01);

        let focus = tile_display_areas(&refs, Some(&ids[1]), body);
        assert!((focus[1].width - (1_000.0 - theme::TILE_GAP)).abs() < 0.01);
        assert!((focus[1].height - (540.0 - theme::TILE_GAP)).abs() < 0.01);
        assert!((focus[0].width - (220.0 - theme::TILE_GAP)).abs() < 0.01);
        assert!((focus[0].height - (160.0 - theme::TILE_GAP)).abs() < 0.01);
    }
}
