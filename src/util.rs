//! 与业务无关的小工具，供各层复用。
//!
//! 这里只放纯函数与可跨帧复用的辅助结构，避免 `capture` / `vision` / `app`
//! 为了复用而互相依赖；快速缩放辅助 [`resize_gray`] / [`resize_bgra`] 共用
//! [`ResizeScratch`] 里的权重缓存与临时缓冲。

use std::any::Any;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{LazyLock, Once};

pub(crate) const BYTES_PER_MIB: f64 = 1_048_576.0;

/// 按比例缩放到最长边不超过 `max_dim`。
pub(crate) fn fit_within(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim || longest == 0 {
        return (width, height);
    }
    let scale = max_dim as f32 / longest as f32;
    let scaled_width = ((width as f32 * scale).round() as u32).max(1);
    let scaled_height = ((height as f32 * scale).round() as u32).max(1);
    (scaled_width, scaled_height)
}

/// 固定点缩放的权重总和（1.0 用 `1 << 16` 表示）。
const RESIZE_WEIGHT_ONE: i32 = 1 << 16;
/// 水平滤波结果保留 6 位小数（用于避免两阶段都取整造成误差累积）。
const HORIZONTAL_ROUND_SHIFT: u32 = 10;
const HORIZONTAL_ROUND_ADD: i32 = 1 << (HORIZONTAL_ROUND_SHIFT - 1);
/// 垂直滤波输入带 6 位小数，权重占 16 位，最终右移 22 位。
const VERTICAL_ROUND_SHIFT: u32 = 22;
const VERTICAL_ROUND_ADD: i32 = 1 << (VERTICAL_ROUND_SHIFT - 1);

/// 一维可分离重采样的预计算权重。
///
/// 使用与 `image::imageops::FilterType::Triangle` 等价的三角核：
/// 目标像素中心为 `(out + 0.5) * src / dst`，下采样时按缩放比例扩大核半径
/// 以覆盖全部源像素（避免走样）；权重归一化为 16 位定点数。
#[derive(Debug, Default)]
struct Taps {
    /// 当前权重表对应的 `(src_len, dst_len)`；尺寸不变时直接复用。
    key: Option<(u32, u32)>,
    /// 每个目标坐标的权重在 `weights` 中的起止偏移，长度为 `dst + 1`。
    offsets: Vec<u32>,
    /// 每个目标坐标对应的第一个源下标。
    starts: Vec<u32>,
    /// 归一化后的定点权重，同一目标的所有权重之和恒为 [`RESIZE_WEIGHT_ONE`]。
    weights: Vec<i32>,
}

impl Taps {
    /// 确保权重表对应给定尺寸；返回是否实际重建了权重表。
    fn ensure(&mut self, src_len: u32, dst_len: u32) -> bool {
        let key = (src_len, dst_len);
        if self.key == Some(key) {
            return false;
        }
        self.key = Some(key);
        self.offsets.clear();
        self.starts.clear();
        self.weights.clear();
        self.offsets.reserve(dst_len as usize + 1);
        self.starts.reserve(dst_len as usize);
        self.offsets.push(0);

        let ratio = src_len as f32 / dst_len as f32;
        let sratio = ratio.max(1.0);
        let support = sratio;
        let max_src = i64::from(src_len) - 1;

        for out in 0..dst_len {
            let input = (out as f32 + 0.5) * ratio;
            let left = ((input - support).floor() as i64).clamp(0, max_src) as u32;
            let right = ((input + support).ceil() as i64)
                .clamp(i64::from(left) + 1, i64::from(src_len)) as u32;
            // 与 image crate 一致：核以像素中心为 0，输入坐标减 0.5。
            let center = input - 0.5;

            let mut total = 0.0f32;
            for x in left..right {
                total += triangle_kernel((x as f32 - center) / sratio);
            }

            self.starts.push(left);
            let base = self.weights.len();
            if total > 0.0 {
                let mut fixed_sum = 0i32;
                for x in left..right {
                    let weight = triangle_kernel((x as f32 - center) / sratio) / total;
                    let fixed = (weight * RESIZE_WEIGHT_ONE as f32).round() as i32;
                    self.weights.push(fixed);
                    fixed_sum += fixed;
                }
                normalize_fixed_weights(&mut self.weights, base, fixed_sum);
            } else {
                // 理论上不会发生；退化时退化为最近邻，保持权重和不变。
                self.weights.push(RESIZE_WEIGHT_ONE);
            }
            self.offsets.push(self.weights.len() as u32);
        }
        true
    }
}

