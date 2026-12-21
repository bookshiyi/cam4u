//! 每相机一个视觉分析线程。
//!
//! 采集线程只把共享帧句柄提交到单个任务槽；BGRA→灰度、缩小和
//! zxing-cpp 检测都在工作线程里完成，结果通过「最新结果」邮箱回传。
//! 分析线程忙时直接丢弃新提交，不排队，也不会覆盖正在处理的画面。

use std::cell::Cell;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::decode::{self, Formats};
use super::prepare::{PrepareBuffers, Prepared};
use crate::domain::detection::{Detection, ScanFormats, empty_detections};
use crate::domain::frame::Frame;

/// 一次待分析的任务；码制集合随任务一起进入工作线程，
/// 避免分析过程中设置被修改导致结果和当前选择不一致。
struct Job {
    frame: Frame,
    formats: ScanFormats,
    /// 提交时的代次；`clear` 后旧代次的结果会被丢弃。
    epoch: u64,
}

/// 两次“所有二值化器都试一遍”的深度扫描之间的最小间隔。
///
/// 常规帧先走快速路径；完整高召回扫描会在候选解码失败、周期到期（见
/// [`DEFAULT_FULL_SCAN_INTERVAL`]）或深度扫描到期时触发。深度扫描是完整扫描
/// 的加强版：即使默认二值化器完全没看到码，也会把所有二值化器试一遍。
/// 用时间而不是分析次数，避免分析变慢或提交频率调整后深度扫描周期一起漂移。
const DEEP_SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// 两次完整高召回扫描之间的默认最大间隔。
///
/// 快速路径只解一个符号（`max_number_of_symbols(1)`）；完整路径每 250ms
/// 至少回退一次，保证多码、难码和需要去噪的画面延迟不超过约 250ms。
/// 完整路径在普通回退时只先试局部平均二值化器；每 [`DEEP_SCAN_INTERVAL`]
/// 到期的深度扫描会在完整路径上额外尝试所有二值化器，并按相机标签错开相位。
const DEFAULT_FULL_SCAN_INTERVAL: Duration = Duration::from_millis(250);

/// 默认每秒最多提交多少次分析。
///
/// 扫码不需要跟随预览帧率；提交只复制帧的 `Arc` 句柄，但分析仍是独立线程，
/// 100ms 对应 10Hz，识别延迟增加约 0~100ms，但对扫码体验影响很小。
const DEFAULT_ANALYSIS_INTERVAL: Duration = Duration::from_millis(100);

/// 解析毫秒间隔配置；未设置、空白、非法值或 0 都回退到 `default`。
fn parse_interval_ms(value: Option<&str>, default: Duration) -> Duration {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(Duration::from_millis)
        .unwrap_or(default)
}

/// `CAM4U_VISION_INTERVAL_MS` 的纯解析入口。
fn analysis_interval_from(value: Option<&str>) -> Duration {
    parse_interval_ms(value, DEFAULT_ANALYSIS_INTERVAL)
}

/// `CAM4U_VISION_FULL_SCAN_MS` 的纯解析入口。
fn full_scan_interval_from(value: Option<&str>) -> Duration {
    parse_interval_ms(value, DEFAULT_FULL_SCAN_INTERVAL)
}

/// 允许通过环境变量调整分析频率，便于在低端/高端机器上实测。
fn analysis_interval() -> Duration {
    let value = std::env::var("CAM4U_VISION_INTERVAL_MS").ok();
    analysis_interval_from(value.as_deref())
}

/// 允许通过环境变量调整完整高召回扫描的周期。
fn full_scan_interval() -> Duration {
    let value = std::env::var("CAM4U_VISION_FULL_SCAN_MS").ok();
    full_scan_interval_from(value.as_deref())
}

/// 根据相机标签生成深度扫描的相位偏移（0..DEEP_SCAN_INTERVAL）。
///
/// 多台相机同时启动时，如果都在同一个时刻跑三二值化器 exhaustive 扫描，
/// 会周期性叠出 CPU 尖峰；按标签哈希错开后各相机的深度扫描均匀分布。
fn deep_scan_phase(label: &str) -> Duration {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in label.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let interval_ms = DEEP_SCAN_INTERVAL.as_millis() as u64;
    Duration::from_millis(hash % interval_ms.max(1))
}

