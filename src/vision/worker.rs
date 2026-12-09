//! 每相机一个视觉分析线程。
//!
//! 采集线程只做「缩放 + 提交」，真正的 zxing-cpp 检测在工作线程里完成。
//! 队列容量为 1：分析跟不上时直接丢弃旧请求，始终处理最新画面。

use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};

use super::prepare::Prepared;
use crate::domain::detection::Detection;
use crate::domain::frame::Frame;

pub struct VisionWorker {
    tx: Option<SyncSender<Prepared>>,
    latest: Arc<Mutex<Vec<Detection>>>,
    join: Option<JoinHandle<()>>,
}

impl VisionWorker {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<Prepared>(1);
        let latest = Arc::new(Mutex::new(Vec::new()));
        let thread_latest = Arc::clone(&latest);

        let join = thread::Builder::new()
            .name("camera-vision".to_string())
            .spawn(move || {
                while let Ok(prepared) = rx.recv() {
                    let detections = super::analyze_prepared(&prepared);
                    *thread_latest.lock().unwrap_or_else(PoisonError::into_inner) = detections;
                }
            })
            .ok();

        Self {
            tx: Some(tx),
            latest,
            join,
        }
    }

    /// 提交一帧；工作线程忙或队列已满时静默丢帧。
    pub fn submit(&self, frame: &Frame) {
        let Some(tx) = self.tx.as_ref() else {
            return;
        };
        let Some(prepared) = Prepared::from_frame(frame) else {
            return;
        };
        match tx.try_send(prepared) {
            Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// 最近一次分析结果。坐标已归一化，可直接用于当前帧。
    pub fn latest(&self) -> Vec<Detection> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Default for VisionWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VisionWorker {
    fn drop(&mut self) {
        // 先关闭队列，让工作线程处理完当前请求后退出。
        self.tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn worker_eventually_publishes_barcode_detection() {
        let image = image::load_from_memory(include_bytes!("../../tests/fixtures/code128.png"))
            .expect("barcode fixture")
            .to_rgba8();
        let (width, height) = image.dimensions();
        let frame = Frame {
            width,
            height,
            pixels: image.into_raw(),
            capture_fps: 30.0,
            detections: Vec::new(),
        };

        let worker = VisionWorker::new();
        worker.submit(&frame);

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if worker
                .latest()
                .iter()
                .any(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "vision worker did not publish a barcode detection"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
