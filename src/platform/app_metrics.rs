//! 整个应用的运行时资源占用。
//!
//! - **FPS**：统计 `Cam4uApp::render` 的调用频率，表示应用实际的重绘帧率
//!   （gpui-fps 的 HUD 会给出更细的帧时间和 present 帧率）。
//! - **CPU / RAM**：Linux 下用 [`sysinfo`] 读取当前进程及其子进程；其他平台只统计
//!   主进程。CPU 是单核百分比，多线程应用可能超过 100%；RAM 是进程 RSS。
//! - **GPU**：Linux 下直接读 DRM fdinfo 中最忙的引擎（与 nvtop / intel_gpu_top /
//!   gpui-fps 的做法一致）；Windows 用 `sysinfo` 的 GPU Engine 计数器，macOS 用
//!   `sysinfo` 的 IORegistry/IOAccelerator 累计时间。驱动不提供时返回 `None`，
//!   UI 显示 `N/A`。
//!
//! 子进程通过 Linux 的 `/proc/<pid>/task/<tid>/children` 递归发现，因此录像时
//! ffmpeg 的 CPU / RSS 会一并算进「整个应用」。其他平台目前只统计主进程。
//!
//! 采样由 `spawn` 启动的独立线程每秒执行一次，UI 线程只接收结果。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_channel::Sender;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[cfg(target_os = "linux")]
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "linux")]
use std::fs;

use crate::platform::MetricsPoint;

/// 整个应用的资源采样器。
pub struct AppMetrics {
    system: Option<System>,
    pid: Pid,
    /// 当前进程及其全部子进程，用于把 ffmpeg 等算进「整个应用」。
    tree: Vec<Pid>,
    last_frames: u64,
    last_sample: Instant,
    /// 上一次成功读到的 CPU / 内存；进程短暂不可读时继续沿用，避免 UI 掉到 0。
    last_cpu: f32,
    last_ram_bytes: u64,
    #[cfg(target_os = "linux")]
    gpu: Option<DrmGpuProbe>,
    #[cfg(not(target_os = "linux"))]
    gpu_seen: bool,
}

impl AppMetrics {
    pub fn new() -> Self {
        let pid = Pid::from_u32(std::process::id());
        let system = System::new().map_err(|error| {
            log::warn!("app metrics: failed to initialize system sampler: {error}");
        });
        let mut metrics = Self {
            system: system.ok(),
            pid,
            tree: Vec::new(),
            last_frames: 0,
            last_sample: Instant::now(),
            last_cpu: 0.0,
            last_ram_bytes: 0,
            #[cfg(target_os = "linux")]
            gpu: DrmGpuProbe::new(),
            #[cfg(not(target_os = "linux"))]
            gpu_seen: false,
        };
        // 先刷新一次建立 CPU/GPU 的基线。
        metrics.refresh();
        #[cfg(target_os = "linux")]
        if let Some(gpu) = metrics.gpu.as_mut() {
            // 第一次采样只建立 DRM 计数器的基线。
            let _ = gpu.sample();
        }
        metrics
    }

