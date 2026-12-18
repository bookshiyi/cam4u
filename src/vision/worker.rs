//! 每相机一个视觉分析线程。
//!
//! 采集线程只做「缩放 + 提交」，真正的 zxing-cpp 检测在工作线程里完成。
//! 队列容量为 1：分析跟不上时直接丢弃旧请求，始终处理最新画面。

use std::cell::Cell;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::prepare::Prepared;
use crate::domain::detection::{Detection, ScanFormats, empty_detections};
use crate::domain::frame::Frame;

/// 一次待分析的任务；码制集合随任务一起进入工作线程，
/// 避免分析过程中设置被修改导致结果和当前选择不一致。
struct Job {
    prepared: Prepared,
    formats: ScanFormats,
    /// 提交时的代次；`clear` 后旧代次的结果会被丢弃。
    epoch: u64,
}

/// 两次“所有二值化器都试一遍”的深度扫描之间的最小间隔。
///
/// 普通帧只在出现候选但解码失败时回退；深度扫描额外覆盖“默认二值化器
/// 完全没看到码”的极端情况。用时间而不是分析次数，避免分析变慢或提交
/// 频率调整后深度扫描周期一起漂移。
const DEEP_SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// 默认每秒最多提交多少次分析。
///
/// 扫码不需要跟随预览帧率；30fps 下逐帧准备 luma 会让采集线程做大量无用功。
/// 100ms 对应 10Hz，识别延迟增加约 0~100ms，但对扫码体验影响很小。
const DEFAULT_ANALYSIS_INTERVAL: Duration = Duration::from_millis(100);

