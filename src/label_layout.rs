//! 预览与导出叠加共用的标签几何：旋转框、避让与上下放置。
//!
//! 这里只处理像素坐标下的纯几何，不依赖 GPUI 或 SVG；预览层与截图/Webhook
//! 叠加层各自负责字体排版与绘制，但标签放在框的哪一侧、是否碰撞和旋转角度
//! 共用这一份实现。

use std::f32::consts::{FRAC_PI_2, PI};

/// 标签中心与旋转角（像素坐标）。
#[derive(Clone, Copy)]
pub(crate) struct LabelPlacement {
    pub center: (f32, f32),
    pub angle: f32,
}

/// 标签必须保持在其中的画面矩形（像素坐标）。
#[derive(Clone, Copy)]
pub(crate) struct LabelArea {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl LabelArea {
    pub(crate) fn from_bounds(origin: (f32, f32), size: (f32, f32), margin: f32) -> Self {
        Self {
            left: origin.0 + margin,
            top: origin.1 + margin,
            right: origin.0 + size.0 - margin,
            bottom: origin.1 + size.1 - margin,
        }
    }
}

#[derive(Clone, Copy)]
struct Candidate {
    center: (f32, f32),
    angle: f32,
    fits: bool,
    collides: bool,
}

/// 优先放在框的“上方”长边外，放不下时换另一侧；两侧都会压住其他检测框时跳过。
///
/// `polygon` 顺序为左上、右上、右下、左下。两条长边与框保持固定法向间距，
/// 空间不足时宁可被画面裁剪（只要求不压住检测框），也不把标签移到框上。
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_label(
    polygon: &[(f32, f32); 4],
    area: LabelArea,
    label_width: f32,
    label_height: f32,
    gap: f32,
    other_polygons: &[[(f32, f32); 4]],
) -> Option<LabelPlacement> {
    let center = (
        polygon.iter().map(|point| point.0).sum::<f32>() / 4.0,
        polygon.iter().map(|point| point.1).sum::<f32>() / 4.0,
    );
    let offset = label_height / 2.0 + gap;
    let above = edge_candidate(
        polygon[0],
        polygon[1],
        center,
        offset,
        label_width,
        label_height,
        area,
        other_polygons,
    );
    let below = edge_candidate(
        polygon[3],
        polygon[2],
        center,
        offset,
        label_width,
        label_height,
        area,
        other_polygons,
    );
    let chosen = if !above.collides && above.fits {
        above
    } else if !below.collides && below.fits {
        below
    } else if !above.collides {
        above
    } else if !below.collides {
        below
    } else {
        return None;
    };
    Some(LabelPlacement {
        center: chosen.center,
        angle: chosen.angle,
    })
}

#[allow(clippy::too_many_arguments)]
fn edge_candidate(
    start: (f32, f32),
    end: (f32, f32),
    barcode_center: (f32, f32),
    offset: f32,
    label_width: f32,
    label_height: f32,
    area: LabelArea,
    other_polygons: &[[(f32, f32); 4]],
) -> Candidate {
    let middle = ((start.0 + end.0) / 2.0, (start.1 + end.1) / 2.0);
    let angle = upright_angle((end.1 - start.1).atan2(end.0 - start.0));
    let normal = (-angle.sin(), angle.cos());
    let outward = if (middle.0 - barcode_center.0) * normal.0
        + (middle.1 - barcode_center.1) * normal.1
        >= 0.0
    {
        normal
    } else {
        (-normal.0, -normal.1)
    };
    let center = (middle.0 + outward.0 * offset, middle.1 + outward.1 * offset);
    let corners = rotated_corners(center, label_width, label_height, angle);
    let fits = corners
        .iter()
        .all(|(x, y)| *x >= area.left && *y >= area.top && *x <= area.right && *y <= area.bottom);
    let collides = other_polygons
        .iter()
        .any(|polygon| polygons_intersect(&corners, polygon));
    Candidate {
        center,
        angle,
        fits,
        collides,
    }
}

/// 让文字保持正立：角度限制在 [-90°, 90°]，接近倒转时翻转 180°。
pub(crate) fn upright_angle(mut angle: f32) -> f32 {
    if angle > FRAC_PI_2 {
        angle -= PI;
    } else if angle < -FRAC_PI_2 {
        angle += PI;
    }
    angle
}

/// 绕中心旋转的矩形四角。
pub(crate) fn rotated_corners(
    center: (f32, f32),
    width: f32,
    height: f32,
    angle: f32,
) -> [(f32, f32); 4] {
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

/// 两个凸四边形是否相交（分离轴定理）。
pub(crate) fn polygons_intersect(a: &[(f32, f32); 4], b: &[(f32, f32); 4]) -> bool {
    for polygon in [a, b] {
        for index in 0..4 {
            let (x1, y1) = polygon[index];
            let (x2, y2) = polygon[(index + 1) % 4];
            let axis = (-(y2 - y1), x2 - x1);
            let (amin, amax) = project(polygon, axis);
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
