//! 进程级 GPU 占用采样。
//!
//! Linux 上读取本进程每个 DRM fd 的 `/proc/self/fdinfo/<fd>`：内核通过
//! `drm-engine-*` 暴露每个 client 在各引擎上的累计忙时间（i915、amdgpu、xe、
//! panfrost 等驱动支持）。两次采样之间取「最忙引擎」的增量除以墙钟时间，
//! 得到本进程的 GPU 占用率。
//!
//! 这段逻辑与 gpui-kit 同组织的成熟实现 `gpui-fps` 保持一致：
//! - 同一个 `drm-client-id` 可能对应多个 fd，只统计一次；
//! - 不同引擎（render / copy / video）并行工作，取最忙引擎而不是求和；
//! - NVIDIA 专有驱动不在 fdinfo 里暴露 engine 计数，回退到 sysfs
//!   `gpu_busy_percent`（若存在）。
//!
//! 注意：操作系统只能统计到「进程/DRM client」级别，无法直接区分同一进程里
//! 每个相机各自用了多少 GPU。UI 层会按每个相机的帧吞吐量
//! （分辨率 × 帧率）把进程 GPU 占用分摊到各相机，因此单个相机的 GPU
//! 数值是估算值。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::time::Instant;

/// 每个 fd 的 fdinfo 路径前缀；本进程的 DRM fd 都包含在这里。
const FDINFO: &str = "/proc/self/fdinfo";

/// 多个 fd 可能属于同一个 DRM client，并重复报告相同的累计值。
const CLIENT_ID: &str = "drm-client-id:";

/// 引擎忙时间格式：`drm-engine-render: 12345 ns`。
/// `drm-engine-capacity-*` 也带这个前缀，但它的单位不是纳秒，需要过滤。
const ENGINE: &str = "drm-engine-";
const NANOSECONDS: &str = "ns";

/// 进程 GPU 占用采样器；需要持续调用 [`GpuSampler::sample`] 来获得差值。
pub struct GpuSampler {
    /// 上一次各引擎的累计繁忙时间和采样时刻。
    last: Option<(HashMap<String, u64>, Instant)>,
}

impl GpuSampler {
    pub fn new() -> Self {
        Self { last: None }
    }

    /// 返回当前进程的 GPU 占用率（0–100）。第一次调用只建立基线，返回 `None`。
    pub fn sample(&mut self) -> Option<f32> {
        #[cfg(target_os = "linux")]
        {
            let Some(busy) = engine_nanoseconds() else {
                self.last = None;
                return read_sysfs_busy();
            };

            let now = Instant::now();
            let (previous, at) = self.last.replace((busy.clone(), now))?;

            let elapsed = now.duration_since(at).as_nanos();
            if elapsed == 0 {
                return None;
            }

            busy.iter()
                .map(|(engine, used)| {
                    // 引擎停止使用后计数可能被重置为 0，使用 saturating。
                    let gained = used.saturating_sub(previous.get(engine).copied().unwrap_or(0));
                    gained as f64 / elapsed as f64 * 100.0
                })
                .reduce(f64::max)
                .map(|busy| (busy as f32).clamp(0.0, 100.0))
        }

        #[cfg(not(target_os = "linux"))]
        {
            self.last = None;
            None
        }
    }
}

/// 汇总本进程所有 DRM client 的引擎累计时间（纳秒），按引擎名分组。
#[cfg(target_os = "linux")]
fn engine_nanoseconds() -> Option<HashMap<String, u64>> {
    let mut totals: HashMap<String, u64> = HashMap::new();
    // 同一个 client 的多个 fd 会报告相同值，只取第一个。
    let mut counted = HashSet::new();
    let mut found = false;

    for entry in fs::read_dir(FDINFO).ok()?.flatten() {
        // fd 可能在列举和读取之间关闭；大多数 fd 也不是 DRM 设备。
        let Ok(fdinfo) = fs::read_to_string(entry.path()) else {
            continue;
        };
        let Some(client) = client_id(&fdinfo) else {
            continue;
        };
        if !counted.insert(client) {
            continue;
        }

        for (engine, used) in engines(&fdinfo) {
            found = true;
            *totals.entry(engine).or_default() += used;
        }
    }

    found.then_some(totals)
}

#[cfg(target_os = "linux")]
fn client_id(fdinfo: &str) -> Option<u64> {
    fdinfo
        .lines()
        .find_map(|line| line.strip_prefix(CLIENT_ID))
        .and_then(|id| id.trim().parse().ok())
}

#[cfg(target_os = "linux")]
fn engines(fdinfo: &str) -> impl Iterator<Item = (String, u64)> {
    fdinfo.lines().filter_map(|line| {
        let (engine, busy) = line.strip_prefix(ENGINE)?.split_once(':')?;
        let nanoseconds = busy.trim().strip_suffix(NANOSECONDS)?;
        Some((engine.to_owned(), nanoseconds.trim().parse().ok()?))
    })
}

/// amdgpu 等驱动在 sysfs 暴露的全局 GPU 占用率（跨进程）。
///
/// 仅在 fdinfo 不可用时作为兜底；它不是本进程的精确值。
#[cfg(target_os = "linux")]
fn read_sysfs_busy() -> Option<f32> {
    let entries = fs::read_dir("/sys/class/drm").ok()?;
    let mut busiest: Option<f32> = None;

    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("card") {
            continue;
        }

        let path = entry.path().join("device/gpu_busy_percent");
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(percent) = text.trim().parse::<f32>() else {
            continue;
        };

        busiest = Some(busiest.map_or(percent, |current| current.max(percent)));
    }

    busiest
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const FDINFO_SAMPLE: &str = "\
pos:\t0
drm-driver:\tamdgpu
drm-client-id:\t42
drm-engine-gfx:\t1200000 ns
drm-engine-compute:\t0 ns
drm-engine-capacity-gfx:\t2
drm-memory-vram:\t131072 KiB
";

    #[test]
    fn reads_engine_times_and_skips_capacity_counters() {
        assert_eq!(client_id(FDINFO_SAMPLE), Some(42));

        let mut engines: Vec<_> = engines(FDINFO_SAMPLE).collect();
        engines.sort();
        assert_eq!(
            engines,
            vec![("compute".to_owned(), 0), ("gfx".to_owned(), 1_200_000)],
            "`drm-engine-capacity-gfx` counts engines, not nanoseconds"
        );
    }

    #[test]
    fn a_descriptor_without_drm_counters_reports_nothing() {
        let fdinfo = "pos:\t0\nflags:\t02\nmnt_id:\t24\n";
        assert_eq!(client_id(fdinfo), None);
        assert_eq!(engines(fdinfo).count(), 0);
    }
}