/// 允许通过环境变量调整分析频率，便于在低端/高端机器上实测。
fn analysis_interval() -> Duration {
    std::env::var("CAM4U_VISION_INTERVAL_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_ANALYSIS_INTERVAL)
}

/// 两次“识别线程出错”提示之间的最小间隔。
///
/// zxing 在异常画面上可能连续 panic；只提示一次会让用户以为识别仍在工作，
/// 每次都提示又会刷爆通知面板，所以按时间冷却。
const PANIC_REPORT_COOLDOWN: Duration = Duration::from_secs(60);

/// 分析线程 panic 的限流器：只记录「值得让用户知道」的那一次。
#[derive(Debug, Default)]
struct PanicReporter {
    last_report: Option<Instant>,
}

impl PanicReporter {
    fn should_report(&mut self, now: Instant) -> bool {
        if self
            .last_report
            .is_some_and(|at| now.saturating_duration_since(at) < PANIC_REPORT_COOLDOWN)
        {
            return false;
        }
        self.last_report = Some(now);
        true
    }
}

/// 最近结果与代次放在同一把锁里，保证 `clear` 之后不会写回旧结果。
struct Latest {
    epoch: u64,
    detections: Arc<Vec<Detection>>,
}

pub struct VisionWorker {
    job: Arc<Mutex<Option<Job>>>,
    wake: Option<SyncSender<()>>,
    latest: Arc<Mutex<Latest>>,
    /// 分析线程 panic 的最近一条信息；采集线程取走后上报一次。
    error: Arc<Mutex<Option<String>>>,
    /// 分析线程归还的 luma 缓冲；只复用于没有发生缩放的分辨率。
    recycled: Arc<Mutex<Option<Vec<u8>>>>,
    /// 工作线程是否正在分析；忙时采集线程不再准备新请求。
    busy: Arc<AtomicBool>,
    /// 两次提交分析之间的最小间隔，避免逐帧做整帧 luma 准备。
    interval: Duration,
    /// 上一次真正提交分析的时间；只由采集线程读写。
    last_submit: Cell<Option<Instant>>,
    join: Option<JoinHandle<()>>,
}

impl VisionWorker {
    /// 创建分析线程。线程创建失败会返回错误，由调用方决定是否禁用识别。
    pub fn new(label: impl Into<String>) -> io::Result<Self> {
        let (wake_tx, wake_rx) = mpsc::sync_channel::<()>(1);
        let job = Arc::new(Mutex::new(None::<Job>));
        let latest = Arc::new(Mutex::new(Latest {
            epoch: 0,
            detections: empty_detections(),
        }));
        let recycled = Arc::new(Mutex::new(None::<Vec<u8>>));
        let busy = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None::<String>));
        let thread_job = Arc::clone(&job);
        let thread_latest = Arc::clone(&latest);
        let thread_recycled = Arc::clone(&recycled);
        let thread_busy = Arc::clone(&busy);
        let thread_error = Arc::clone(&error);
        let interval = analysis_interval();
        let label = label.into();

        let thread_label = label.clone();
        let join = thread::Builder::new()
            .name(format!("vision-{label}"))
            .spawn(move || {
                let profile = crate::util::env_flag("CAM4U_PROFILE");
                let mut analyses = 0u64;
                let mut last_deep_scan: Option<Instant> = None;
                let mut analysis_total = Duration::ZERO;
                let mut report_started = Instant::now();
                let mut panics = 0u64;
                let mut panic_reporter = PanicReporter::default();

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
                        // 提交后在唤醒前被 clear 掉，或收到的是旧唤醒通知。
                        thread_busy.store(false, Ordering::Relaxed);
                        continue;
                    };
                    let started = Instant::now();
                    let exhaustive =
                        last_deep_scan.is_none_or(|at| at.elapsed() >= DEEP_SCAN_INTERVAL);
                    if exhaustive {
                        last_deep_scan = Some(Instant::now());
                    }
                    let detections = match catch_unwind(AssertUnwindSafe(|| {
                        super::analyze_prepared(&prepared, formats, exhaustive)
                    })) {
                        Ok(detections) => detections,
                        Err(payload) => {
                            panics += 1;
                            let message = crate::util::panic_message(payload.as_ref());
                            // 同一条错误只打印前几次，避免异常帧持续刷日志。
                            if panics <= 3 {
                                log::error!(
                                    "vision worker [{thread_label}]: analysis panicked: {message}"
                                );
                            }
                            // 识别失败不能静默：采集线程会取走这条信息，由界面提示一次。
                            if panic_reporter.should_report(Instant::now()) {
                                *thread_error.lock().unwrap_or_else(PoisonError::into_inner) =
                                    Some(message);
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
                    {
                        let mut latest =
                            thread_latest.lock().unwrap_or_else(PoisonError::into_inner);
                        if latest.epoch == epoch {
                            latest.detections = if detections.is_empty() {
                                empty_detections()
                            } else {
                                Arc::new(detections)
                            };
                        }
                    }
                    // 结果已经发布（或按代次丢弃），允许采集线程准备下一帧。
                    thread_busy.store(false, Ordering::Relaxed);
                }
            })?;

        Ok(Self {
            job,
            wake: Some(wake_tx),
            latest,
            error,
            recycled,
            busy,
            interval,
            last_submit: Cell::new(None),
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

        // 分析线程还在处理上一帧时，不再准备新帧：否则采集线程会做完整帧
        // 的 BGRA→luma（4K 下可能超过 30ms），最后却被直接覆盖丢弃。
        if self.busy.load(Ordering::Relaxed) {
            return;
        }

        // 扫码不要求跟随预览帧率；限制提交频率，进一步减少采集线程负载。
        if self
            .last_submit
            .get()
            .is_some_and(|at| at.elapsed() < self.interval)
        {
            return;
        }
        self.last_submit.set(Some(Instant::now()));

        // 上一份任务如果还没被工作线程取走，可以把它已经转换好的 luma 缓冲
        // 回收给这次准备，避免重新分配。
        let previous = self
            .job
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let recycled = previous
            .and_then(|job| job.prepared.is_reusable().then(|| job.prepared.into_luma()))
            .or_else(|| {
                self.recycled
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take()
            });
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
        // 先置忙再发布任务，保证下一帧提交时一定能看到 busy=true。
        self.busy.store(true, Ordering::Relaxed);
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
        latest.detections = empty_detections();
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// 最近一次分析线程 panic；采集线程取走后由界面提示。
    pub fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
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
        if let Some(join) = self.join.take()
            && let Err(payload) = join.join()
        {
            log::error!(
                "vision worker thread panicked: {}",
                crate::util::panic_message(payload.as_ref())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn panic_reports_are_rate_limited() {
        let start = Instant::now();
        let mut reporter = PanicReporter::default();

        assert!(
            reporter.should_report(start),
            "the first panic must be visible"
        );
        assert!(
            !reporter.should_report(start + Duration::from_secs(59)),
            "repeated panics within the cooldown must not spam notifications"
        );
        assert!(
            reporter.should_report(start + Duration::from_secs(60)),
            "a sustained failure must be visible again after the cooldown"
        );
    }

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
