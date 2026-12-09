//! 整个应用的运行时资源占用。
//!
//! - **FPS**：统计 `Cam4uApp::render` 的调用频率，表示应用实际的重绘帧率
//!   （gpui-fps 的 HUD 会给出更细的帧时间和 present 帧率）。
//! - **CPU / GPU / RAM**：用 [`sysinfo`] 读取当前进程的数据。CPU 是单核百分比，
//!   多线程应用可能超过 100%；RAM 是进程 RSS。
//!
//! GPU 在 Linux 下来自 DRM fdinfo，Windows 下来自 GPU Engine 性能计数器；
//! 驱动不提供时返回 `None`。

use std::time::Instant;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// 整个应用的一次采样。
#[derive(Clone, Copy, Default)]
pub struct AppSample {
    pub fps: f32,
    pub cpu: f32,
    pub gpu: f32,
    pub gpu_available: bool,
    pub memory_bytes: u64,
}

/// 整个应用的资源采样器。
pub struct AppMetrics {
    system: Option<System>,
    pid: Pid,
    frames: u64,
    last_frames: u64,
    last_sample: Instant,
}

impl AppMetrics {
    pub fn new() -> Self {
        let pid = Pid::from_u32(std::process::id());
        let mut metrics = Self {
            system: System::new().ok(),
            pid,
            frames: 0,
            last_frames: 0,
            last_sample: Instant::now(),
        };
        // 先刷新一次建立 CPU/GPU 的基线。
        metrics.refresh();
        metrics
    }

    /// 每帧渲染时调用，用于计算应用 FPS。
    pub fn record_frame(&mut self) {
        self.frames = self.frames.wrapping_add(1);
    }

    fn refresh(&mut self) {
        if let Some(system) = self.system.as_mut() {
            system.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[self.pid]),
                true,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_gpu_usage(),
            );
        }
    }

    /// 采样一次，建议每秒调用。
    pub fn sample(&mut self) -> AppSample {
        self.refresh();

        let now = Instant::now();
        let elapsed = now
            .duration_since(self.last_sample)
            .as_secs_f32()
            .max(0.001);
        let frames = self.frames.saturating_sub(self.last_frames);
        self.last_frames = self.frames;
        self.last_sample = now;

        let process = self.system.as_ref().and_then(|s| s.process(self.pid));
        let cpu = process.map(|p| p.cpu_usage()).unwrap_or(0.0);
        let memory_bytes = process.map(|p| p.memory()).unwrap_or(0);
        let gpu = process.and_then(|p| p.gpu_usage());

        AppSample {
            fps: frames as f32 / elapsed,
            cpu,
            gpu: gpu.map(|usage| usage.clamp(0.0, 100.0)).unwrap_or(0.0),
            gpu_available: gpu.is_some(),
            memory_bytes,
        }
    }
}

impl Default for AppMetrics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn samples_frames_and_process_memory() {
        let mut metrics = AppMetrics::new();
        for _ in 0..10 {
            metrics.record_frame();
        }

        std::thread::sleep(Duration::from_millis(200));
        let sample = metrics.sample();

        assert!(sample.fps > 0.0);
        assert!(sample.memory_bytes > 0);
    }
}
