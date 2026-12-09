//! 每个相机线程的资源占用统计。
//!
//! - **CPU**：Linux 下轮询 `/proc/self/task/<tid>/stat`，按两次采样之间消耗的
//!   CPU 时间计算占用率（单线程最高约 100%）。
//! - **内存**：全局分配器在每次分配前加一个小 header，记录这次分配来自哪个
//!   相机线程；释放时（即使发生在 UI 线程）再把字节数归还给对应的相机。
//!   因此统计的是「该相机线程申请、当前仍然存活的堆内存」。
//! - **FPS**：由 UI 直接从最新帧的 `capture_fps` 读取，不需要在这里统计。
//!
//! 说明：内存统计只覆盖 Rust 堆分配，不包含内核 mmap 缓冲和 GPU 纹理；
//! ffmpeg 录像子进程的 CPU/内存也不计入对应相机。

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::ptr;
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

/// 可跟踪的相机线程数量上限。
///
/// 每个槽位只泄露一个 `AtomicU64`（8 字节）；这里留足重试/热插拔的空间，
/// 避免反复重连后槽位耗尽。正常使用远达不到该数量。
const MAX_SLOTS: usize = 4096;

static NEXT_SLOT: AtomicUsize = AtomicUsize::new(0);
static SLOT_MEMORY: [AtomicPtr<AtomicU64>; MAX_SLOTS] =
    [const { AtomicPtr::new(ptr::null_mut()) }; MAX_SLOTS];

thread_local! {
    /// 当前线程所属的相机槽位；-1 表示不统计（UI 线程、临时线程等）。
    static CURRENT_SLOT: Cell<i32> = const { Cell::new(-1) };
}

/// 单个相机线程的运行时指标。
pub struct CameraMetrics {
    slot: i32,
    /// 指向全局槽位中的同一个原子计数器；使用泄露的 `Box` 保证生命周期。
    memory: &'static AtomicU64,
    cpu_percent_bits: AtomicU32,
    tid: AtomicI32,
    cpu_last: Mutex<Option<(Instant, u64)>>,
}

impl CameraMetrics {
    /// 注册一个新的相机指标槽位。
    pub fn register() -> Self {
        let memory: &'static AtomicU64 = Box::leak(Box::new(AtomicU64::new(0)));
        let raw_slot = NEXT_SLOT.fetch_add(1, Ordering::Relaxed);
        let slot = if raw_slot < MAX_SLOTS {
            SLOT_MEMORY[raw_slot].store(memory as *const _ as *mut _, Ordering::Release);
            raw_slot as i32
        } else {
            log::warn!("camera metrics: too many slots, memory tracking disabled");
            -1
        };

        Self {
            slot,
            memory,
            cpu_percent_bits: AtomicU32::new(0.0f32.to_bits()),
            tid: AtomicI32::new(0),
            cpu_last: Mutex::new(None),
        }
    }

    /// 当前相机线程仍存活的堆内存字节数。
    pub fn memory_bytes(&self) -> u64 {
        self.memory.load(Ordering::Relaxed)
    }

    /// 最近一次采样得到的 CPU 占用率（百分比）。
    pub fn cpu_percent(&self) -> f32 {
        f32::from_bits(self.cpu_percent_bits.load(Ordering::Relaxed))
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
                // 线程已经退出（或 /proc 读不到）：占用率归零。
                self.cpu_percent_bits
                    .store(0.0f32.to_bits(), Ordering::Relaxed);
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
        }
    }
}

/// 把当前线程标记为某个相机的采集线程。
///
/// guard 存活期间，该线程的所有堆分配都会计入对应相机的内存。
pub fn attach(metrics: &CameraMetrics) -> AttachGuard {
    #[cfg(target_os = "linux")]
    {
        let tid = unsafe { libc::gettid() };
        metrics.tid.store(tid, Ordering::Relaxed);
        // 先记录一次基线，1 秒后的第一次采样就有意义。
        if let Ok(mut last) = metrics.cpu_last.lock()
            && last.is_none()
            && let Some(ticks) = read_thread_ticks(tid)
        {
            *last = Some((Instant::now(), ticks));
        }
    }

    let previous = CURRENT_SLOT
        .try_with(|slot| slot.replace(metrics.slot))
        .unwrap_or(-1);
    AttachGuard { previous }
}

