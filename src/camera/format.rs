//! 采集格式协商。
//!
//! USB 相机在 YUYV 下带宽占用很高，多相机同时预览时通常只能在低分辨率达到
//! 30 FPS；MJPG 则可以用较小带宽跑 720p。因此优先选择 MJPG，
//! 再按「像素数 × 帧率」挑选一组在限制范围内的最佳组合。

use anyhow::{Result, anyhow};
use v4l::Device;
use v4l::frameinterval::FrameIntervalEnum;
use v4l::framesize::FrameSizeEnum;
use v4l::video::Capture;

use super::PixelFormat;

/// 选择采集分辨率时的上限，避免默认拉满 4K 导致 CPU 解码和上传吃紧。
#[derive(Clone, Copy, Debug)]
pub struct CaptureLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub min_fps: f32,
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            max_width: 1280,
            max_height: 720,
            min_fps: 10.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NegotiatedFormat {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub fps: f32,
}

/// 在设备支持的格式中挑选一组用于预览的参数。
pub fn negotiate(device: &Device, limits: &CaptureLimits) -> Result<NegotiatedFormat> {
    let formats = device.enum_formats()?;
    let mut best: Option<(f64, NegotiatedFormat)> = None;

    for description in formats {
        let Some(format) = PixelFormat::from_fourcc(description.fourcc) else {
            continue;
        };

        // MJPG 在 USB 带宽上优势明显，同分情况下优先。
        let format_bonus = match format {
            PixelFormat::Mjpeg => 1.15,
            PixelFormat::Yuyv => 1.0,
        };

        let Ok(frame_sizes) = device.enum_framesizes(description.fourcc) else {
            continue;
        };

        for frame_size in frame_sizes {
            for (width, height) in discrete_sizes(frame_size.size, limits) {
                if width < 320 || height < 240 {
                    continue;
                }

                let fps = max_fps(device, description.fourcc, width, height).unwrap_or(30.0);
                if fps < limits.min_fps {
                    continue;
                }

                let score = f64::from(width) * f64::from(height) * f64::from(fps) * format_bonus;
                let candidate = NegotiatedFormat {
                    width,
                    height,
                    format,
                    fps,
                };

                if best
                    .as_ref()
                    .is_none_or(|(best_score, _)| score > *best_score)
                {
                    best = Some((score, candidate));
                }
            }
        }
    }

    best.map(|(_, format)| format)
        .ok_or_else(|| anyhow!("no supported capture format (MJPG/YUYV) found"))
}

/// 把离散/步进尺寸统一成有限个候选值。
fn discrete_sizes(size: FrameSizeEnum, limits: &CaptureLimits) -> Vec<(u32, u32)> {
    match size {
        FrameSizeEnum::Discrete(discrete) => vec![(discrete.width, discrete.height)],
        FrameSizeEnum::Stepwise(stepwise) => {
            let width = stepwise.max_width.min(limits.max_width);
            let height = stepwise.max_height.min(limits.max_height);
            if width >= stepwise.min_width && height >= stepwise.min_height {
                vec![(width, height)]
            } else {
                Vec::new()
            }
        }
    }
}

/// 取设备在指定格式/尺寸下支持的最高帧率。
fn max_fps(device: &Device, fourcc: v4l::FourCC, width: u32, height: u32) -> Option<f32> {
    let intervals = device.enum_frameintervals(fourcc, width, height).ok()?;

    intervals
        .iter()
        .filter_map(|interval| match &interval.interval {
            FrameIntervalEnum::Discrete(fraction) => frame_interval_to_fps(*fraction),
            FrameIntervalEnum::Stepwise(stepwise) => frame_interval_to_fps(stepwise.min),
        })
        .reduce(f32::max)
}

fn frame_interval_to_fps(fraction: v4l::fraction::Fraction) -> Option<f32> {
    if fraction.numerator == 0 {
        return None;
    }
    let fps = fraction.denominator as f32 / fraction.numerator as f32;
    (fps.is_finite() && fps > 0.0).then_some(fps)
}
