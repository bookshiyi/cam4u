//! 条码框纵向细化。
//!
//! zxing-cpp 对一维码返回的定位通常只覆盖扫描线附近的一条窄带，横向范围准确，
//! 但纵向高度不够。这里沿着矩形的短边方向扫描条码的“条纹能量”，把框扩到
//! 条码真实高度，让绿色框完整包住条码。

use super::prepare::Prepared;
use crate::domain::detection::{NormalizedPoint, NormalizedQuad, length, normalize};

const SAMPLE_COUNT: usize = 64;
const SEARCH_STEP: f32 = 1.5;
const MAX_MISSES: u32 = 2;
const PADDING: f32 = 4.0;

/// 在保持中心附近宽度方向不变的前提下，把框沿高度方向扩展。
/// 找不到明显条码纹理时返回 `None`，保留上游原始框。
pub(super) fn expand_to_barcode_height(
    prepared: &Prepared,
    quad: NormalizedQuad,
) -> Option<NormalizedQuad> {
    let image_width = prepared.width() as f32;
    let image_height = prepared.height() as f32;
    let points = quad
        .points()
        .map(|point| (point.x * image_width, point.y * image_height));

    let [top_left, top_right, bottom_right, bottom_left] = points;
    let center = (
        (top_left.0 + top_right.0 + bottom_right.0 + bottom_left.0) * 0.25,
        (top_left.1 + top_right.1 + bottom_right.1 + bottom_left.1) * 0.25,
    );
    let width_vector = (
        ((top_right.0 - top_left.0) + (bottom_right.0 - bottom_left.0)) * 0.5,
        ((top_right.1 - top_left.1) + (bottom_right.1 - bottom_left.1)) * 0.5,
    );
    let height_vector = (
        ((bottom_left.0 - top_left.0) + (bottom_right.0 - top_right.0)) * 0.5,
        ((bottom_left.1 - top_left.1) + (bottom_right.1 - top_right.1)) * 0.5,
    );
    let width_length = length(width_vector);
    let height_length = length(height_vector);
    if width_length < 4.0 {
        return None;
    }

    let width_dir = normalize(width_vector)?;
    let height_dir = normalize(height_vector).unwrap_or((-width_dir.1, width_dir.0));
    let half_width = width_length * 0.5;
    let search_limit = (width_length * 0.9).max(height_length * 0.5);
    let up_limit = search_limit.min(ray_extent(
        center,
        height_dir,
        -1.0,
        image_width,
        image_height,
    ));
    let down_limit = search_limit.min(ray_extent(
        center,
        height_dir,
        1.0,
        image_width,
        image_height,
    ));
    if up_limit < 2.0 && down_limit < 2.0 {
        return None;
    }

    let center_score = center_row_score(prepared, center, width_dir, height_dir, half_width);
    if center_score < 1.0 {
        return None;
    }

    // 用中心行能量的 20% 作为“仍在条码内”的阈值；阈值不低于 1。
    let threshold = (center_score * 0.20).max(1.0);
    let score_at = |distance: f32, sign: f32| {
        row_score(
            prepared,
            (
                center.0 + height_dir.0 * distance * sign,
                center.1 + height_dir.1 * distance * sign,
            ),
            width_dir,
            half_width,
        )
    };
    let up = scan_extent(up_limit, threshold, |distance| score_at(distance, -1.0));
    let down = scan_extent(down_limit, threshold, |distance| score_at(distance, 1.0));

    let extended_height = up + down + PADDING * 2.0;
    if extended_height <= height_length + 0.5 {
        return None;
    }

    // 扫描得到的上/下距离可能不对称，中心要跟着移动。
    let center_shift = (down - up) * 0.5;
    let new_center = (
        center.0 + height_dir.0 * center_shift,
        center.1 + height_dir.1 * center_shift,
    );
    let half_height = extended_height * 0.5;

    let corner = |width_sign: f32, height_sign: f32| {
        NormalizedPoint::unclamped(
            (new_center.0
                + width_dir.0 * half_width * width_sign
                + height_dir.0 * half_height * height_sign)
                / image_width,
            (new_center.1
                + width_dir.1 * half_width * width_sign
                + height_dir.1 * half_height * height_sign)
                / image_height,
        )
    };

    NormalizedQuad::from_corners(
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(1.0, 1.0),
        corner(-1.0, 1.0),
    )
}

fn center_row_score(
    prepared: &Prepared,
    center: (f32, f32),
    width_dir: (f32, f32),
    height_dir: (f32, f32),
    half_width: f32,
) -> f32 {
    // 扫描线可能落在条纹间隙上，取中心附近几行的最大值更稳。
    [-4.0, -2.0, 0.0, 2.0, 4.0]
        .into_iter()
        .map(|offset| {
            row_score(
                prepared,
                (
                    center.0 + height_dir.0 * offset,
                    center.1 + height_dir.1 * offset,
                ),
                width_dir,
                half_width,
            )
        })
        .fold(0.0, f32::max)
}