pub struct AttachGuard {
    previous: i32,
}

impl Drop for AttachGuard {
    fn drop(&mut self) {
        let _ = CURRENT_SLOT.try_with(|slot| slot.set(self.previous));
    }
}

/// 统计用全局分配器：给每个分配加 header，按相机线程归属内存。
pub struct TrackingAllocator;

#[derive(Clone, Copy)]
struct Header {
    size: usize,
    slot: i32,
}

const HEADER_SIZE: usize = std::mem::size_of::<Header>();

unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(std::mem::align_of::<Header>());
        let offset = align_up(HEADER_SIZE, align);
        let Some(total) = layout.size().checked_add(offset) else {
            return ptr::null_mut();
        };
        let Ok(full) = Layout::from_size_align(total, align) else {
            return ptr::null_mut();
        };

        let base = unsafe { System.alloc(full) };
        if base.is_null() {
            return base;
        }

        let slot = current_slot();
        unsafe {
            (base as *mut Header).write(Header {
                size: layout.size(),
                slot,
            });
        }
        add_memory(slot, layout.size() as u64);

        unsafe { base.add(offset) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let align = layout.align().max(std::mem::align_of::<Header>());
        let offset = align_up(HEADER_SIZE, align);
        let base = unsafe { ptr.sub(offset) };
        let header = unsafe { (base as *const Header).read() };

        sub_memory(header.slot, header.size as u64);

        let full = unsafe { Layout::from_size_align_unchecked(header.size + offset, align) };
        unsafe { System.dealloc(base, full) };
    }
}

fn align_up(value: usize, align: usize) -> usize {
    (value + align - 1) & !(align - 1)
}

fn current_slot() -> i32 {
    CURRENT_SLOT.try_with(Cell::get).unwrap_or(-1)
}

fn slot_counter(slot: i32) -> Option<&'static AtomicU64> {
    let index = usize::try_from(slot).ok()?;
    let ptr = SLOT_MEMORY.get(index)?.load(Ordering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &*ptr })
    }
}

fn add_memory(slot: i32, bytes: u64) {
    if let Some(counter) = slot_counter(slot) {
        counter.fetch_add(bytes, Ordering::Relaxed);
    }
}

fn sub_memory(slot: i32, bytes: u64) {
    if let Some(counter) = slot_counter(slot) {
        counter.fetch_sub(bytes, Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
fn clock_ticks_per_second() -> f32 {
    fn sysconf_ticks() -> f32 {
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks > 0 { ticks as f32 } else { 100.0 }
    }

    static TICKS: OnceLock<f32> = OnceLock::new();
    *TICKS.get_or_init(sysconf_ticks)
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
    fn allocations_are_attributed_to_the_attached_thread() {
        let metrics = CameraMetrics::register();
        let baseline = metrics.memory_bytes();

        let guard = attach(&metrics);
        // `black_box` 防止优化器把未使用的堆分配直接删掉。
        let boxed = std::hint::black_box(Box::new([0u8; 4096]));
        assert!(metrics.memory_bytes() >= baseline + 4096);

        drop(boxed);
        assert_eq!(metrics.memory_bytes(), baseline);
        drop(guard);
    }

    #[test]
    fn cross_thread_free_returns_memory_to_the_camera() {
        let metrics = std::sync::Arc::new(CameraMetrics::register());
        let worker_metrics = std::sync::Arc::clone(&metrics);

        let buffer = std::thread::spawn(move || {
            let _guard = attach(&worker_metrics);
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
