//! 相机识别诊断：抓一帧、跑 vision、输出检测坐标和叠加图。
//!
//! 用法：
//! `CAM4U_CAMERA=USB2.0 CAM4U_DEBUG_DETECTIONS=1 RUST_LOG=cam4u=info cargo run --example detect`
//!
//! 叠加图保存到系统临时目录下的 `cam4u_detect.png`：绿色为已解码，黄色为未解码候选。

use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use cam4u::capture::{CaptureSession, initialize, list_cameras};
use cam4u::domain::detection::ScanFormats;
use cam4u::domain::frame::{Frame, swap_red_blue};
use cam4u::vision::analyze;
use image::{Rgba, RgbaImage};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    initialize();

    let cameras = list_cameras()?;
    let info = cameras
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no camera found (try CAM4U_CAMERA=...)"))?;
    println!("using camera {} ({})", info.name, info.id);

    let (session, wake) = CaptureSession::start(info.clone(), ScanFormats::ALL)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frame = None;
    while Instant::now() < deadline {
        if wake.try_recv().is_ok() {
            let snapshot = session.mailbox().take();
            if let Some(candidate) = snapshot.frame {
                frame = Some(candidate);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let frame = frame.ok_or_else(|| anyhow!("camera produced no frame"))?;

    let analysis_started = Instant::now();
    let detections = analyze(&frame);
    println!(
        "frame {}x{}: {} detection(s) (analysis {:?})",
        frame.width,
        frame.height,
        detections.len(),
        analysis_started.elapsed()
    );
    for detection in &detections {
        println!(
            "  {:?} payload={:?} rect=({:.4},{:.4},{:.4},{:.4}) quad={:?}",
            detection.kind,
            detection.payload,
            detection.rect.x,
            detection.rect.y,
            detection.rect.width,
            detection.rect.height,
            detection.quad.map(|quad| quad.points()),
        );
    }

    let path = std::env::temp_dir().join("cam4u_detect.png");
    save_overlay(&frame, &detections, &path)?;
    println!("overlay written to {}", path.display());
    Ok(())
}

fn save_overlay(
    frame: &Frame,
    detections: &[cam4u::domain::detection::Detection],
    path: &std::path::Path,
) -> Result<()> {
    let mut pixels = frame.pixels.as_slice().to_vec();
    swap_red_blue(&mut pixels);
    let mut image = RgbaImage::from_raw(frame.width, frame.height, pixels)
        .ok_or_else(|| anyhow!("invalid frame buffer"))?;

    for detection in detections {
        let color = if detection.payload.is_some() {
            Rgba([0, 255, 0, 255])
        } else {
            Rgba([255, 200, 0, 255])
        };
        if let Some(quad) = detection.quad {
            let points = quad
                .points()
                .map(|point| (point.x * frame.width as f32, point.y * frame.height as f32));
            for index in 0..4 {
                draw_line(&mut image, points[index], points[(index + 1) % 4], color);
            }
        }
    }

    image.save(path).context("save overlay PNG")?;
    Ok(())
}

fn draw_line(image: &mut RgbaImage, from: (f32, f32), to: (f32, f32), color: Rgba<u8>) {
    let (mut x0, mut y0) = (from.0.round() as i32, from.1.round() as i32);
    let (x1, y1) = (to.0.round() as i32, to.1.round() as i32);
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut error = dx + dy;

    loop {
        if x0 >= 0 && y0 >= 0 && (x0 as u32) < image.width() && (y0 as u32) < image.height() {
            image.put_pixel(x0 as u32, y0 as u32, color);
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let doubled = error * 2;
        if doubled >= dy {
            error += dy;
            x0 += sx;
        }
        if doubled <= dx {
            error += dx;
            y0 += sy;
        }
    }
}
