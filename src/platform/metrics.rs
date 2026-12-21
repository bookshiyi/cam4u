//! 每个相机线程的资源占用统计。
//!
//! - **CPU**：Linux 下由采集线程每秒调用 [`CameraMetrics::sample_cpu`] 轮询
//!   `/proc/self/task/<tid>/stat`，按两次采样之间消耗的 CPU 时间计算占用率
//!   （单线程最高约 100%）；UI 只读取原子值。
//! - **内存**：使用 [`tracking_allocator`] 的 allocation group 机制，把采集线程
//!   里申请的堆内存记到对应相机；即使内存在 UI 线程释放，也会归还给原相机。
//!   因此统计的是「该相机线程申请、当前仍然存活的 Rust 堆内存」。
//! - **FPS**：由 UI 直接从最新帧的 `capture_fps` 读取，不需要在这里统计。
//!
//! 说明：内存统计只覆盖 Rust 堆分配，不包含内核 mmap 缓冲和 GPU 纹理；
//! ffmpeg 录像子进程的 CPU/内存也不计入对应相机。

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use std::sync::LazyLock;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicI32;
use std::time::{Duration, Instant};

use tracking_allocator::{AllocationGroupId, AllocationGroupToken, AllocationTracker};

/// 可跟踪的相机内存组上限。
///
/// 每个组只占一个 `AtomicU64`（8 字节）；这里留足重试/热插拔的空间。
const MAX_GROUPS: usize = 4096;

/// 每个 allocation group 当前存活的堆内存字节数。
static GROUP_MEMORY: [AtomicU64; MAX_GROUPS] = [const { AtomicU64::new(0) }; MAX_GROUPS];

/// 把 `tracking_allocator` 的分配/释放事件记到对应的相机组。
struct CameraTracker;

impl AllocationTracker for CameraTracker {
    fn allocated(
        &self,
        _addr: usize,
        object_size: usize,
        _wrapped_size: usize,
        group_id: AllocationGroupId,
    ) {
        // 非相机线程的分配都归到 ROOT；不记录它们，避免给 UI/GPUI 的每次分配
        // 都增加一次共享原子操作。
        if group_id == AllocationGroupId::ROOT {
            return;
        }
        if let Some(counter) = GROUP_MEMORY.get(group_id.as_usize().get()) {
            counter.fetch_add(object_size as u64, Ordering::Relaxed);
        }
    }

    fn deallocated(
        &self,
        _addr: usize,
        object_size: usize,
        _wrapped_size: usize,
        source_group_id: AllocationGroupId,
        _current_group_id: AllocationGroupId,
    ) {
        if source_group_id == AllocationGroupId::ROOT {
            return;
        }
        if let Some(counter) = GROUP_MEMORY.get(source_group_id.as_usize().get()) {
            counter.fetch_sub(object_size as u64, Ordering::Relaxed);
        }
    }
}

/// 安装全局分配跟踪器；必须在启动任何相机之前调用一次。
pub fn init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        if let Err(error) =
            tracking_allocator::AllocationRegistry::set_global_tracker(CameraTracker)
        {
            log::warn!("camera metrics: failed to install allocation tracker: {error:?}");
        }
        tracking_allocator::AllocationRegistry::enable_tracking();
    });
}

/// 单个相机线程的运行时指标。
pub struct CameraMetrics {
    group: Option<AllocationGroupId>,
    cpu_percent_bits: AtomicU32,
    /// 以下字段只在 Linux 采样线程 CPU 时使用。
    #[cfg(target_os = "linux")]
    tid: AtomicI32,
    #[cfg(target_os = "linux")]
    cpu_last: Mutex<Option<(Instant, u64)>>,
    /// 最近一次成功采样 CPU 的时间；采集线程阻塞时 UI 据此显示 0。
    last_cpu_at: Mutex<Option<Instant>>,
}

impl CameraMetrics {
    /// 注册一个新的相机指标组。
    ///
    /// 返回的 token 需要移动到采集线程里并调用 `enter()`，该线程的堆分配才会
    /// 记到这个相机上。
    pub fn register() -> (Self, Option<AllocationGroupToken>) {
        let token = AllocationGroupToken::register();
        let group = token.as_ref().map(|token| token.id());

        (
            Self {
                group,
                cpu_percent_bits: AtomicU32::new(0.0f32.to_bits()),
                #[cfg(target_os = "linux")]
                tid: AtomicI32::new(0),
                #[cfg(target_os = "linux")]
                cpu_last: Mutex::new(None),
                last_cpu_at: Mutex::new(None),
            },
            token,
        )
    }