    fn refresh(&mut self) {
        // 子进程可能由采集线程启动（ffmpeg），因此要扫描所有线程的 children。
        self.tree = process_tree(self.pid);

        let Some(system) = self.system.as_mut() else {
            return;
        };
        let refresh_kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
        #[cfg(not(target_os = "linux"))]
        let refresh_kind = refresh_kind.with_gpu_usage();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&self.tree), true, refresh_kind);
    }

    /// 采样一次，建议每秒调用。`frames_total` 是 UI 线程累计的渲染帧数。
    pub fn sample(&mut self, frames_total: u64) -> MetricsPoint {
        self.refresh();

        let now = Instant::now();
        let elapsed = now
            .duration_since(self.last_sample)
            .as_secs_f32()
            .max(0.001);
        let frames = frames_total.saturating_sub(self.last_frames);
        self.last_frames = frames_total;
        self.last_sample = now;

        // 汇总主进程和所有子进程；ffmpeg 录像进程也在这里。
        let (mut cpu, mut memory_bytes, mut found) = (0.0, 0u64, false);
        if let Some(system) = self.system.as_ref() {
            for pid in &self.tree {
                if let Some(process) = system.process(*pid) {
                    cpu += process.cpu_usage();
                    memory_bytes = memory_bytes.saturating_add(process.memory());
                    found = true;
                }
            }
        }
        // 读取失败时沿用上次成功值，而不是显示 0。
        if !found {
            cpu = self.last_cpu;
            memory_bytes = self.last_ram_bytes;
        }

        #[cfg(target_os = "linux")]
        let (gpu, gpu_available) = match self.gpu.as_mut().and_then(DrmGpuProbe::sample) {
            Some(usage) => (usage.clamp(0.0, 100.0), true),
            None => (0.0, false),
        };

        // Linux 之外仍用 sysinfo。sysinfo 在 GPU 完全空闲（计数没有增长）时会
        // 返回 None；一旦确认过 GPU 可用，就把它当作 0%，而不是闪现 N/A。
        #[cfg(not(target_os = "linux"))]
        let gpu_reading = self
            .system
            .as_ref()
            .and_then(|system| system.process(self.pid))
            .and_then(|process| process.gpu_usage());
        #[cfg(not(target_os = "linux"))]
        let (gpu, gpu_available) = match gpu_reading {
            Some(usage) => {
                self.gpu_seen = true;
                (usage.clamp(0.0, 100.0), true)
            }
            None if self.gpu_seen => (0.0, true),
            None => (0.0, false),
        };

        let sample = MetricsPoint {
            fps: frames as f32 / elapsed,
            cpu,
            cpu_available: self.system.is_some(),
            gpu,
            gpu_available,
            ram_bytes: memory_bytes,
        };
        self.last_cpu = cpu;
        self.last_ram_bytes = memory_bytes;
        sample
    }
}

/// 启动后台采样线程：每秒读取一次进程资源，通过 `sender` 交给 UI 应用。
///
/// `sysinfo` 刷新、进程树遍历和 DRM fdinfo 读取都不再占用 GPUI 主线程。
/// UI 侧丢弃接收端后线程会在下一次发送失败时退出。
pub(crate) fn spawn(sender: Sender<MetricsPoint>, frames: Arc<AtomicU64>) {
    let spawn = std::thread::Builder::new()
        .name("cam4u-metrics".to_string())
        .spawn(move || {
            let mut metrics = AppMetrics::new();
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let sample = metrics.sample(frames.load(Ordering::Relaxed));
                match sender.try_send(sample) {
                    Ok(()) => {}
                    // UI 暂时忙：丢掉这一秒的采样，不阻塞后台线程。
                    Err(async_channel::TrySendError::Full(_)) => {}
                    Err(async_channel::TrySendError::Closed(_)) => break,
                }
            }
        });
    if let Err(error) = spawn {
        log::warn!("app metrics: failed to spawn background sampler: {error}");
    }
}

impl Default for AppMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// 当前进程及全部子进程。
///
/// Linux 把子进程挂在「创建它的线程」下面，因此 ffmpeg 不在主线程的
/// `children` 里；这里遍历 `/proc/self/task/*/children`，再递归向下找。
#[cfg(target_os = "linux")]
fn process_tree(root: Pid) -> Vec<Pid> {
    let mut seen = HashSet::new();
    let mut pending = vec![root];
    let mut tree = Vec::new();

    while let Some(pid) = pending.pop() {
        if !seen.insert(pid) {
            continue;
        }
        tree.push(pid);
        pending.extend(child_pids(pid));
    }

    tree
}

#[cfg(not(target_os = "linux"))]
fn process_tree(root: Pid) -> Vec<Pid> {
    vec![root]
}

#[cfg(target_os = "linux")]
fn child_pids(pid: Pid) -> Vec<Pid> {
    let mut children = Vec::new();
    let Some(tasks) = fs::read_dir(format!("/proc/{}/task", pid.as_u32())).ok() else {
        return children;
    };

    for task in tasks.flatten() {
        let Ok(contents) = fs::read_to_string(task.path().join("children")) else {
            continue;
        };
        for token in contents.split_whitespace() {
            let Ok(child) = token.parse::<u32>() else {
                continue;
            };
            let child = Pid::from_u32(child);
            if child != pid && !children.contains(&child) {
                children.push(child);
            }
        }
    }

    children
}

