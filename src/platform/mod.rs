//! 平台/运行时观测能力：CPU、GPU、内存和 UI 帧率。

pub mod app_metrics;
pub mod metrics;

/// 一个时间点的资源占用。单个相机和应用汇总栏共用。
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct MetricsPoint {
    pub fps: f32,
    pub cpu: f32,
    /// 相机磁贴里是进程 GPU 按帧吞吐量分摊的估算值；应用汇总栏是进程 GPU 实际值。
    pub gpu: f32,
    pub ram_bytes: u64,
    /// GPU 数据是否可用；不可用时 UI 显示 `N/A`。
    pub gpu_available: bool,
}