fn ray_extent(
    center: (f32, f32),
    direction: (f32, f32),
    sign: f32,
    width: f32,
    height: f32,
) -> f32 {
    let dx = direction.0 * sign;
    let dy = direction.1 * sign;
    let tx = if dx.abs() < 1e-6 {
        f32::INFINITY
    } else if dx > 0.0 {
        (width - center.0) / dx
    } else {
        center.0 / -dx
    };
    let ty = if dy.abs() < 1e-6 {
        f32::INFINITY
    } else if dy > 0.0 {
        (height - center.1) / dy
    } else {
        center.1 / -dy
    };
    tx.min(ty).max(0.0)
}

fn scan_extent(max_half_height: f32, threshold: f32, mut score_at: impl FnMut(f32) -> f32) -> f32 {
    let mut distance = 0.0;
    let mut misses = 0;

    while distance < max_half_height {
        distance += SEARCH_STEP;
        if score_at(distance) >= threshold {
            misses = 0;
        } else {
            misses += 1;
            if misses >= MAX_MISSES {
                return (distance - SEARCH_STEP * MAX_MISSES as f32).max(0.0);
            }
        }
    }

    max_half_height
}

/// 沿宽度方向采样一行，返回相邻像素灰度差的平均值。
fn row_score(
    prepared: &Prepared,
    center: (f32, f32),
    width_dir: (f32, f32),
    half_width: f32,
) -> f32 {
    let step = (
        width_dir.0 * half_width * 2.0 / (SAMPLE_COUNT - 1) as f32,
        width_dir.1 * half_width * 2.0 / (SAMPLE_COUNT - 1) as f32,
    );
    let start = (
        center.0 - width_dir.0 * half_width,
        center.1 - width_dir.1 * half_width,
    );

    let mut previous = sample_luma(prepared, start);
    let mut total = 0.0;
    for index in 1..SAMPLE_COUNT {
        let current = sample_luma(
            prepared,
            (
                start.0 + step.0 * index as f32,
                start.1 + step.1 * index as f32,
            ),
        );
        total += (i32::from(current) - i32::from(previous)).unsigned_abs() as f32;
        previous = current;
    }
    total / (SAMPLE_COUNT - 1) as f32
}

fn sample_luma(prepared: &Prepared, point: (f32, f32)) -> u8 {
    let width = prepared.width() as i32;
    let height = prepared.height() as i32;
    let x = point.0.round().clamp(0.0, (width - 1) as f32) as i32;
    let y = point.1.round().clamp(0.0, (height - 1) as f32) as i32;
    prepared.luma()[y as usize * width as usize + x as usize]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::Frame;

    fn striped_frame() -> Frame {
        let (width, height) = (200u32, 200u32);
        let mut pixels = vec![255u8; (width * height * 4) as usize];
        for y in 40..160 {
            for x in (50..150).step_by(4) {
                for px in [x, x + 1] {
                    let index = ((y * width + px) * 4) as usize;
                    pixels[index..index + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
        Frame {
            width,
            height,
            pixels,
            capture_fps: 30.0,
            detections: Default::default(),
        }
    }

    #[test]
    fn expands_a_thin_line_box_to_the_full_barcode_height() {
        let prepared = Prepared::from_frame(&striped_frame()).expect("prepared frame");
        let thin = NormalizedQuad::from_corners(
            NormalizedPoint::new(0.25, 0.4975),
            NormalizedPoint::new(0.75, 0.4975),
            NormalizedPoint::new(0.75, 0.5025),
            NormalizedPoint::new(0.25, 0.5025),
        )
        .expect("thin box");

        let expanded = expand_to_barcode_height(&prepared, thin).expect("expanded box");
        let rect = expanded.bounding_rect();
        assert!(rect.height > 0.4, "expected full height, got {rect:?}");
        assert!(rect.y < 0.3, "expected top of barcode, got {rect:?}");
    }

    #[test]
    fn sampling_outside_the_image_uses_the_edge_pixel() {
        let mut frame = striped_frame();
        let pixel = &mut frame.pixels[0..4];
        pixel.copy_from_slice(&[0, 0, 0, 255]);
        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        assert_eq!(sample_luma(&prepared, (-20.0, -20.0)), 0);
    }

    #[test]
    fn ray_extent_stops_at_frame_edges() {
        assert!((ray_extent((100.0, 100.0), (1.0, 0.0), 1.0, 200.0, 200.0) - 100.0).abs() < 1e-5);
        assert!((ray_extent((100.0, 100.0), (0.0, 1.0), -1.0, 200.0, 200.0) - 100.0).abs() < 1e-5);
    }
}
