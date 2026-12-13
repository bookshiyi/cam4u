//! 每相机一个视觉分析线程。
//!
//! 采集线程只做「缩放 + 提交」，真正的 zxing-cpp 检测在工作线程里完成。
//! 队列容量为 1：分析跟不上时直接丢弃旧请求，始终处理最新画面。

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::prepare::Prepared;
use crate::domain::detection::Detection;
use crate::domain::frame::Frame;

pub struct VisionWorker {
    job: Arc<Mutex<Option<Prepared>>>,
    wake: Option<SyncSender<()>>,
    latest: Arc<Mutex<Vec<Detection>>>,
    join: Option<JoinHandle<()>>,
}

impl VisionWorker {
    /// 创建分析线程。线程创建失败会返回错误，由调用方决定是否禁用识别。
    pub fn new(label: impl Into<String>) -> io::Result<Self> {
        let (wake_tx, wake_rx) = mpsc::sync_channel::<()>(1);
        let job = Arc::new(Mutex::new(None));
        let latest = Arc::new(Mutex::new(Vec::new()));
        let thread_job = Arc::clone(&job);
        let thread_latest = Arc::clone(&latest);
        let label = label.into();

        let thread_label = label.clone();
        let join = thread::Builder::new()
            .name(format!("vision-{label}"))
            .spawn(move || {
                let profile = crate::capture::profile::env_flag("CAM4U_PROFILE");
                let mut analyses = 0u64;
                let mut analysis_total = Duration::ZERO;
                let mut report_started = Instant::now();
                let mut panics = 0u64;

                while wake_rx.recv().is_ok() {
                    let Some(prepared) = thread_job
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                    else {
                        continue;
                    };
                    let started = Instant::now();
                    let detections = match catch_unwind(AssertUnwindSafe(|| {
                        super::analyze_prepared(&prepared)
                    })) {
                        Ok(detections) => detections,
                        Err(payload) => {
                            panics += 1;
                            // 上游 C++ 检测器异常时只影响识别，不能让分析线程静默退出。
                            // 同一条错误只打印前几次，避免异常帧持续刷日志。
                            if panics <= 3 {
                                let message = payload
                                    .downcast_ref::<&str>()
                                    .map(|message| (*message).to_string())
                                    .or_else(|| payload.downcast_ref::<String>().cloned())
                                    .unwrap_or_else(|| "unknown panic".to_string());
                                log::error!(
                                    "vision worker [{thread_label}]: analysis panicked: {message}"
                                );
                            }
                            Vec::new()
                        }
                    };

                    if profile {
                        analyses += 1;
                        analysis_total += started.elapsed();
                        if report_started.elapsed() >= Duration::from_secs(2) {
                            log::info!(
                                "vision profile [{thread_label}]: analyses={} avg {:.1} ms",
                                analyses,
                                analysis_total.as_secs_f64() * 1000.0 / analyses as f64,
                            );
                            analyses = 0;
                            analysis_total = Duration::ZERO;
                            report_started = Instant::now();
                        }
                    }

                    *thread_latest.lock().unwrap_or_else(PoisonError::into_inner) = detections;
                }
            })?;

        Ok(Self {
            job,
            wake: Some(wake_tx),
            latest,
            join: Some(join),
        })
    }

    /// 提交一帧；工作线程忙或队列已满时静默丢帧。
    pub fn submit(&self, frame: &Frame) {
        let Some(wake) = self.wake.as_ref() else {
            return;
        };
        let Some(prepared) = Prepared::from_frame(frame) else {
            return;
        };
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = Some(prepared);
        let _ = wake.try_send(());
    }

    /// 最近一次分析结果。坐标已归一化，可直接用于当前帧。
    pub fn latest(&self) -> Vec<Detection> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for VisionWorker {
    fn drop(&mut self) {
        // 先关闭唤醒通道，让工作线程处理完当前请求后退出。
        self.wake.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::swap_red_blue;
    use std::time::{Duration, Instant};

    #[test]
    fn worker_eventually_publishes_barcode_detection() {
        let image = image::load_from_memory(include_bytes!("../../tests/fixtures/code128.png"))
            .expect("barcode fixture")
            .to_rgba8();
        let (width, height) = image.dimensions();
        let mut pixels = image.into_raw();
        swap_red_blue(&mut pixels);
        let frame = Frame {
            width,
            height,
            pixels,
            capture_fps: 30.0,
            detections: Vec::new(),
        };

        let worker = VisionWorker::new("test").expect("vision worker thread");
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
