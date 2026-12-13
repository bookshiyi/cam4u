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
use crate::domain::detection::{Detection, ScanFormats};
use crate::domain::frame::Frame;

/// 一次待分析的任务；码制集合随任务一起进入工作线程，
/// 避免分析过程中设置被修改导致结果和当前选择不一致。
struct Job {
    prepared: Prepared,
    formats: ScanFormats,
    /// 提交时的代次；`clear` 后旧代次的结果会被丢弃。
    epoch: u64,
}

/// 每分析多少帧触发一次“所有二值化器都试一遍”的深度扫描。
///
/// 普通帧只在出现候选但解码失败时回退；深度扫描额外覆盖“默认二值化器
/// 完全没看到码”的极端情况。按 30fps 估算约 2 秒一次。
const DEEP_SCAN_INTERVAL: u64 = 60;

/// 最近结果与代次放在同一把锁里，保证 `clear` 之后不会写回旧结果。
struct Latest {
    epoch: u64,
    detections: Arc<Vec<Detection>>,
}

pub struct VisionWorker {
    job: Arc<Mutex<Option<Job>>>,
    wake: Option<SyncSender<()>>,
    latest: Arc<Mutex<Latest>>,
    /// 分析线程归还的 luma 缓冲；只复用于没有发生缩放的分辨率。
    recycled: Arc<Mutex<Option<Vec<u8>>>>,
    join: Option<JoinHandle<()>>,
}

impl VisionWorker {
    /// 创建分析线程。线程创建失败会返回错误，由调用方决定是否禁用识别。
    pub fn new(label: impl Into<String>) -> io::Result<Self> {
        let (wake_tx, wake_rx) = mpsc::sync_channel::<()>(1);
        let job = Arc::new(Mutex::new(None::<Job>));
        let latest = Arc::new(Mutex::new(Latest {
            epoch: 0,
            detections: Frame::empty_detections(),
        }));
        let recycled = Arc::new(Mutex::new(None::<Vec<u8>>));
        let thread_job = Arc::clone(&job);
        let thread_latest = Arc::clone(&latest);
        let thread_recycled = Arc::clone(&recycled);
        let label = label.into();

        let thread_label = label.clone();
        let join = thread::Builder::new()
            .name(format!("vision-{label}"))
            .spawn(move || {
                let profile = crate::util::env_flag("CAM4U_PROFILE");
                let mut analyses = 0u64;
                let mut sequence = 0u64;
                let mut analysis_total = Duration::ZERO;
                let mut report_started = Instant::now();
                let mut panics = 0u64;

                while wake_rx.recv().is_ok() {
                    let Some(Job {
                        prepared,
                        formats,
                        epoch,
                    }) = thread_job
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                    else {
                        continue;
                    };
                    let started = Instant::now();
                    let exhaustive = sequence.is_multiple_of(DEEP_SCAN_INTERVAL);
                    sequence = sequence.wrapping_add(1);
                    let detections = match catch_unwind(AssertUnwindSafe(|| {
                        super::analyze_prepared(&prepared, formats, exhaustive)
                    })) {
                        Ok(detections) => detections,
                        Err(payload) => {
                            panics += 1;
                            // 上游 C++ 检测器异常时只影响识别，不能让分析线程静默退出。
                            // 同一条错误只打印前几次，避免异常帧持续刷日志。
                            if panics <= 3 {
                                let message = crate::util::panic_message(payload.as_ref());
                                log::error!(
                                    "vision worker [{thread_label}]: analysis panicked: {message}"
                                );
                            }
                            Vec::new()
                        }
                    };

                    if prepared.is_reusable() {
                        *thread_recycled
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(prepared.into_luma());
                    }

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

                    // 期间如果切换了码制（clear 提升代次），丢弃旧选择的结果。
                    let mut latest = thread_latest.lock().unwrap_or_else(PoisonError::into_inner);
                    if latest.epoch == epoch {
                        latest.detections = if detections.is_empty() {
                            Frame::empty_detections()
                        } else {
                            Arc::new(detections)
                        };
                    }
                }
            })?;

        Ok(Self {
            job,
            wake: Some(wake_tx),
            latest,
            recycled,
            join: Some(join),
        })
    }

    /// 按当前选中的码制提交一帧；工作线程忙或队列已满时静默丢帧。
    ///
    /// 没有选中任何码制时会同时清空待分析任务和最近结果，
    /// 避免旧框继续留在画面上。
    pub fn submit(&self, frame: &Frame, formats: ScanFormats) {
        let Some(wake) = self.wake.as_ref() else {
            return;
        };
        if formats.is_empty() {
            self.clear();
            return;
        }
        let recycled = self
            .recycled
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(prepared) = Prepared::from_frame_with(frame, recycled) else {
            // 当前帧无法准备分析（例如像素长度异常）时清掉旧结果，
            // 避免上一帧的框继续套在新画面上。
            self.clear();
            return;
        };
        let epoch = self
            .latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epoch;
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = Some(Job {
            prepared,
            formats,
            epoch,
        });
        let _ = wake.try_send(());
    }

    /// 清空待分析任务和最近结果；切换扫码类型时立即生效。
    pub fn clear(&self) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        latest.epoch = latest.epoch.wrapping_add(1);
        latest.detections = Frame::empty_detections();
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// 最近一次分析结果。坐标已归一化，可直接用于当前帧。
    pub fn latest(&self) -> Arc<Vec<Detection>> {
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .detections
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
    use std::time::{Duration, Instant};

    #[test]
    fn worker_eventually_publishes_barcode_detection() {
        let image = image::load_from_memory(include_bytes!("../../tests/fixtures/code128.png"))
            .expect("barcode fixture")
            .to_rgba8();
        let (width, height) = image.dimensions();
        let frame = Frame::from_rgba(width, height, image.into_raw(), 30.0);

        let worker = VisionWorker::new("test").expect("vision worker thread");
        worker.submit(&frame, ScanFormats::ALL);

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