/// 是否需要运行完整高召回扫描。
///
/// - 快速路径检测到候选但没有任何有效解码：立即回退（难码/旋转/反色等）；
/// - 达到周期（默认 250ms）；或深度扫描（额外尝试其他二值化器）到期。
fn needs_full_scan(
    fast: &[Detection],
    deep_due: bool,
    last_full_scan: Option<Instant>,
    now: Instant,
    full_interval: Duration,
) -> bool {
    deep_due
        || (!decode::has_valid_payload(fast) && !fast.is_empty())
        || last_full_scan.is_none_or(|at| now.saturating_duration_since(at) >= full_interval)
}

/// 合并快速扫描与完整扫描（或上次完整扫描）的结果。
///
/// 通过 [`decode::merge_detections`] 去重重叠框，两边的结果都会保留：
/// - 快速扫描为空时，完整扫描的候选 ROI 不会被丢掉；
/// - 快速扫描命中时，完整扫描额外发现的多码/候选也不会被丢掉。
fn merge_staged(fast: Vec<Detection>, full: Vec<Detection>) -> Vec<Detection> {
    match (fast.is_empty(), full.is_empty()) {
        (true, _) => full,
        (_, true) => fast,
        (false, false) => {
            let mut combined = Vec::with_capacity(fast.len() + full.len());
            combined.extend(fast);
            combined.extend(full);
            decode::merge_detections(combined)
        }
    }
}

/// 分阶段扫描跨帧保留的状态。
#[derive(Debug, Default)]
struct StagedState {
    last_epoch: Option<u64>,
    last_full_scan: Option<Instant>,
    last_full: Vec<Detection>,
}

impl StagedState {
    /// 切换码制 / `clear` 后不能沿用上一代的完整扫描结果。
    ///
    /// 返回是否发生了代次重置。
    fn sync_epoch(&mut self, epoch: u64) -> bool {
        if self.last_epoch == Some(epoch) {
            return false;
        }
        self.last_epoch = Some(epoch);
        self.last_full_scan = None;
        self.last_full.clear();
        true
    }
}

/// 对一帧执行分阶段扫描：快速路径优先；命中候选但未解码、周期到期或深度扫描
/// 到期时运行完整高召回路径，并按 [`merge_staged`] 合并结果。
///
/// `last_full` 保存最近一次完整扫描的检测结果；周期未到的快速路径帧会把它与
/// 当前快速结果合并，避免多码/候选在两次完整扫描之间闪烁。每次完整扫描（包括
/// 返回空结果）都会替换 `last_full`，旧结果不会越过下一次完整扫描继续生效。
fn analyze_staged(
    prepared: &Prepared,
    formats: &Formats,
    deep_due: bool,
    last_full_scan: &mut Option<Instant>,
    last_full: &mut Vec<Detection>,
    full_interval: Duration,
) -> Vec<Detection> {
    let fast = decode::decode_fast(prepared, formats);
    let now = Instant::now();
    if needs_full_scan(&fast, deep_due, *last_full_scan, now, full_interval) {
        let full = decode::decode_full(prepared, formats, deep_due);
        *last_full_scan = Some(now);
        *last_full = full.clone();
        merge_staged(fast, full)
    } else {
        merge_staged(fast, last_full.clone())
    }
}

/// 只有真正对有效帧和有效码制跑过深度扫描才推进下一次。
fn advance_deep_scan(next_deep_scan: &mut Instant, deep_due: bool, scan_now: Instant) {
    if deep_due {
        *next_deep_scan = scan_now + DEEP_SCAN_INTERVAL;
    }
}

/// 对已准备好的有效帧执行一次分析任务。
///
/// 空码制直接返回且不推进深度扫描；只有实际跑完分阶段扫描后才更新
/// `next_deep_scan`（panic 会向上传播，因而不会错误推进）。
fn analyze_prepared_job(
    prepared: &Prepared,
    formats: ScanFormats,
    deep_due: bool,
    scan_now: Instant,
    next_deep_scan: &mut Instant,
    staged: &mut StagedState,
    full_interval: Duration,
) -> Vec<Detection> {
    let parsed_formats = Formats::new(formats);
    if parsed_formats.is_empty() {
        return Vec::new();
    }
    let detections = analyze_staged(
        prepared,
        &parsed_formats,
        deep_due,
        &mut staged.last_full_scan,
        &mut staged.last_full,
        full_interval,
    );
    advance_deep_scan(next_deep_scan, deep_due, scan_now);
    detections
}