fn triangle_kernel(x: f32) -> f32 {
    (1.0 - x.abs()).max(0.0)
}

/// 把舍入误差修正到权重里，保证所有权重之和精确等于 [`RESIZE_WEIGHT_ONE`]。
fn normalize_fixed_weights(weights: &mut [i32], base: usize, fixed_sum: i32) {
    let diff = RESIZE_WEIGHT_ONE - fixed_sum;
    if diff == 0 {
        return;
    }
    let end = weights.len();
    if diff > 0 {
        // 正误差加到权重最大的 tap 上，避免把极小权重抬得过高。
        let mut max_index = base;
        for index in (base + 1)..end {
            if weights[index] > weights[max_index] {
                max_index = index;
            }
        }
        weights[max_index] += diff;
        return;
    }

    // 负误差（极端缩放比例下才可能超过最大权重）：逐项减 1，保持非负。
    let mut remaining = -diff;
    while remaining > 0 {
        for weight in &mut weights[base..end] {
            if remaining == 0 {
                break;
            }
            if *weight > 0 {
                *weight -= 1;
                remaining -= 1;
            }
        }
    }
}

/// 可跨帧复用的快速缩放缓冲。
///
/// 缓冲在多次缩放下保留容量，并按 `(src_len, dst_len)` 缓存水平/垂直权重表；
/// 供视觉线程或 UI 预览线程各自独占复用，不要在多线程间共享同一个实例。
#[derive(Debug, Default)]
pub(crate) struct ResizeScratch {
    /// 水平滤波后的中间图（`dst_width × src_height × 通道数`，每个通道 u16 定点数）。
    intermediate: Vec<u16>,
    /// 垂直滤波累加行（`dst_width × 通道数`）。
    accumulator: Vec<i32>,
    horizontal: Taps,
    vertical: Taps,
}

fn checked_pixel_len(width: u32, height: u32, channels: usize) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(channels)
}

/// 快速可分离灰度下采样（三角/双线性等效滤波）。
///
/// - 使用 16 位定点权重、水平方向保留 6 位小数，结果与 `image` 的
///   `FilterType::Triangle` 数值高度一致（平均误差远小于 1 灰阶），且不需要
///   构造 f32 中间图；
/// - `dst` 与 `scratch` 都会跨调用复用容量，并按尺寸缓存权重表，减少每帧
///   大块内存分配和权重重算；
/// - 源数据长度或尺寸非法时返回 `None`，不修改输出尺寸之外的语义。
pub(crate) fn resize_gray(
    src: &[u8],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    dst: &mut Vec<u8>,
    scratch: &mut ResizeScratch,
) -> Option<()> {
    let src_len = checked_pixel_len(src_width, src_height, 1)?;
    let dst_len = checked_pixel_len(dst_width, dst_height, 1)?;
    if src_width == 0
        || src_height == 0
        || dst_width == 0
        || dst_height == 0
        || src.len() != src_len
    {
        return None;
    }
    dst.resize(dst_len, 0);
    if src_width == dst_width && src_height == dst_height {
        dst.copy_from_slice(src);
        return Some(());
    }

    let ResizeScratch {
        intermediate,
        accumulator,
        horizontal,
        vertical,
    } = scratch;
    horizontal.ensure(src_width, dst_width);
    vertical.ensure(src_height, dst_height);

    let mid_len = checked_pixel_len(dst_width, src_height, 1)?;
    intermediate.resize(mid_len, 0);

    let src_stride = src_width as usize;
    let dst_stride = dst_width as usize;
    for y in 0..src_height as usize {
        let src_row = &src[y * src_stride..(y + 1) * src_stride];
        let mid_row = &mut intermediate[y * dst_stride..(y + 1) * dst_stride];
        for x in 0..dst_stride {
            let tap_start = horizontal.offsets[x] as usize;
            let tap_end = horizontal.offsets[x + 1] as usize;
            let source_start = horizontal.starts[x] as usize;
            let taps = tap_end - tap_start;
            let values = &src_row[source_start..source_start + taps];
            let weights = &horizontal.weights[tap_start..tap_end];
            let mut sum = 0i32;
            for (&value, &weight) in values.iter().zip(weights) {
                sum += i32::from(value) * weight;
            }
            mid_row[x] = ((sum + HORIZONTAL_ROUND_ADD) >> HORIZONTAL_ROUND_SHIFT) as u16;
        }
    }

    accumulator.resize(dst_stride, 0);
    for y in 0..dst_height as usize {
        let tap_start = vertical.offsets[y] as usize;
        let tap_end = vertical.offsets[y + 1] as usize;
        let source_start = vertical.starts[y] as usize;
        let weights = &vertical.weights[tap_start..tap_end];

        accumulator.fill(0);
        for (tap, &weight) in weights.iter().enumerate() {
            let source_row = &intermediate
                [(source_start + tap) * dst_stride..(source_start + tap + 1) * dst_stride];
            for (accumulator, &value) in accumulator.iter_mut().zip(source_row) {
                *accumulator += i32::from(value) * weight;
            }
        }
        let out_row = &mut dst[y * dst_stride..(y + 1) * dst_stride];
        for (out, &value) in out_row.iter_mut().zip(accumulator.iter()) {
            *out = ((value + VERTICAL_ROUND_ADD) >> VERTICAL_ROUND_SHIFT).clamp(0, 255) as u8;
        }
    }
    Some(())
}

