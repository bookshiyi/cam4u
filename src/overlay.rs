//! 把 ROI 框和扫码结果标签叠加到完整画面（后台渲染，用于 Webhook 图片与截图）。
//!
//! 渲染使用 SVG + `resvg`：ROI 已解码用绿色、仅候选未解码用黄色；解码成功的
//! payload 以深色标签贴近条码读取方向绘制，与预览里的视觉语义保持一致。

use std::sync::{Arc, OnceLock};

use image::{ExtendedColorType, ImageEncoder as _, codecs::png::PngEncoder};
use resvg::usvg::{self, fontdb};

use crate::domain::detection::Detection;
use crate::domain::frame::{Frame, swap_red_blue};
use crate::label_layout::{LabelArea, place_label};

const MAX_LABEL_LINES: usize = 6;
const SUCCESS_COLOR: &str = "#3ddc97";
const WARNING_COLOR: &str = "#ffb020";
const TEXT_COLOR: &str = "#e6edf3";
const LABEL_BACKGROUND: &str = "#0b0f14";

struct FontConfig {
    resolver: usvg::FontdbResolver,
    family: String,
}

fn font_config() -> &'static FontConfig {
    static CONFIG: OnceLock<FontConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let family = [
            "Noto Sans",
            "DejaVu Sans",
            "Liberation Sans",
            "Arial",
            "Helvetica",
            "Segoe UI",
            "Nimbus Sans",
        ]
        .into_iter()
        .find(|name| {
            db.query(&fontdb::Query {
                families: &[fontdb::Family::Name(name)],
                ..Default::default()
            })
            .is_some()
        })
        .map(str::to_string)
        .or_else(|| {
            db.faces()
                .find_map(|face| face.families.first().map(|(name, _)| name.clone()))
        })
        .unwrap_or_else(|| "sans-serif".to_string());
        FontConfig {
            resolver: usvg::FontdbResolver::new(move || Arc::new(db)),
            family,
        }
    })
}

/// 生成带 ROI 框和扫码标签的 RGBA 画面（输入为 BGRA 完整帧）。
pub fn annotated_rgba(
    width: u32,
    height: u32,
    bgra: &[u8],
    detections: &[Detection],
) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 || Frame::expected_pixel_len(width, height) != Some(bgra.len()) {
        return Err("invalid frame dimensions".to_string());
    }
    let mut rgba = bgra.to_vec();
    swap_red_blue(&mut rgba);
    if detections.is_empty() {
        return Ok(rgba);
    }

    let svg = build_overlay_svg(width, height, detections);
    let fonts = font_config();
    let options = usvg::Options {
        font_family: fonts.family.clone(),
        ..Default::default()
    };
    let resolvers = usvg::Resolvers {
        font: &fonts.resolver,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(&svg, &options, &resolvers)
        .map_err(|error| format!("overlay SVG parse failed: {error}"))?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "failed to allocate overlay pixmap".to_string())?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    composite_overlay(&mut rgba, pixmap.data());
    Ok(rgba)
}

/// 生成带 ROI 框和扫码标签的 PNG 字节（输入为 BGRA 完整帧）。
pub fn annotated_png(
    width: u32,
    height: u32,
    bgra: &[u8],
    detections: &[Detection],
) -> Result<Vec<u8>, String> {
    let rgba = annotated_rgba(width, height, bgra, detections)?;
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|error| error.to_string())?;
    Ok(png)
}

fn composite_overlay(base: &mut [u8], overlay: &[u8]) {
    let (base_pixels, _) = base.as_chunks_mut::<4>();
    let (overlay_pixels, _) = overlay.as_chunks::<4>();
    for (destination, source) in base_pixels.iter_mut().zip(overlay_pixels) {
        let alpha = source[3] as u32;
        if alpha == 0 {
            continue;
        }
        if alpha == 255 {
            destination.copy_from_slice(source);
            continue;
        }
        let inverse = 255 - alpha;
        for channel in 0..3 {
            destination[channel] = (source[channel] as u32
                + (destination[channel] as u32 * inverse + 127) / 255)
                .min(255) as u8;
        }
        destination[3] = 255;
    }
}