    /// 当前相机线程仍存活的堆内存字节数。
    pub fn memory_bytes(&self) -> u64 {
        let Some(group) = self.group.as_ref() else {
            return 0;
        };
        GROUP_MEMORY
            .get(group.as_usize().get())
            .map(|counter| counter.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 最近一次采样得到的 CPU 占用率（百分比）。
    fn cpu_percent(&self) -> f32 {
        f32::from_bits(self.cpu_percent_bits.load(Ordering::Relaxed))
    }

    /// 采样仍然新鲜时的 CPU 占用率；超过 3 秒没有新采样则返回 0。
    ///
    /// 采集线程阻塞在 `camera.frame()`/`camera.frame_raw()` 或已退出时，避免 UI 永远显示旧值。
    pub fn cpu_percent_fresh(&self) -> f32 {
        let fresh = self
            .last_cpu_at
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some_and(|at| at.elapsed() <= Duration::from_secs(3));
        if fresh { self.cpu_percent() } else { 0.0 }
    }

    /// 采集线程启动时调用：记录 TID 和第一次 CPU 基线。
    pub fn start_thread(&self) {
        #[cfg(target_os = "linux")]
        {
            let tid = unsafe { libc::gettid() };
            self.tid.store(tid, Ordering::Relaxed);

            if let Ok(mut last) = self.cpu_last.lock()
                && last.is_none()
                && let Some(ticks) = read_thread_ticks(tid)
            {
                *last = Some((Instant::now(), ticks));
            }
        }
    }

    /// 采样一次 CPU 占用率，建议每秒调用一次。
    pub fn sample_cpu(&self) {
        #[cfg(target_os = "linux")]
        {
            let tid = self.tid.load(Ordering::Relaxed);
            if tid <= 0 {
                return;
            }

            let Some(ticks) = read_thread_ticks(tid) else {
                // 线程已经退出（或 /proc 读不到）：占用率归零，并清掉 TID，
                // 避免 TID 被系统复用后把其他线程的 CPU 记到这个相机上。
                self.tid.store(0, Ordering::Relaxed);
                self.cpu_percent_bits
                    .store(0.0f32.to_bits(), Ordering::Relaxed);
                *self.last_cpu_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return;
            };

            let now = Instant::now();
            let mut last = self.cpu_last.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((prev_time, prev_ticks)) = *last {
                let elapsed = now.duration_since(prev_time).as_secs_f32();
                if elapsed > 0.05 {
                    let delta = ticks.saturating_sub(prev_ticks) as f32;
                    let percent = delta / clock_ticks_per_second() / elapsed * 100.0;
                    self.cpu_percent_bits
                        .store(percent.to_bits(), Ordering::Relaxed);
                }
            }
            *last = Some((now, ticks));
            *self.last_cpu_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(now);
        }
    }
}

#[cfg(target_os = "linux")]
fn clock_ticks_per_second() -> f32 {
    fn sysconf_ticks() -> f32 {
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks > 0 { ticks as f32 } else { 100.0 }
    }

    static TICKS: LazyLock<f32> = LazyLock::new(sysconf_ticks);
    *TICKS
}

#[cfg(target_os = "linux")]
fn read_thread_ticks(tid: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).ok()?;
    parse_cpu_ticks(&stat)
}

/// 从 `/proc/.../stat` 中解析 utime + stime（单位：clock ticks）。
///
/// 进程名可能包含空格和括号，因此从最后一个 `)` 之后再按空格切分。
#[cfg(target_os = "linux")]
fn parse_cpu_ticks(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // fields[0] 是第 3 个字段（state），utime 是第 14 个、stime 是第 15 个。
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some(utime + stime)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn parses_cpu_ticks_after_parenthesized_name() {
        let line = "1234 (cam era (usb)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 \
                    16 17 18 19 20 21 22 23 24 25 26 27 28 29";
        // utime = 第 14 个字段 = 11，stime = 第 15 个字段 = 12。
        assert_eq!(parse_cpu_ticks(line), Some(23));
    }

    #[test]
    fn allocations_are_attributed_to_the_entered_group() {
        init();
        let (metrics, mut token) = CameraMetrics::register();
        let baseline = metrics.memory_bytes();

        let guard = token.as_mut().map(|token| token.enter());
        // `black_box` 防止优化器把未使用的堆分配直接删掉。
        let boxed = std::hint::black_box(Box::new([0u8; 4096]));
        assert!(metrics.memory_bytes() >= baseline + 4096);

        drop(boxed);
        assert_eq!(metrics.memory_bytes(), baseline);
        drop(guard);
    }

    #[test]
    fn cross_thread_free_returns_memory_to_the_camera() {
        init();
        let (metrics, mut token) = CameraMetrics::register();
        let metrics = std::sync::Arc::new(metrics);

        let buffer = std::thread::spawn(move || {
            let _guard = token.as_mut().map(|token| token.enter());
            std::hint::black_box(vec![0u8; 4096])
        })
        .join()
        .unwrap();

        // 内存在采集线程申请，UI 线程仍能看到占用。
        assert!(metrics.memory_bytes() >= 4096);

        // 在 UI 线程释放，也要归还给采集线程的计数。
        drop(buffer);
        assert_eq!(metrics.memory_bytes(), 0);
    }
}
