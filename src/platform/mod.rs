//! 平台/运行时观测能力：CPU、GPU、内存和 UI 帧率。

pub(crate) mod app_metrics;
mod metrics;

pub use metrics::{CameraMetrics, init};

use std::collections::VecDeque;

/// 每个指标保留的历史采样点数（1 秒一个点，即最近一分钟）。
const HISTORY_LEN: usize = 60;

/// 一个时间点的资源占用。单个相机和应用汇总栏共用。
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct MetricsPoint {
    pub fps: f32,
    pub cpu: f32,
    /// CPU 数据是否可用；目前只有 Linux 的每相机 CPU 采样，其他平台显示 `N/A`。
    pub cpu_available: bool,
    /// 相机磁贴里是进程 GPU 按帧吞吐量分摊的估算值；应用汇总栏是进程 GPU 实际值。
    pub gpu: f32,
    pub ram_bytes: u64,
    /// GPU 数据是否可用；不可用时 UI 显示 `N/A`。
    pub gpu_available: bool,
}

/// 最近一分钟的采样窗口。相机磁贴和应用汇总栏共用同一套容量规则。
#[derive(Clone, Debug)]
pub struct MetricsHistory {
    points: VecDeque<MetricsPoint>,
}

impl Default for MetricsHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsHistory {
    pub fn new() -> Self {
        Self {
            points: VecDeque::with_capacity(HISTORY_LEN),
        }
    }

    pub fn push(&mut self, point: MetricsPoint) {
        if self.points.len() >= HISTORY_LEN {
            self.points.pop_front();
        }
        self.points.push_back(point);
    }

    /// 最近一个点；还没有采样时返回默认值。
    pub fn current(&self) -> MetricsPoint {
        self.points.back().copied().unwrap_or_default()
    }

    pub fn iter(&self) -> impl Iterator<Item = &MetricsPoint> {
        self.points.iter()
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_only_the_latest_minute() {
        let mut history = MetricsHistory::new();
        for index in 0..(HISTORY_LEN + 5) {
            history.push(MetricsPoint {
                fps: index as f32,
                ..MetricsPoint::default()
            });
        }

        assert_eq!(history.len(), HISTORY_LEN);
        assert_eq!(history.current().fps, (HISTORY_LEN + 4) as f32);
        assert_eq!(history.iter().next().map(|point| point.fps), Some(5.0));
    }

    #[test]
    fn empty_history_reports_defaults() {
        let history = MetricsHistory::new();
        assert!(history.is_empty());
        assert_eq!(history.current(), MetricsPoint::default());
    }
}