fn build_overlay_svg(width: u32, height: u32, detections: &[Detection]) -> String {
    let frame_width = width as f32;
    let frame_height = height as f32;
    let scale = (width.min(height) as f32 / 480.0).clamp(1.0, 4.0);
    let stroke_width = 2.0 * scale;
    let font_size = 12.0 * scale;
    let padding = font_size * 0.33;
    let gap = font_size * 0.33;
    let margin = font_size * 0.66;
    let line_height = font_size * 1.2;

    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{frame_width}" height="{frame_height}" viewBox="0 0 {frame_width} {frame_height}">"#
    );
    let all_polygons: Vec<[(f32, f32); 4]> = detections
        .iter()
        .map(|detection| quad_pixels(detection, frame_width, frame_height))
        .collect();

    for (index, (detection, polygon)) in detections.iter().zip(&all_polygons).enumerate() {
        let color = if detection.payload.is_some() {
            SUCCESS_COLOR
        } else {
            WARNING_COLOR
        };
        let points = polygon
            .iter()
            .map(|(x, y)| format!("{x:.2},{y:.2}"))
            .collect::<Vec<_>>()
            .join(" ");
        svg.push_str(&format!(
            r#"<polygon points="{points}" fill="none" stroke="{color}" stroke-width="{stroke_width:.2}" stroke-linejoin="round"/>"#
        ));

        let Some(payload) = detection.payload.as_deref() else {
            continue;
        };
        let sanitized = payload.replace(['\n', '\r'], " ");
        if sanitized.trim().is_empty() {
            continue;
        }
        let max_chars = ((frame_width - margin * 2.0) / (font_size * 0.6)).max(8.0) as usize;
        let lines = wrap_text(&sanitized, max_chars, MAX_LABEL_LINES);
        if lines.is_empty() {
            continue;
        }
        let max_line_chars = lines
            .iter()
            .map(|line| line.chars().count())
            .max()
            .unwrap_or(0);
        let text_width = max_line_chars as f32 * font_size * 0.6;
        let icon_size = font_size * 0.75;
        let icon_gap = font_size * 0.33;
        let label_width = text_width + padding * 2.0 + icon_size + icon_gap;
        let label_height = lines.len() as f32 * line_height + padding * 2.0;
        let other_polygons: Vec<[(f32, f32); 4]> = all_polygons
            .iter()
            .enumerate()
            .filter(|(other_index, _)| *other_index != index)
            .map(|(_, other)| *other)
            .collect();
        let Some(placement) = place_label(
            polygon,
            LabelArea {
                left: margin,
                top: margin,
                right: frame_width - margin,
                bottom: frame_height - margin,
            },
            label_width,
            label_height,
            gap,
            &other_polygons,
        ) else {
            // 上下两侧都会与检测框碰撞时跳过标签，与预览一致（只保留 ROI 框）。
            continue;
        };

        svg.push_str(&format!(
            r#"<g transform="translate({:.2} {:.2}) rotate({:.2})">"#,
            placement.center.0,
            placement.center.1,
            placement.angle.to_degrees()
        ));
        svg.push_str(&format!(
            r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="{:.2}" fill="{LABEL_BACKGROUND}" fill-opacity="0.9"/>"#,
            -label_width / 2.0,
            -label_height / 2.0,
            label_width,
            label_height,
            font_size * 0.33
        ));
        let text_center_x = -label_width / 2.0 + padding + text_width / 2.0;
        for (index, line) in lines.iter().enumerate() {
            let baseline = -label_height / 2.0 + padding + (index as f32 + 0.78) * line_height;
            svg.push_str(&format!(
                r#"<text x="{text_center_x:.2}" y="{baseline:.2}" fill="{TEXT_COLOR}" font-size="{font_size:.2}" text-anchor="middle">{}</text>"#,
                escape_xml(line)
            ));
        }

        let icon_center_x = label_width / 2.0 - padding - icon_size / 2.0;
        let half = icon_size / 2.0;
        let inset = icon_size * 0.22;
        let icon_stroke = (font_size * 0.09).max(1.0);
        svg.push_str(&format!(
            r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="{:.2}" fill="none" stroke="{TEXT_COLOR}" stroke-width="{icon_stroke:.2}"/>"#,
            icon_center_x - half + inset,
            -half,
            icon_size,
            icon_size,
            font_size * 0.08
        ));
        svg.push_str(&format!(
            r#"<rect x="{:.2}" y="{:.2}" width="{:.2}" height="{:.2}" rx="{:.2}" fill="none" stroke="{TEXT_COLOR}" stroke-width="{icon_stroke:.2}"/>"#,
            icon_center_x - half,
            -half + inset,
            icon_size,
            icon_size,
            font_size * 0.08
        ));
        svg.push_str("</g>");
    }
    svg.push_str("</svg>");
    svg
}

fn wrap_text(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let all: Vec<char> = text.chars().collect();
    let capacity = max_chars.saturating_mul(max_lines);
    let mut lines = Vec::new();
    for chunk in all.chunks(max_chars).take(max_lines) {
        lines.push(chunk.iter().collect::<String>());
    }
    if all.len() > capacity
        && let Some(last) = lines.last_mut()
    {
        if last.chars().count() >= max_chars {
            last.pop();
        }
        last.push('…');
    }
    lines
}

fn escape_xml(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            character if character.is_control() => escaped.push(' '),
            character => escaped.push(character),
        }
    }
    escaped
}

