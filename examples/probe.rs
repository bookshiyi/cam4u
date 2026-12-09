//! 相机采集诊断工具。
//!
//! 用法：cargo run --example probe

use anyhow::{Context as _, Result, anyhow};
use nokhwa::pixel_format::RgbAFormat;
use nokhwa::utils::{ApiBackend, CameraFormat, RequestedFormat, RequestedFormatType, Resolution};
use nokhwa::{Camera, nokhwa_initialize, query};

fn main() -> Result<()> {
    nokhwa_initialize(|granted| println!("camera permission granted: {granted}"));

    let mut cameras = query(ApiBackend::Auto)?;
    cameras.sort_by_key(|camera| camera.index().as_index().unwrap_or(u32::MAX));

    if cameras.is_empty() {
        println!("no cameras found");
        return Ok(());
    }

    for camera in &cameras {
        println!(
            "camera {:?}: {} ({}) misc={}",
            camera.index(),
            camera.human_name(),
            camera.description(),
            camera.misc()
        );
    }

    for info in &cameras {
        let requested =
            RequestedFormat::new::<RgbAFormat>(RequestedFormatType::Closest(CameraFormat::new(
                Resolution::new(1280, 720),
                nokhwa::utils::FrameFormat::MJPEG,
                30,
            )));

        let Ok(mut camera) = Camera::new(info.index().clone(), requested) else {
            continue;
        };

        println!("using {:?}: {:?}", info.index(), camera.camera_format());
        camera.open_stream().context("open stream")?;

        for index in 0..3 {
            let buffer = camera.frame().context("read frame")?;
            let image = buffer
                .decode_image::<RgbAFormat>()
                .map_err(|error| anyhow!("decode frame: {error}"))?;
            println!(
                "frame {index}: {:?}, {:?}, {} bytes",
                buffer.resolution(),
                buffer.source_frame_format(),
                image.len()
            );
        }

        return Ok(());
    }

    Err(anyhow!("no camera could be opened"))
}
