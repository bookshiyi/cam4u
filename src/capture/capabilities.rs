//! 相机能力列表的纯逻辑：去重、排序、打开时的候选优先级。

use crate::domain::camera::{PixelFormat, StreamFormat};

/// 去掉完全相同的 `分辨率 + 像素格式 + 帧率`，并按「面积 → 格式 → 帧率」排序。
///
/// 这里保留全部帧率组合，供相机信息条拆分「分辨率 / 格式 / FPS」三个下拉框。
pub fn normalize_formats(candidates: impl IntoIterator<Item = StreamFormat>) -> Vec<StreamFormat> {
    let mut formats: Vec<StreamFormat> = candidates.into_iter().collect();
    formats.sort();
    formats.dedup();
    formats.sort_by_key(|candidate| {
        (
            candidate.width * candidate.height,
            candidate.pixel_format,
            candidate.frame_rate,
        )
    });
    formats
}

/// 过滤掉后端实际无法设置的帧率组合。
///
/// nokhwa 0.10 的 macOS（AVFoundation）后端会把每个帧率区间的上下限都展开成
/// 独立格式，例如内置 FaceTime 相机的 1080p 区间是 15–30，就会同时列出
/// 15 和 30；但 `set_all` 只接受区间上限，区间下限必然被拒绝。这里在同一
/// 「分辨率 + 像素格式」内只保留最高帧率。其他平台按离散帧率上报，保持原样。
pub fn settable_formats(candidates: impl IntoIterator<Item = StreamFormat>) -> Vec<StreamFormat> {
    let formats: Vec<StreamFormat> = candidates.into_iter().collect();
    if cfg!(target_os = "macos") {
        keep_highest_frame_rate(formats)
    } else {
        formats
    }
}

/// 按「分辨率 + 像素格式」只保留最高帧率。
fn keep_highest_frame_rate(formats: Vec<StreamFormat>) -> Vec<StreamFormat> {
    formats
        .iter()
        .copied()
        .filter(|format| {
            let highest = formats
                .iter()
                .filter(|other| {
                    other.width == format.width
                        && other.height == format.height
                        && other.pixel_format == format.pixel_format
                })
                .map(|other| other.frame_rate)
                .max()
                .unwrap_or(format.frame_rate);
            format.frame_rate == highest
        })
        .collect()
}

/// 相机打开时的候选顺序：过滤过小/无帧率格式，再按吞吐量和 MJPEG 偏好排序。
pub fn rank_formats(candidates: impl IntoIterator<Item = StreamFormat>) -> Vec<StreamFormat> {
    let mut formats = settable_formats(normalize_formats(candidates));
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

/// 把用户指定的格式放到候选队首；其余候选保持原有优先级。
///
/// 用户手动选过的格式是明确意图：即使它不在默认排名靠前的位置（例如为了
/// 避开带宽不足而选了 640×480），重试时也应该先尝试它。
pub fn prioritize_preferred(
    ranked: Vec<StreamFormat>,
    preferred: Option<StreamFormat>,
) -> Vec<StreamFormat> {
    let Some(preferred) = preferred else {
        return ranked;
    };
    let mut candidates = Vec::with_capacity(ranked.len() + 1);
    candidates.push(preferred);
    candidates.extend(ranked.into_iter().filter(|format| *format != preferred));
    candidates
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
    fn user_preferred_format_is_tried_first() {
        let ranked = rank_formats([
            format(1920, 1080, PixelFormat::Mjpeg, 60),
            format(640, 480, PixelFormat::Mjpeg, 30),
        ]);
        let preferred = format(640, 480, PixelFormat::Mjpeg, 30);
        let candidates = prioritize_preferred(ranked.clone(), Some(preferred));

        assert_eq!(candidates.first(), Some(&preferred));
        // 仍然保留其余候选，指定格式失败时可以回退。
        assert_eq!(candidates.len(), ranked.len());
        assert_eq!(candidates.iter().filter(|f| **f == preferred).count(), 1);
    }

    #[test]
    fn a_preference_outside_the_ranking_is_kept_as_an_extra_attempt() {
        let ranked = rank_formats([format(1280, 720, PixelFormat::Mjpeg, 30)]);
        // 例如 HDMI 输入分辨率变化后，旧选择已不在枚举结果里。
        let preferred = format(640, 480, PixelFormat::Mjpeg, 15);
        let candidates = prioritize_preferred(ranked.clone(), Some(preferred));

        assert_eq!(candidates, vec![preferred, ranked[0]]);
    }

    #[test]
    fn without_a_preference_the_ranking_is_unchanged() {
        let ranked = rank_formats([format(1280, 720, PixelFormat::Mjpeg, 30)]);
        assert_eq!(prioritize_preferred(ranked.clone(), None), ranked);
    }

    #[test]
    fn empty_input_is_empty_output() {
        assert!(normalize_formats([]).is_empty());
        assert!(rank_formats([]).is_empty());
    }

    #[test]
    fn keeps_only_the_highest_frame_rate_per_mode() {
        let formats = keep_highest_frame_rate(vec![
            format(1920, 1080, PixelFormat::Yuyv, 15),
            format(1920, 1080, PixelFormat::Yuyv, 30),
            format(1920, 1080, PixelFormat::Mjpeg, 15),
            format(1920, 1080, PixelFormat::Mjpeg, 30),
            format(1280, 720, PixelFormat::Yuyv, 60),
        ]);

        assert_eq!(
            formats,
            vec![
                format(1920, 1080, PixelFormat::Yuyv, 30),
                format(1920, 1080, PixelFormat::Mjpeg, 30),
                format(1280, 720, PixelFormat::Yuyv, 60),
            ]
        );
    }

    #[test]
    fn keeps_a_mode_with_a_single_frame_rate() {
        let formats = keep_highest_frame_rate(vec![format(1920, 1080, PixelFormat::Yuyv, 15)]);
        assert_eq!(formats, vec![format(1920, 1080, PixelFormat::Yuyv, 15)]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_keep_every_listed_frame_rate() {
        let input = [
            format(1920, 1080, PixelFormat::Yuyv, 15),
            format(1920, 1080, PixelFormat::Yuyv, 30),
        ];
        assert_eq!(settable_formats(input), input);
    }
}