/// 快速可分离 BGRA8 下采样（同样适用于 RGBA8：只按 4 个通道分别插值，不关心字节序）。
///
/// 供预览/缩略图降采样复用：使用与 [`resize_gray`] 相同的三角核定点实现，
/// `dst` 与 `scratch` 可跨帧复用。
pub(crate) fn resize_bgra(
    src: &[u8],
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    dst: &mut Vec<u8>,
    scratch: &mut ResizeScratch,
) -> Option<()> {
    const CHANNELS: usize = 4;
    let src_len = checked_pixel_len(src_width, src_height, CHANNELS)?;
    let dst_len = checked_pixel_len(dst_width, dst_height, CHANNELS)?;
    if src_width == 0
        || src_height == 0
        || dst_width == 0
        || dst_height == 0
        || src.len() != src_len
    {
        return None;
    }
    dst.resize(dst_len, 0);
    if src_width == dst_width && src_height == dst_height {
        dst.copy_from_slice(src);
        return Some(());
    }

    let ResizeScratch {
        intermediate,
        accumulator,
        horizontal,
        vertical,
    } = scratch;
    horizontal.ensure(src_width, dst_width);
    vertical.ensure(src_height, dst_height);

    let mid_len = checked_pixel_len(dst_width, src_height, CHANNELS)?;
    intermediate.resize(mid_len, 0);

    let src_stride = src_width as usize * CHANNELS;
    let dst_stride = dst_width as usize * CHANNELS;
    for y in 0..src_height as usize {
        let src_row = &src[y * src_stride..(y + 1) * src_stride];
        let mid_row = &mut intermediate[y * dst_stride..(y + 1) * dst_stride];
        for x in 0..dst_width as usize {
            let tap_start = horizontal.offsets[x] as usize;
            let tap_end = horizontal.offsets[x + 1] as usize;
            let source_start = horizontal.starts[x] as usize;
            let weights = &horizontal.weights[tap_start..tap_end];
            let mut channels = [0i32; CHANNELS];
            for (tap, &weight) in weights.iter().enumerate() {
                let offset = (source_start + tap) * CHANNELS;
                for (channel, accumulator) in channels.iter_mut().enumerate() {
                    *accumulator += i32::from(src_row[offset + channel]) * weight;
                }
            }
            let out_offset = x * CHANNELS;
            for (channel, &value) in channels.iter().enumerate() {
                mid_row[out_offset + channel] =
                    ((value + HORIZONTAL_ROUND_ADD) >> HORIZONTAL_ROUND_SHIFT) as u16;
            }
        }
    }

    accumulator.resize(dst_stride, 0);
    for y in 0..dst_height as usize {
        let tap_start = vertical.offsets[y] as usize;
        let tap_end = vertical.offsets[y + 1] as usize;
        let source_start = vertical.starts[y] as usize;
        let weights = &vertical.weights[tap_start..tap_end];

        accumulator.fill(0);
        for (tap, &weight) in weights.iter().enumerate() {
            let source_row = &intermediate
                [(source_start + tap) * dst_stride..(source_start + tap + 1) * dst_stride];
            for (accumulator, &value) in accumulator.iter_mut().zip(source_row) {
                *accumulator += i32::from(value) * weight;
            }
        }
        let out_row = &mut dst[y * dst_stride..(y + 1) * dst_stride];
        for (out, &value) in out_row.iter_mut().zip(accumulator.iter()) {
            *out = ((value + VERTICAL_ROUND_ADD) >> VERTICAL_ROUND_SHIFT).clamp(0, 255) as u8;
        }
    }
    Some(())
}