fn quad_pixels(detection: &Detection, width: f32, height: f32) -> [(f32, f32); 4] {
    match detection.quad {
        Some(quad) => quad
            .points()
            .map(|point| (point.x * width, point.y * height)),
        None => {
            let rect = detection.rect.clamped();
            let left = rect.x * width;
            let top = rect.y * height;
            let right = (rect.x + rect.width) * width;
            let bottom = (rect.y + rect.height) * height;
            [(left, top), (right, top), (right, bottom), (left, bottom)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::detection::{
        DetectionKind, NormalizedPoint, NormalizedQuad, NormalizedRect, ScanFormat,
    };

    fn detection(
        kind: DetectionKind,
        payload: Option<&str>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    ) -> Detection {
        let quad = NormalizedQuad {
            top_left: NormalizedPoint::new(x, y),
            top_right: NormalizedPoint::new(x + width, y),
            bottom_right: NormalizedPoint::new(x + width, y + height),
            bottom_left: NormalizedPoint::new(x, y + height),
        };
        Detection {
            rect: NormalizedRect {
                x,
                y,
                width,
                height,
            },
            quad: Some(quad),
            kind,
            format: payload.map(|_| ScanFormat::QrCode),
            payload: payload.map(str::to_string),
        }
    }

    #[test]
    fn overlay_svg_contains_green_and_yellow_boxes_and_label() {
        let detections = vec![
            detection(
                DetectionKind::QrCode,
                Some("hello <scan>"),
                0.1,
                0.2,
                0.2,
                0.2,
            ),
            detection(DetectionKind::QrCode, None, 0.6, 0.2, 0.2, 0.2),
        ];
        let svg = build_overlay_svg(640, 480, &detections);
        assert!(svg.contains(SUCCESS_COLOR));
        assert!(svg.contains(WARNING_COLOR));
        assert!(svg.contains("hello &lt;scan&gt;"));
        assert!(svg.contains("<rect"));
        assert!(svg.contains("<text"));
        assert!(svg.matches("<polygon").count() == 2);
    }

    #[test]
    fn skips_label_when_both_sides_collide_with_other_detections() {
        let polygon = [
            (100.0, 100.0),
            (200.0, 100.0),
            (200.0, 150.0),
            (100.0, 150.0),
        ];
        let blocker = [(0.0, 0.0), (640.0, 0.0), (640.0, 480.0), (0.0, 480.0)];
        let area = LabelArea {
            left: 10.0,
            top: 10.0,
            right: 630.0,
            bottom: 470.0,
        };
        let placement = place_label(
            &polygon,
            area,
            100.0,
            30.0,
            5.0,
            std::slice::from_ref(&blocker),
        );
        assert!(
            placement.is_none(),
            "overlay labels must skip rather than cover other detection boxes"
        );
    }

    #[test]
    fn annotated_png_draws_roi_boxes_on_full_frame() {
        let width = 200;
        let height = 120;
        // 均匀灰色 BGRA
        let mut bgra = vec![0u8; width as usize * height as usize * 4];
        let (pixel_chunks, _) = bgra.as_chunks_mut::<4>();
        for pixel in pixel_chunks {
            pixel.copy_from_slice(&[128, 128, 128, 255]);
        }
        let detections = vec![
            detection(DetectionKind::QrCode, Some("GREEN"), 0.1, 0.5, 0.3, 0.25),
            detection(DetectionKind::QrCode, None, 0.6, 0.5, 0.2, 0.25),
        ];
        let png = annotated_png(width, height, &bgra, &detections).expect("annotated png");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let rgba = image::load_from_memory(&png)
            .expect("decode png")
            .to_rgba8();
        assert_eq!(rgba.dimensions(), (width, height));
        // 绿色 ROI 上边 y=60, x=40..100 附近应出现绿色描边。
        let green_hit = (60..=75).any(|y| {
            (60..=80).any(|x| {
                let p = rgba.get_pixel(x, y).0;
                p[1] > p[0].saturating_add(20) && p[1] > p[2].saturating_add(20)
            })
        });
        assert!(green_hit, "expected green ROI stroke pixels");
        let dark_hit = rgba.pixels().any(|pixel| {
            let [r, g, b, _] = pixel.0;
            r < 40 && g < 40 && b < 50
        });
        assert!(dark_hit, "expected dark label background pixels");
        // 黄色 ROI 上边 y=60, x=120..160 附近应出现黄色描边。
        let yellow_hit = (60..=75).any(|y| {
            (130..=150).any(|x| {
                let p = rgba.get_pixel(x, y).0;
                p[0] > p[2].saturating_add(20) && p[1] > p[2].saturating_add(20)
            })
        });
        assert!(yellow_hit, "expected yellow ROI stroke pixels");
    }

    #[test]
    fn annotated_png_without_detections_preserves_pixels() {
        let bgra = vec![10, 20, 30, 255, 40, 50, 60, 255];
        let png = annotated_png(2, 1, &bgra, &[]).expect("png");
        let rgba = image::load_from_memory(&png)
            .expect("decode png")
            .to_rgba8();
        assert_eq!(rgba.get_pixel(0, 0).0, [30, 20, 10, 255]);
        assert_eq!(rgba.get_pixel(1, 0).0, [60, 50, 40, 255]);
    }
}