/// 在 `catch_unwind` 中分析准备好的帧，并确保成功或 panic 都回收 luma 缓冲。
fn analyze_with_buffers<T>(
    buffers: &mut PrepareBuffers,
    prepared: Prepared,
    analyze: impl FnOnce(&Prepared) -> T,
) -> Result<T, Box<dyn std::any::Any + Send>> {
    let outcome = catch_unwind(AssertUnwindSafe(|| analyze(&prepared)));
    // 分析结束立即回收 luma（包括缩放路径和 panic 情况），下一帧复用。
    buffers.recycle(prepared);
    outcome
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

/// 记录一次分析线程 panic：限制日志频率，并按冷却时间让界面提示一次。
fn report_analysis_panic(
    thread_label: &str,
    payload: &(dyn std::any::Any + Send),
    panics: &mut u64,
    panic_reporter: &mut PanicReporter,
    thread_error: &Mutex<Option<String>>,
) {
    *panics += 1;
    let message = crate::util::panic_message(payload);
    // 同一条错误只打印前几次，避免异常帧持续刷日志。
    if *panics <= 3 {
        log::error!("vision worker [{thread_label}]: analysis panicked: {message}");
    }
    // 识别失败不能静默：采集线程会取走这条信息，由界面提示一次。
    if panic_reporter.should_report(Instant::now()) {
        *thread_error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message);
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
    /// 工作线程是否正在分析；忙时采集线程直接丢弃新提交。
    ///
    /// 不变量：提交方先 Release 置 `true` 再写入 `job`，工作线程先处理完并
    /// 发布结果再 Release 置 `false`；双方用 Acquire 读取，配合 `job` 锁保证
    /// 不会把新任务覆盖到正在分析的帧上。
    busy: Arc<AtomicBool>,
    /// 两次提交分析之间的最小间隔。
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
        let busy = Arc::new(AtomicBool::new(false));
        let error = Arc::new(Mutex::new(None::<String>));
        let thread_job = Arc::clone(&job);
        let thread_latest = Arc::clone(&latest);
        let thread_busy = Arc::clone(&busy);
        let thread_error = Arc::clone(&error);
        let interval = analysis_interval();
        let label = label.into();
        let phase = deep_scan_phase(&label);

        let thread_label = label.clone();
        let join = thread::Builder::new()
            .name(format!("vision-{label}"))
            .spawn(move || {
                let profile = crate::util::env_flag("CAM4U_PROFILE");
                let full_interval = full_scan_interval();
                let mut buffers = PrepareBuffers::default();
                let mut analyses = 0u64;
                let mut staged = StagedState::default();
                let mut next_deep_scan = Instant::now() + phase;
                let mut analysis_total = Duration::ZERO;
                let mut report_started = Instant::now();
                let mut panics = 0u64;
                let mut panic_reporter = PanicReporter::default();

                while wake_rx.recv().is_ok() {
                    let Some(Job {
                        frame,
                        formats,
                        epoch,
                    }) = thread_job
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                    else {
                        // 提交后在唤醒前被 clear 掉，或收到的是旧唤醒通知。
                        thread_busy.store(false, Ordering::Release);
                        continue;
                    };
                    // 切换码制/clear 后不能沿用上一代的完整扫描结果。
                    staged.sync_epoch(epoch);
                    let started = Instant::now();
                    let scan_now = Instant::now();
                    let deep_due = scan_now >= next_deep_scan;

                    let prepared = match catch_unwind(AssertUnwindSafe(|| {
                        Prepared::from_frame_with(&frame, &mut buffers)
                    })) {
                        Ok(prepared) => prepared,
                        Err(payload) => {
                            report_analysis_panic(
                                &thread_label,
                                payload.as_ref(),
                                &mut panics,
                                &mut panic_reporter,
                                &thread_error,
                            );
                            None
                        }
                    };
                    let detections = match prepared {
                        Some(prepared) => {
                            let outcome =
                                analyze_with_buffers(&mut buffers, prepared, |prepared| {
                                    analyze_prepared_job(
                                        prepared,
                                        formats,
                                        deep_due,
                                        scan_now,
                                        &mut next_deep_scan,
                                        &mut staged,
                                        full_interval,
                                    )
                                });
                            match outcome {
                                Ok(detections) => detections,
                                Err(payload) => {
                                    report_analysis_panic(
                                        &thread_label,
                                        payload.as_ref(),
                                        &mut panics,
                                        &mut panic_reporter,
                                        &thread_error,
                                    );
                                    Vec::new()
                                }
                            }
                        }
                        None => Vec::new(),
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
                    // 结果已经发布（或按代次丢弃），允许采集线程提交下一帧。
                    thread_busy.store(false, Ordering::Release);
                }
            })?;

        Ok(Self {
            job,
            wake: Some(wake_tx),
            latest,
            error,
            busy,
            interval,
            last_submit: Cell::new(None),
            join: Some(join),
        })
    }

    /// 按当前选中的码制提交一帧；工作线程忙时静默丢弃新提交（不排队）。
    ///
    /// 这里只克隆轻量的 `Frame`（像素共享 `Arc` 句柄），灰度化/缩放/检测都在
    /// 工作线程中完成，不再阻塞采集线程。没有选中任何码制时会同时清空待分析
    /// 任务和最近结果，避免旧框继续留在画面上。
    pub fn submit(&self, frame: &Frame, formats: ScanFormats) {
        let Some(wake) = self.wake.as_ref() else {
            return;
        };
        if formats.is_empty() {
            self.clear();
            return;
        }

        // 分析线程还在处理上一帧时丢弃这次新提交，不覆盖/排队等待。
        if self.busy.load(Ordering::Acquire) {
            return;
        }

        // 扫码不要求跟随预览帧率；限制提交频率，进一步减少视觉线程负载。
        if self
            .last_submit
            .get()
            .is_some_and(|at| at.elapsed() < self.interval)
        {
            return;
        }
        self.last_submit.set(Some(Instant::now()));

        if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
            // 当前帧无法分析时清掉旧结果，避免上一帧的框继续套在新画面上。
            self.clear();
            return;
        }

        let epoch = self
            .latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .epoch;
        // 先置忙再发布任务，保证下一帧提交时一定能看到 busy=true。
        self.busy.store(true, Ordering::Release);
        *self.job.lock().unwrap_or_else(PoisonError::into_inner) = Some(Job {
            frame: frame.clone(),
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
    use crate::domain::detection::{DetectionKind, NormalizedRect, ScanFormat};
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

    fn assert_interval_parsing(parse: fn(Option<&str>) -> Duration, default: Duration) {
        assert_eq!(parse(None), default, "unset must use the default");
        assert_eq!(parse(Some("")), default, "empty must use the default");
        assert_eq!(parse(Some("125")), Duration::from_millis(125));
        assert_eq!(
            parse(Some(" 250 ")),
            Duration::from_millis(250),
            "whitespace around a valid value should be trimmed"
        );
        assert_eq!(parse(Some("0")), default, "zero must fall back to default");
        assert_eq!(
            parse(Some("not-a-number")),
            default,
            "invalid value must fall back to default"
        );
        assert_eq!(
            parse(Some("-10")),
            default,
            "negative value must fall back to default"
        );
    }

    #[test]
    fn cam4u_vision_interval_ms_parsing_uses_defaults_and_overrides() {
        assert_interval_parsing(analysis_interval_from, DEFAULT_ANALYSIS_INTERVAL);
    }

    #[test]
    fn cam4u_vision_full_scan_ms_parsing_uses_defaults_and_overrides() {
        assert_interval_parsing(full_scan_interval_from, DEFAULT_FULL_SCAN_INTERVAL);
    }

    #[test]
    fn staged_state_clears_carried_results_when_epoch_changes() {
        let mut state = StagedState {
            last_epoch: Some(7),
            last_full_scan: Some(Instant::now()),
            last_full: vec![synthetic_detection(Some("OLD"))],
        };

        assert!(!state.sync_epoch(7), "same epoch must keep state");
        assert!(state.last_full_scan.is_some());
        assert_eq!(state.last_full.len(), 1);

        assert!(state.sync_epoch(8), "new epoch must reset state");
        assert_eq!(state.last_epoch, Some(8));
        assert!(state.last_full_scan.is_none());
        assert!(state.last_full.is_empty());

        assert!(!state.sync_epoch(8));
        let mut fresh = StagedState::default();
        assert!(fresh.sync_epoch(0));
        assert_eq!(fresh.last_epoch, Some(0));
    }

    #[test]
    fn deep_scan_advances_only_after_prepared_valid_formats_run() {
        let frame = Frame::from_rgba(64, 64, vec![255; 64 * 64 * 4], 30.0);
        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        let full_interval = Duration::from_secs(10);
        let initial_next = Instant::now() + Duration::from_secs(30);
        let scan_now = initial_next;
        let mut next_deep_scan = initial_next;
        let mut staged = StagedState::default();

        // 空码制：不执行扫描，也不能推进深度扫描时钟。
        let detections = analyze_prepared_job(
            &prepared,
            ScanFormats::NONE,
            true,
            scan_now,
            &mut next_deep_scan,
            &mut staged,
            full_interval,
        );
        assert!(detections.is_empty());
        assert_eq!(next_deep_scan, initial_next);
        assert!(staged.last_full_scan.is_none());
        assert!(staged.last_full.is_empty());

        // 有效码制 + 深度扫描到期：实际执行后推进到 scan_now + 2s。
        let detections = analyze_prepared_job(
            &prepared,
            ScanFormats::ALL,
            true,
            scan_now,
            &mut next_deep_scan,
            &mut staged,
            full_interval,
        );
        assert!(detections.is_empty());
        assert_eq!(next_deep_scan, scan_now + DEEP_SCAN_INTERVAL);
        assert!(staged.last_full_scan.is_some());

        // deep_due 为 false：即使跑了普通扫描也不推进深度扫描时钟。
        let before = next_deep_scan;
        let _ = analyze_prepared_job(
            &prepared,
            ScanFormats::ALL,
            false,
            scan_now + Duration::from_millis(1),
            &mut next_deep_scan,
            &mut staged,
            full_interval,
        );
        assert_eq!(next_deep_scan, before);
    }

    #[test]
    fn panic_during_analysis_recycles_luma_buffer_and_reports_error() {
        let frame = Frame::from_rgba(64, 64, vec![255; 64 * 64 * 4], 30.0);
        let mut buffers = PrepareBuffers::default();
        let prepared = Prepared::from_frame_with(&frame, &mut buffers).expect("prepared frame");
        let luma_pointer = prepared.luma().as_ptr();

        let outcome = analyze_with_buffers::<Vec<Detection>>(&mut buffers, prepared, |_| {
            panic!("simulated analysis panic");
        });
        let payload = outcome.expect_err("panic must be propagated to the caller");
        assert_eq!(
            buffers.luma_buffer().as_ptr(),
            luma_pointer,
            "prepared luma buffer must be recycled even when analysis panics"
        );
        assert_eq!(buffers.luma_buffer().len(), 64 * 64);

        let mut panics = 0u64;
        let mut reporter = PanicReporter::default();
        let error = Mutex::new(None);
        report_analysis_panic("test", payload.as_ref(), &mut panics, &mut reporter, &error);
        assert_eq!(panics, 1);
        assert!(
            error
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|message| message.contains("simulated analysis panic")),
            "panic message must be published for the UI"
        );

        // 冷却期内再次 panic 只计数，不重复覆盖/提示。
        *error.lock().unwrap() = None;
        report_analysis_panic("test", payload.as_ref(), &mut panics, &mut reporter, &error);
        assert_eq!(panics, 2);
        assert!(
            error.lock().unwrap().is_none(),
            "panic within cooldown must not republish the error"
        );
    }

    fn fixture_image() -> image::RgbaImage {
        image::load_from_memory(include_bytes!("../../tests/fixtures/code128.png"))
            .expect("barcode fixture")
            .to_rgba8()
    }

    fn wait_for_payload<F>(worker: &VisionWorker, predicate: F, message: &str)
    where
        F: Fn(&Detection) -> bool,
    {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let latest = worker.latest();
            if latest.iter().any(&predicate) {
                return;
            }
            assert!(Instant::now() < deadline, "{message}: {latest:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn worker_eventually_publishes_barcode_detection() {
        let image = fixture_image();
        let (width, height) = image.dimensions();
        let frame = Frame::from_rgba(width, height, image.into_raw(), 30.0);

        let worker = VisionWorker::new("test").expect("vision worker thread");
        worker.submit(&frame, ScanFormats::ALL);

        wait_for_payload(
            &worker,
            |detection| detection.payload.as_deref() == Some("CAM4U-123456"),
            "vision worker did not publish a barcode detection",
        );
    }

    fn qr_fixture_image() -> image::RgbaImage {
        image::load_from_memory(include_bytes!("../../tests/fixtures/qr.png"))
            .expect("qr fixture")
            .to_rgba8()
    }

    fn noisy_barcode_image(density: u32) -> image::RgbaImage {
        let mut image = fixture_image();
        let mut seed = 12345u32;
        for pixel in image.pixels_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if (seed >> 16) % 100 < density {
                let value = if (seed >> 8) & 1 == 0 { 0 } else { 255 };
                pixel.0[0] = value;
                pixel.0[1] = value;
                pixel.0[2] = value;
            }
        }
        image
    }

    #[test]
    fn worker_decodes_rotated_and_inverted_frames() {
        let image = fixture_image();
        let rotated = image::imageops::rotate90(&image);
        let (width, height) = rotated.dimensions();
        let rotated_frame = Frame::from_rgba(width, height, rotated.into_raw(), 30.0);

        // 1D 条码的反色由 zxing 的 2D 路径覆盖，这里用二维码验证 try_invert。
        let mut inverted = qr_fixture_image();
        for pixel in inverted.pixels_mut() {
            pixel.0[0] = 255 - pixel.0[0];
            pixel.0[1] = 255 - pixel.0[1];
            pixel.0[2] = 255 - pixel.0[2];
        }
        let (width, height) = inverted.dimensions();
        let inverted_frame = Frame::from_rgba(width, height, inverted.into_raw(), 30.0);

        let worker = VisionWorker::new("rotated").expect("vision worker thread");
        worker.submit(&rotated_frame, ScanFormats::ALL);
        wait_for_payload(
            &worker,
            |detection| detection.payload.as_deref() == Some("CAM4U-123456"),
            "rotated barcode",
        );

        let worker = VisionWorker::new("inverted").expect("vision worker thread");
        worker.submit(&inverted_frame, ScanFormats::ALL);
        wait_for_payload(
            &worker,
            |detection| detection.payload.as_deref() == Some("CAM4U-QR"),
            "inverted QR",
        );
    }

    #[test]
    fn worker_decodes_noisy_barcode_via_full_pass() {
        let image = noisy_barcode_image(10);
        let (width, height) = image.dimensions();
        let frame = Frame::from_rgba(width, height, image.into_raw(), 30.0);

        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        let formats = Formats::new(ScanFormats::ALL);
        let fast = decode::decode_fast(&prepared, &formats);
        assert!(
            !decode::has_valid_payload(&fast),
            "fast pass should fail on the noisy fixture: {fast:?}"
        );

        let worker = VisionWorker::new("noisy").expect("vision worker thread");
        worker.submit(&frame, ScanFormats::ALL);
        wait_for_payload(
            &worker,
            |detection| detection.payload.as_deref() == Some("CAM4U-123456"),
            "noisy barcode",
        );
    }

    #[test]
    fn staged_scan_recovers_degraded_frame_on_periodic_full_pass() {
        let image = noisy_barcode_image(10);
        let (width, height) = image.dimensions();
        let frame = Frame::from_rgba(width, height, image.into_raw(), 30.0);
        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        let formats = Formats::new(ScanFormats::ALL);
        let interval = Duration::from_millis(250);

        // 距上次完整扫描很近且快速路径无候选：不触发完整扫描。
        let mut recent = Some(Instant::now());
        let mut last_full = Vec::new();
        let detections = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut recent,
            &mut last_full,
            interval,
        );
        assert!(!decode::has_valid_payload(&detections));

        // 周期到期：完整扫描找回噪声条码。
        let mut stale = Some(Instant::now() - interval - Duration::from_millis(1));
        let detections = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut stale,
            &mut last_full,
            interval,
        );
        assert!(
            detections
                .iter()
                .any(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
        );
        assert!(stale.is_some_and(|at| at.elapsed() < interval));
        assert!(!last_full.is_empty());
    }

    #[test]
    fn staged_scan_immediately_retries_candidates_without_payload() {
        let image = image::imageops::resize(
            &fixture_image(),
            203,
            81,
            image::imageops::FilterType::Triangle,
        );
        let (width, height) = image.dimensions();
        let frame = Frame::from_rgba(width, height, image.into_raw(), 30.0);
        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        let formats = Formats::new(ScanFormats::ALL);

        let fast = decode::decode_fast(&prepared, &formats);
        assert!(!fast.is_empty(), "expected candidate boxes");
        assert!(!decode::has_valid_payload(&fast));

        let interval = Duration::from_secs(10);
        let mut recent = Some(Instant::now());
        let mut last_full = Vec::new();
        let detections = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut recent,
            &mut last_full,
            interval,
        );
        // 即使周期未到也会立即跑完整扫描（候选无有效内容）。
        assert!(recent.is_some_and(|at| at.elapsed() < Duration::from_secs(1)));
        assert!(!detections.is_empty());
        assert!(!last_full.is_empty());
    }

    fn two_barcode_frame() -> Frame {
        let barcode = fixture_image();
        let mut canvas = image::RgbaImage::from_pixel(1280, 720, image::Rgba([245, 245, 245, 255]));
        image::imageops::replace(&mut canvas, &barcode, 30, 80);
        image::imageops::replace(&mut canvas, &barcode, 670, 400);
        Frame::from_rgba(1280, 720, canvas.into_raw(), 30.0)
    }

    #[test]
    fn worker_full_pass_finds_multiple_barcodes() {
        let frame = two_barcode_frame();

        let worker = VisionWorker::new("multi").expect("vision worker thread");
        worker.submit(&frame, ScanFormats::ALL);

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let latest = worker.latest();
            let decoded: Vec<_> = latest
                .iter()
                .filter(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
                .collect();
            if decoded.len() >= 2 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected two decoded barcodes, got {latest:?}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn synthetic_detection_at(x: f32, y: f32, payload: Option<&str>) -> Detection {
        Detection {
            rect: NormalizedRect {
                x,
                y,
                width: 0.2,
                height: 0.2,
            },
            quad: None,
            kind: if payload.is_some() {
                DetectionKind::Barcode
            } else {
                DetectionKind::Roi
            },
            format: payload.is_some().then_some(ScanFormat::Code128),
            payload: payload.map(str::to_string),
        }
    }

    fn synthetic_detection(payload: Option<&str>) -> Detection {
        synthetic_detection_at(0.1, 0.1, payload)
    }

    #[test]
    fn staged_scan_policy_falls_back_for_candidates_and_periodically() {
        let now = Instant::now();
        let interval = Duration::from_millis(250);
        let recent_full = Some(now - Duration::from_millis(50));
        let stale_full = Some(now - Duration::from_millis(300));

        // 候选但无有效解码：立即回退。
        let candidates = vec![synthetic_detection(None)];
        assert!(needs_full_scan(
            &candidates,
            false,
            recent_full,
            now,
            interval
        ));

        // 无候选且未到周期：普通帧不额外扫。
        assert!(!needs_full_scan(&[], false, recent_full, now, interval));

        // 有有效解码且未到周期：不额外扫。
        let valid = vec![synthetic_detection(Some("A"))];
        assert!(!needs_full_scan(&valid, false, recent_full, now, interval));

        // 周期到期或深度扫描到期：必须完整扫描。
        assert!(needs_full_scan(&valid, false, stale_full, now, interval));
        assert!(needs_full_scan(&[], true, recent_full, now, interval));
        assert!(needs_full_scan(&valid, false, None, now, interval));
    }

    #[test]
    fn staged_result_prefers_full_valid_decodes_and_keeps_fast_candidates() {
        let fast_candidate = vec![synthetic_detection(None)];
        let full_valid = vec![synthetic_detection(Some("FULL"))];
        let merged = merge_staged(fast_candidate.clone(), full_valid);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].payload.as_deref(), Some("FULL"));

        let full_candidates = vec![synthetic_detection(None)];
        let merged = merge_staged(fast_candidate, full_candidates);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].payload, None);
    }

    #[test]
    fn staged_merge_keeps_full_candidates_when_fast_is_empty() {
        let full_candidates = vec![
            synthetic_detection_at(0.05, 0.1, None),
            synthetic_detection_at(0.65, 0.6, None),
        ];
        let merged = merge_staged(Vec::new(), full_candidates);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().all(|detection| detection.payload.is_none()));
    }

    #[test]
    fn staged_merge_keeps_fast_and_additional_full_detections() {
        let fast = vec![synthetic_detection_at(0.05, 0.1, Some("FAST"))];
        let full = vec![
            synthetic_detection_at(0.05, 0.1, Some("FAST")),
            synthetic_detection_at(0.45, 0.1, Some("SECOND")),
            synthetic_detection_at(0.75, 0.3, None),
        ];
        let merged = merge_staged(fast, full);
        let payloads: Vec<_> = merged
            .iter()
            .filter_map(|detection| detection.payload.as_deref())
            .collect();
        assert_eq!(payloads.len(), 2);
        assert!(payloads.contains(&"FAST"));
        assert!(payloads.contains(&"SECOND"));
        assert!(merged.iter().any(|detection| detection.payload.is_none()));
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn staged_scan_reuses_last_full_detections_on_fast_only_frames() {
        let frame = two_barcode_frame();
        let prepared = Prepared::from_frame(&frame).expect("prepared frame");
        let formats = Formats::new(ScanFormats::ALL);
        let interval = Duration::from_secs(10);
        let mut last_full_scan = Some(Instant::now() - interval - Duration::from_millis(1));
        let mut last_full = Vec::new();

        let count_codes = |detections: &[Detection]| {
            detections
                .iter()
                .filter(|detection| detection.payload.as_deref() == Some("CAM4U-123456"))
                .count()
        };

        let first = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut last_full_scan,
            &mut last_full,
            interval,
        );
        assert_eq!(
            count_codes(&first),
            2,
            "periodic full scan should find both barcodes: {first:?}"
        );
        assert_eq!(count_codes(&last_full), 2);
        let full_scan_at = last_full_scan.expect("full scan timestamp");

        // 下一帧周期未到且快速路径有有效结果：不应重新完整扫描，
        // 但仍要携带上次完整扫描发现的第二个码，不能只剩一个。
        let second = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut last_full_scan,
            &mut last_full,
            interval,
        );
        assert_eq!(
            last_full_scan,
            Some(full_scan_at),
            "second frame must be fast-only"
        );
        assert_eq!(
            count_codes(&second),
            2,
            "fast-only frame dropped a code from the last full scan: {second:?}"
        );
    }

    #[test]
    fn staged_scan_clears_carried_detections_when_full_scan_is_empty() {
        let blank = Frame::from_rgba(64, 64, vec![255; 64 * 64 * 4], 30.0);
        let prepared = Prepared::from_frame(&blank).expect("prepared frame");
        let formats = Formats::new(ScanFormats::ALL);
        let interval = Duration::from_millis(250);
        let mut last_full = vec![
            synthetic_detection_at(0.1, 0.1, Some("STALE")),
            synthetic_detection_at(0.6, 0.6, None),
        ];
        let mut last_full_scan = Some(Instant::now() - interval - Duration::from_millis(1));

        let detections = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut last_full_scan,
            &mut last_full,
            interval,
        );
        assert!(
            detections.is_empty(),
            "empty full scan must clear stale carried detections: {detections:?}"
        );
        assert!(last_full.is_empty());

        // 周期未到的后续帧也不能再把旧结果带出来。
        let next = analyze_staged(
            &prepared,
            &formats,
            false,
            &mut last_full_scan,
            &mut last_full,
            interval,
        );
        assert!(next.is_empty());
    }

    #[test]
    fn deep_scan_phase_is_bounded_and_depends_on_label() {
        let a = deep_scan_phase("0-camera-a");
        let b = deep_scan_phase("1-camera-b");
        assert!(a < DEEP_SCAN_INTERVAL);
        assert!(b < DEEP_SCAN_INTERVAL);
        assert_eq!(a, deep_scan_phase("0-camera-a"));
        assert_ne!(a, b);
    }
}