/// `CAM4U_DEBUG_DETECTIONS` 开关；只读取一次环境变量，避免热路径反复访问。
pub(crate) fn debug_detections() -> bool {
    static DEBUG: LazyLock<bool> = LazyLock::new(|| env_flag("CAM4U_DEBUG_DETECTIONS"));
    *DEBUG
}

/// 把字节数格式化成易读单位。
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;

    if bytes >= GIB {
        format!("{:.1} GB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes / KIB)
    } else {
        format!("{} B", bytes as u64)
    }
}

/// 读取布尔环境变量：`1/true/yes/on` 视为开启，其余视为关闭。
pub(crate) fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| parse_flag(&value))
        .unwrap_or(false)
}

fn parse_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// 本地数据文件的完整路径：`env_name` 指向的非空路径优先，否则使用
/// `<系统本地数据目录>/cam4u/<file_name>`（不可用时退回 `./cam4u/<file_name>`）。
pub(crate) fn data_file_path(env_name: &str, file_name: &str) -> PathBuf {
    let override_path = std::env::var_os(env_name).filter(|value| !value.is_empty());
    data_file_path_with(override_path, file_name)
}

pub(crate) fn data_file_path_with(override_path: Option<OsString>, file_name: &str) -> PathBuf {
    if let Some(path) = override_path {
        return PathBuf::from(path);
    }
    match dirs::data_local_dir().or_else(dirs::data_dir) {
        Some(directory) => directory.join("cam4u").join(file_name),
        None => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!("system data directory is unavailable; using ./cam4u");
            });
            PathBuf::from(".").join("cam4u").join(file_name)
        }
    }
}

