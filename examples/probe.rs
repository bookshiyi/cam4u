//! 相机采集诊断工具。
//!
//! 用法：cargo run --example probe
//!
//! 会列出每个相机实际支持的格式，并尝试用第一个可用格式读取 3 帧。

use anyhow::{Context as _, Result, anyhow};
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{ApiBackend, RequestedFormat, RequestedFormatType};
use nokhwa::{Camera, nokhwa_initialize, query};

fn main() -> Result<()> {
    nokhwa_initialize(|granted| println!("camera permission granted: {granted}"));

    let mut cameras = query(ApiBackend::Auto)?;
    cameras.sort_by_key(|camera| camera.index().as_index().unwrap_or(u32::MAX));

    if cameras.is_empty() {
        println!("no cameras found");
        return Ok(());
    }

    let mut opened = 0usize;
    for info in &cameras {
        println!(
            "\n=== camera {:?}: {} ({}) misc={} ===",
            info.index(),
            info.human_name(),
            info.description(),
            info.misc()
        );

        // 用最宽松的请求枚举真实格式。`Closest(1280x720)` 在只支持
        // 640x480 的 UVC 相机上会直接失败，不适合作为诊断入口。
        let requested = RequestedFormat::new::<RgbAFormat>(RequestedFormatType::None);
        let Ok(mut camera) = Camera::new(info.index().clone(), requested) else {
            println!("open failed");
            continue;
        };

        if let Ok(formats) = camera.compatible_camera_formats() {
            for format in formats {
                println!(
                    "  support {}x{} {:?} @ {} fps",
                    format.width(),
                    format.height(),
                    format.format(),
                    format.frame_rate()
                );
            }
        }

        println!("using {:?}: {:?}", info.index(), camera.camera_format());
        if let Err(error) = camera.open_stream() {
            println!("stream failed: {error}");
            continue;
        }

        for index in 0..3 {
            match camera.frame().context("read frame").and_then(|buffer| {
                let image = buffer
                    .decode_image::<RgbAFormat>()
                    .map_err(|error| anyhow!("decode frame: {error}"))?;
                Ok((buffer, image))
            }) {
                Ok((buffer, image)) => println!(
                    "frame {index}: {:?}, {:?}, {} bytes",
                    buffer.resolution(),
                    buffer.source_frame_format(),
                    image.len()
                ),
                Err(error) => {
                    println!("frame {index} failed: {error:#}");
                    break;
                }
            }
        }

        opened += 1;
    }

    if opened == 0 {
        Err(anyhow!("no camera could be opened"))
    } else {
        Ok(())
    }
}
