//! 进程级 GPU 占用采样。
//!
//! 使用 [`sysinfo`] 的 `gpu` feature：Linux 下它读取本进程 DRM fd 的
//! `/proc/self/fdinfo`（按 `drm-client-id` 去重，统计 `drm-engine-*` 引擎时间），
//! Windows 下使用 GPU Engine 性能计数器；拿不到时返回 `None`。
//!
//! 注意：操作系统只能统计到「进程」级别，无法直接区分同一进程里每个相机
//! 各自用了多少 GPU。UI 层会按每个相机的帧吞吐量（分辨率 × 帧率）把进程
//! GPU 占用分摊到各相机，因此单个相机的 GPU 数值是估算值。

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// 进程 GPU 占用采样器；需要持续调用 [`GpuSampler::sample`] 获得差值。
pub struct GpuSampler {
    system: Option<System>,
    pid: Pid,
}

impl GpuSampler {
    pub fn new() -> Self {
        let pid = Pid::from_u32(std::process::id());
        let mut sampler = Self {
            system: System::new().ok(),
            pid,
        };
        // 第一次刷新只建立 GPU 时间的基线，`sample` 才能算出差值。
        sampler.refresh();
        sampler
    }

    fn refresh(&mut self) {
        if let Some(system) = self.system.as_mut() {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[self.pid]),
                true,
                ProcessRefreshKind::nothing().with_gpu_usage(),
            );
        }
    }

    /// 当前进程的 GPU 占用率（0–100）。
    pub fn sample(&mut self) -> Option<f32> {
        self.refresh();
        self.system
            .as_ref()?
            .process(self.pid)
            .and_then(|process| process.gpu_usage())
            .map(|usage| usage.clamp(0.0, 100.0))
    }
}