/// 读取本进程 DRM fdinfo 里的 GPU 引擎忙时。
///
/// 一个 fdinfo 里可能同时有 render / copy / video 等多个引擎；这里取最忙的
/// 一个，而不是相加，避免多个引擎并行时把结果推到 100% 以上。多个 fd 可能
/// 属于同一个 DRM client，会重复上报同一组计数，因此按 `drm-client-id` 去重。
#[cfg(target_os = "linux")]
struct DrmGpuProbe {
    last: Option<(HashMap<String, u64>, Instant)>,
}

#[cfg(target_os = "linux")]
impl DrmGpuProbe {
    fn new() -> Option<Self> {
        // 只确认 fdinfo 可读；驱动是否真的提供 DRM 引擎计数，由第一次采样决定。
        fs::metadata("/proc/self/fdinfo").ok()?;
        Some(Self { last: None })
    }

    fn sample(&mut self) -> Option<f32> {
        let busy = drm_engine_nanoseconds()?;
        let now = Instant::now();
        let (previous, at) = self.last.replace((busy.clone(), now))?;

        let elapsed = now.duration_since(at).as_nanos();
        if elapsed == 0 {
            return None;
        }

        busy.iter()
            .map(|(engine, used)| {
                // 引擎计数只增不减；驱动重新上报时从 0 开始，用饱和减法处理。
                let gained = used.saturating_sub(previous.get(engine).copied().unwrap_or(0));
                gained as f64 / elapsed as f64 * 100.0
            })
            .reduce(f64::max)
            .map(|usage| usage as f32)
    }
}

#[cfg(target_os = "linux")]
fn drm_engine_nanoseconds() -> Option<HashMap<String, u64>> {
    let mut totals: HashMap<String, u64> = HashMap::new();
    let mut counted = HashSet::new();
    let mut found = false;

    for entry in fs::read_dir("/proc/self/fdinfo").ok()?.flatten() {
        // fd 可能在列目录和读取之间关闭；大多数 fd 本来也不是 DRM。
        let Ok(fdinfo) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(client) = drm_client_id(&fdinfo) else {
            continue;
        };
        // 同一个 client 的多个 fd 会重复上报同一组计数。
        if !counted.insert(client) {
            continue;
        }

        for (engine, used) in drm_engines(&fdinfo) {
            found = true;
            *totals.entry(engine).or_default() += used;
        }
    }

    found.then_some(totals)
}

#[cfg(target_os = "linux")]
fn drm_client_id(fdinfo: &str) -> Option<u64> {
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix("drm-client-id:"))
        .and_then(|id| id.trim().parse().ok())
}

#[cfg(target_os = "linux")]
fn drm_engines(fdinfo: &str) -> impl Iterator<Item = (String, u64)> + '_ {
    fdinfo.lines().filter_map(|line| {
        let (engine, busy) = line.strip_prefix("drm-engine-")?.split_once(':')?;
        // drm-engine-capacity-* 也带这个前缀，但单位是引擎数量而不是 ns。
        let nanoseconds = busy.trim().strip_suffix("ns")?;
        Some((engine.to_owned(), nanoseconds.trim().parse().ok()?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn samples_frames_and_process_memory() {
        let mut metrics = AppMetrics::new();
        std::thread::sleep(Duration::from_millis(200));
        let sample = metrics.sample(10);

        assert!(sample.fps > 0.0);
        assert!(sample.ram_bytes > 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn process_tree_includes_children_spawned_by_other_threads() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .expect("spawn sleep");
        let child_pid = Pid::from_u32(child.id());

        let tree = process_tree(Pid::from_u32(std::process::id()));
        assert!(
            tree.contains(&child_pid),
            "expected {child_pid:?} in process tree {tree:?}"
        );

        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_drm_engine_counters() {
        let fdinfo = "\
pos:\t0
drm-driver:\tamdgpu
drm-client-id:\t42
drm-engine-gfx:\t1200000 ns
drm-engine-compute:\t0 ns
drm-engine-capacity-gfx:\t2
drm-memory-vram:\t131072 KiB
";

        assert_eq!(drm_client_id(fdinfo), Some(42));
        let mut engines: Vec<_> = drm_engines(fdinfo).collect();
        engines.sort();
        assert_eq!(
            engines,
            vec![("compute".to_owned(), 0), ("gfx".to_owned(), 1_200_000)]
        );
    }
}
