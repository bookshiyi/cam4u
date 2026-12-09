//! 相机能力列表的纯逻辑：去重、排序、打开时的候选优先级。

use crate::domain::camera::{PixelFormat, StreamFormat};

/// 去掉完全相同的 `分辨率 + 像素格式 + 帧率`，并按「面积 → 格式 → 帧率」排序。
///
/// 这里保留全部帧率组合，供设置面板拆分「分辨率 / 格式 / FPS」三个下拉框。
pub fn normalize_formats(candidates: impl IntoIterator<Item = StreamFormat>) -> Vec<StreamFormat> {
    let mut formats: Vec<StreamFormat> = candidates.into_iter().collect();
    formats.sort();
    formats.dedup();
    formats.sort_by_key(|candidate| {
        (
            candidate.width * candidate.height,
            candidate.pixel_format.clone(),
            candidate.frame_rate,
        )
    });
    formats
}

/// 相机打开时的候选顺序：过滤过小/无帧率格式，再按吞吐量和 MJPEG 偏好排序。
pub fn rank_formats(candidates: impl IntoIterator<Item = StreamFormat>) -> Vec<StreamFormat> {
    let mut formats = normalize_formats(candidates);
    formats.retain(|format| format.width >= 320 && format.height >= 240 && format.frame_rate > 0);

    // 有可用的 1080p 及以下格式时不默认拉满 4K；避免打开时直接把 CPU/带宽吃满。
    // 只有当低分辨率格式帧率不低于 10fps 时才做这个限制，避免为了降分辨率
    // 反而选到一个几乎不能用的低帧率组合。
    if formats
        .iter()
        .any(|format| format.width <= 1920 && format.height <= 1080 && format.frame_rate >= 10)
    {
        formats.retain(|format| format.width <= 1920 && format.height <= 1080);
    }

    formats.sort_by(|left, right| score(right).total_cmp(&score(left)));
    formats
}

fn score(format: &StreamFormat) -> f64 {
    let area = f64::from(format.width) * f64::from(format.height);
    let fps = f64::from(format.frame_rate);
    let format_bonus = if format.pixel_format == PixelFormat::Mjpeg {
        1.15
    } else {
        1.0
    };
    // 对超过 720p 的格式轻微降权；1080p 以上已在候选阶段尽量过滤。
    let resolution_penalty = if format.width > 1280 || format.height > 720 {
        0.9
    } else {
        1.0
    };
    area * fps * format_bonus * resolution_penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(width: u32, height: u32, pixel_format: PixelFormat, fps: u32) -> StreamFormat {
        StreamFormat::new(width, height, pixel_format, fps)
    }

    #[test]
    fn keeps_every_distinct_frame_rate() {
        let formats = normalize_formats([
            format(640, 480, PixelFormat::Mjpeg, 15),
            format(640, 480, PixelFormat::Mjpeg, 30),
            format(640, 480, PixelFormat::Mjpeg, 30),
            format(640, 480, PixelFormat::Yuyv, 30),
        ]);

        assert_eq!(formats.len(), 3);
        assert!(
            formats
                .iter()
                .any(|f| f.pixel_format == PixelFormat::Mjpeg && f.frame_rate == 15)
        );
        assert!(
            formats
                .iter()
                .any(|f| f.pixel_format == PixelFormat::Mjpeg && f.frame_rate == 30)
        );
        assert!(
            formats
                .iter()
                .any(|f| f.pixel_format == PixelFormat::Yuyv && f.frame_rate == 30)
        );
    }

    #[test]
    fn sorts_by_area_then_format_then_frame_rate() {
        let formats = normalize_formats([
            format(1280, 720, PixelFormat::Yuyv, 30),
            format(640, 480, PixelFormat::Yuyv, 30),
            format(640, 480, PixelFormat::Mjpeg, 30),
            format(640, 480, PixelFormat::Mjpeg, 15),
        ]);

        let labels: Vec<_> = formats
            .iter()
            .map(|f| (f.width, f.height, f.pixel_format.as_str(), f.frame_rate))
            .collect();
        assert_eq!(
            labels,
            vec![
                (640, 480, "MJPEG", 15),
                (640, 480, "MJPEG", 30),
                (640, 480, "YUYV", 30),
                (1280, 720, "YUYV", 30),
            ]
        );
    }

    #[test]
    fn rank_prefers_mjpeg_and_usable_sizes() {
        let formats = rank_formats([
            format(160, 120, PixelFormat::Yuyv, 30),
            format(640, 480, PixelFormat::Yuyv, 30),
            format(640, 480, PixelFormat::Mjpeg, 30),
            format(1280, 720, PixelFormat::Mjpeg, 30),
        ]);

        assert_eq!(
            formats.first(),
            Some(&format(1280, 720, PixelFormat::Mjpeg, 30))
        );
        assert!(formats.iter().all(|f| f.width >= 320 && f.height >= 240));
        assert!(
            formats
                .iter()
                .position(|f| f.pixel_format == PixelFormat::Mjpeg)
                < formats
                    .iter()
                    .position(|f| f.pixel_format == PixelFormat::Yuyv)
        );
    }

    #[test]
    fn avoids_4k_when_1080p_is_available() {
        let formats = rank_formats([
            format(3840, 2160, PixelFormat::Mjpeg, 30),
            format(1920, 1080, PixelFormat::Mjpeg, 30),
        ]);
        assert!(
            formats
                .iter()
                .all(|format| format.width <= 1920 && format.height <= 1080)
        );
    }

    #[test]
    fn keeps_4k_when_only_low_fps_1080p_is_available() {
        let formats = rank_formats([
            format(3840, 2160, PixelFormat::Mjpeg, 30),
            format(1920, 1080, PixelFormat::Mjpeg, 5),
        ]);
        assert!(
            formats
                .iter()
                .any(|format| format.width == 3840 && format.height == 2160)
        );
    }

    #[test]
    fn empty_input_is_empty_output() {
        assert!(normalize_formats([]).is_empty());
        assert!(rank_formats([]).is_empty());
    }
}