/// 从 panic payload 中取出可读信息，避免异常时只剩一句 “panicked”。
pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        rust_i18n::t!("util.unknown_panic").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_preserves_aspect_ratio() {
        assert_eq!(fit_within(1920, 1080, 1280), (1280, 720));
        assert_eq!(fit_within(640, 480, 1280), (640, 480));
        assert_eq!(fit_within(1, 4000, 1000), (1, 1000));
    }

    #[test]
    fn data_file_path_prefers_explicit_override() {
        assert_eq!(
            data_file_path_with(
                Some(OsString::from("/tmp/custom/data.json")),
                "settings.json"
            ),
            PathBuf::from("/tmp/custom/data.json")
        );
        let default = data_file_path_with(None, "settings.json");
        assert_eq!(
            default.file_name().and_then(|name| name.to_str()),
            Some("settings.json")
        );
        assert_eq!(
            default
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("cam4u")
        );
    }

    #[test]
    fn parses_truthy_and_falsy_flags() {
        for value in ["1", "true", "TRUE", "yes", "on", " On "] {
            assert!(parse_flag(value), "{value} should be true");
        }
        for value in ["0", "false", "no", "off", "", "enabled"] {
            assert!(!parse_flag(value), "{value} should be false");
        }
    }

    fn gradient_gray(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                let value = ((x * 255 / width.max(1)) + (y * 127 / height.max(1))) % 256;
                pixels.push(value as u8);
            }
        }
        pixels
    }

    fn gradient_bgra(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let b = (x * 255 / width.max(1)) as u8;
                let g = (y * 255 / height.max(1)) as u8;
                let r = ((x + y) * 255 / (width + height).max(1)) as u8;
                let a = if (x + y) % 2 == 0 { 255 } else { 200 };
                pixels.extend_from_slice(&[b, g, r, a]);
            }
        }
        pixels
    }

    #[test]
    fn resize_gray_matches_triangle_downscale() {
        let (src_width, src_height) = (640u32, 360u32);
        let (dst_width, dst_height) = (426u32, 240u32);
        let src = gradient_gray(src_width, src_height);
        let reference = image::GrayImage::from_raw(src_width, src_height, src.clone())
            .expect("valid source buffer");
        let expected = image::imageops::resize(
            &reference,
            dst_width,
            dst_height,
            image::imageops::FilterType::Triangle,
        );

        let mut actual = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_gray(
            &src,
            src_width,
            src_height,
            dst_width,
            dst_height,
            &mut actual,
            &mut scratch,
        )
        .expect("valid resize arguments");

        assert_eq!(actual.len(), (dst_width * dst_height) as usize);
        let total_diff: u64 = actual
            .iter()
            .zip(expected.as_raw())
            .map(|(&left, &right)| u64::from(left.abs_diff(right)))
            .sum();
        let average_diff = total_diff as f64 / actual.len() as f64;
        assert!(
            average_diff < 0.05,
            "fast gray resize diverged from Triangle: average diff {average_diff:.3}"
        );
    }

    #[test]
    fn resize_bgra_matches_triangle_and_preserves_channels() {
        let (src_width, src_height) = (320u32, 180u32);
        let (dst_width, dst_height) = (213u32, 120u32);
        let src = gradient_bgra(src_width, src_height);
        let reference = image::RgbaImage::from_raw(src_width, src_height, src.clone())
            .expect("valid source buffer");
        let expected = image::imageops::resize(
            &reference,
            dst_width,
            dst_height,
            image::imageops::FilterType::Triangle,
        );

        let mut actual = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_bgra(
            &src,
            src_width,
            src_height,
            dst_width,
            dst_height,
            &mut actual,
            &mut scratch,
        )
        .expect("valid resize arguments");

        assert_eq!(actual.len(), (dst_width * dst_height * 4) as usize);
        let total_diff: u64 = actual
            .iter()
            .zip(expected.as_raw())
            .map(|(&left, &right)| u64::from(left.abs_diff(right)))
            .sum();
        let average_diff = total_diff as f64 / actual.len() as f64;
        assert!(
            average_diff < 0.05,
            "fast BGRA resize diverged from Triangle: average diff {average_diff:.3}"
        );
    }

    fn detail_gray(width: u32, height: u32) -> Vec<u8> {
        let mut pixels = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                let diagonal = if x * 3 + y * 5 < width * 2 + height {
                    32
                } else {
                    224
                };
                let stripe = if (x / 2 + y / 3) % 2 == 0 {
                    diagonal
                } else {
                    255 - diagonal
                };
                pixels.push(stripe);
            }
        }
        pixels
    }

    #[test]
    fn resize_gray_matches_triangle_on_odd_dimensions_and_detail() {
        let (src_width, src_height) = (127u32, 83u32);
        let (dst_width, dst_height) = (51u32, 37u32);
        let src = detail_gray(src_width, src_height);
        let reference = image::GrayImage::from_raw(src_width, src_height, src.clone())
            .expect("valid source buffer");
        let expected = image::imageops::resize(
            &reference,
            dst_width,
            dst_height,
            image::imageops::FilterType::Triangle,
        );

        let mut actual = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_gray(
            &src,
            src_width,
            src_height,
            dst_width,
            dst_height,
            &mut actual,
            &mut scratch,
        )
        .expect("valid resize arguments");

        assert_eq!(actual.len(), (dst_width * dst_height) as usize);
        let total_diff: u64 = actual
            .iter()
            .zip(expected.as_raw())
            .map(|(&left, &right)| u64::from(left.abs_diff(right)))
            .sum();
        let average_diff = total_diff as f64 / actual.len() as f64;
        assert!(
            average_diff < 0.05,
            "fast gray resize diverged on odd/detail image: average diff {average_diff:.3}"
        );
    }

    #[test]
    fn resize_bgra_matches_triangle_on_odd_dimensions() {
        let (src_width, src_height) = (129u32, 77u32);
        let (dst_width, dst_height) = (53u32, 35u32);
        let src = gradient_bgra(src_width, src_height);
        let reference = image::RgbaImage::from_raw(src_width, src_height, src.clone())
            .expect("valid source buffer");
        let expected = image::imageops::resize(
            &reference,
            dst_width,
            dst_height,
            image::imageops::FilterType::Triangle,
        );

        let mut actual = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_bgra(
            &src,
            src_width,
            src_height,
            dst_width,
            dst_height,
            &mut actual,
            &mut scratch,
        )
        .expect("valid resize arguments");

        assert_eq!(actual.len(), (dst_width * dst_height * 4) as usize);
        let total_diff: u64 = actual
            .iter()
            .zip(expected.as_raw())
            .map(|(&left, &right)| u64::from(left.abs_diff(right)))
            .sum();
        let average_diff = total_diff as f64 / actual.len() as f64;
        assert!(
            average_diff < 0.2,
            "fast BGRA resize diverged on odd dimensions: average diff {average_diff:.3}"
        );
    }

    #[test]
    fn resize_caches_taps_for_repeated_dimensions() {
        let src = gradient_gray(128, 96);
        let mut dst = Vec::new();
        let mut scratch = ResizeScratch::default();

        resize_gray(&src, 128, 96, 64, 48, &mut dst, &mut scratch).expect("resize");
        assert_eq!(scratch.horizontal.key, Some((128, 64)));
        assert_eq!(scratch.vertical.key, Some((96, 48)));
        let horizontal_pointer = scratch.horizontal.weights.as_ptr();
        let vertical_pointer = scratch.vertical.weights.as_ptr();

        // 同尺寸重复缩放命中缓存，不重建权重表。
        assert!(!scratch.horizontal.ensure(128, 64));
        assert!(!scratch.vertical.ensure(96, 48));
        let first = dst.clone();
        resize_gray(&src, 128, 96, 64, 48, &mut dst, &mut scratch).expect("resize again");
        assert_eq!(dst, first);
        assert_eq!(scratch.horizontal.weights.as_ptr(), horizontal_pointer);
        assert_eq!(scratch.vertical.weights.as_ptr(), vertical_pointer);

        // 尺寸变化时重建并更新缓存键。
        resize_gray(&src, 128, 96, 32, 24, &mut dst, &mut scratch).expect("different size");
        assert_eq!(scratch.horizontal.key, Some((128, 32)));
        assert_eq!(scratch.vertical.key, Some((96, 24)));
        assert!(scratch.horizontal.ensure(128, 48));
        assert_eq!(scratch.horizontal.key, Some((128, 48)));
    }

    #[test]
    fn resize_keeps_constant_color_exact() {
        let src = [10u8, 20, 30, 255].repeat(32 * 32);
        let mut dst = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_bgra(&src, 32, 32, 17, 19, &mut dst, &mut scratch).expect("resize");
        for pixel in dst.as_chunks::<4>().0 {
            assert_eq!(pixel, &[10, 20, 30, 255]);
        }
    }

    #[test]
    fn resize_reuses_output_and_scratch_buffers() {
        let src = gradient_gray(128, 96);
        let mut dst = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_gray(&src, 128, 96, 64, 48, &mut dst, &mut scratch).expect("resize");
        let pointer = dst.as_ptr();
        let capacity = dst.capacity();
        let first = dst.clone();

        resize_gray(&src, 128, 96, 64, 48, &mut dst, &mut scratch).expect("resize again");
        assert_eq!(dst.as_ptr(), pointer);
        assert_eq!(dst.capacity(), capacity);
        assert_eq!(dst, first);
    }

    #[test]
    fn resize_handles_same_size_upscale_and_invalid_inputs() {
        let src = vec![0u8, 100, 200, 255];
        let mut dst = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_gray(&src, 2, 2, 2, 2, &mut dst, &mut scratch).expect("same size");
        assert_eq!(dst, src);

        resize_gray(&src, 2, 2, 3, 3, &mut dst, &mut scratch).expect("upscale");
        assert_eq!(dst.len(), 9);
        assert!(dst.iter().any(|value| *value > 0));

        assert!(resize_gray(&[0; 3], 2, 2, 3, 3, &mut dst, &mut scratch).is_none());
        assert!(resize_gray(&src, 0, 2, 3, 3, &mut dst, &mut scratch).is_none());
        assert!(resize_bgra(&src, 2, 2, 3, 3, &mut dst, &mut scratch).is_none());
    }

    #[test]
    fn extracts_readable_panic_messages() {
        let payload: Box<dyn Any + Send> = Box::new("boom");
        assert_eq!(panic_message(payload.as_ref()), "boom");

        let payload: Box<dyn Any + Send> = Box::new(String::from("wrapped"));
        assert_eq!(panic_message(payload.as_ref()), "wrapped");

        let payload: Box<dyn Any + Send> = Box::new(42u32);
        assert_eq!(
            panic_message(payload.as_ref()),
            rust_i18n::t!("util.unknown_panic").to_string()
        );
    }
}
