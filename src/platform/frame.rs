//! UI 帧耗时采集。
//!
//! 数据来自 GPUI 自己的 profiler 帧追踪（`gpui::profiler::FrameTimingCollector`），
//! 和 `gpui-fps` 的 HUD 同源，但这里按「最近一秒」聚合成平均值，交给左侧栏的
//! 资源面板和 FPS / CPU / GPU / RAM 一起展示。
//!
//! 每个窗口有自己的采集游标；相机预览只会有一个窗口，因此只保留第一个见到的
//! `WindowId`，其它窗口（例如检查器）的帧不会混进来。

use std::time::Duration;

use gpui_kit::WindowId;
use gpui_kit::profiler::{FrameEvent, FrameTimingCollector};

/// 最近一秒内若干次 draw 的汇总。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// 参与统计的帧数。
    pub frames: u32,
    /// 平均 `Window::draw` 耗时。
    pub avg_draw: Duration,
    /// 单帧最长 draw 耗时。
    pub max_draw: Duration,
    /// draw 各阶段的平均值，三者相加约为 `avg_draw`。
    pub avg_layout: Duration,
    pub avg_prepaint: Duration,
    pub avg_paint: Duration,
    /// 超过当前刷新率预算的帧数。
    pub late_frames: u32,
}

impl FrameStats {
    /// 平均 draw 耗时（毫秒），UI 用。
    pub fn avg_draw_ms(self) -> f32 {
        self.avg_draw.as_secs_f32() * 1000.0
    }

    pub fn max_draw_ms(self) -> f32 {
        self.max_draw.as_secs_f32() * 1000.0
    }

    pub fn avg_layout_ms(self) -> f32 {
        self.avg_layout.as_secs_f32() * 1000.0
    }

    pub fn avg_prepaint_ms(self) -> f32 {
        self.avg_prepaint.as_secs_f32() * 1000.0
    }

    pub fn avg_paint_ms(self) -> f32 {
        self.avg_paint.as_secs_f32() * 1000.0
    }
}

/// 按秒聚合 GPUI 的帧耗时。
#[derive(Default)]
pub struct FrameProfiler {
    collector: Option<FrameTimingCollector>,
    window: Option<WindowId>,
    frames: u32,
    total_draw: Duration,
    max_draw: Duration,
    total_layout: Duration,
    total_prepaint: Duration,
    total_paint: Duration,
    late: u32,
    latest: Option<FrameStats>,
}

impl FrameProfiler {
    pub fn new() -> Self {
        Self::default()
    }

    /// 每帧调用一次：把上一帧以来 GPUI 记录的 draw 事件累加到当前秒。
    ///
    /// 第一次见到某个窗口时从「现在」开始采集，避免把启动前的历史帧算进来。
    pub fn tick(&mut self, window: WindowId) {
        if self.window != Some(window) {
            self.window = Some(window);
            self.collector = Some(FrameTimingCollector::new());
            self.reset_accumulator();
        }
        let Some(collector) = self.collector.as_mut() else {
            return;
        };

        for event in collector.collect_unseen() {
            let FrameEvent::Draw(timing) = event else {
                continue;
            };
            if timing.window_id != window {
                continue;
            }

            let draw = timing.draw_duration();
            self.frames += 1;
            self.total_draw += draw;
            self.max_draw = self.max_draw.max(draw);
            self.total_layout += timing.phases.request_layout;
            self.total_prepaint += timing.phases.prepaint;
            self.total_paint += timing.phases.paint;
            if draw > timing.budget() {
                self.late += 1;
            }
        }
    }

    /// 取走当前秒的汇总并清零；这一秒没有新帧时沿用上一次结果。
    pub fn take_second(&mut self) -> Option<FrameStats> {
        if self.frames == 0 {
            return self.latest;
        }

        let count = self.frames;
        let average = |total: Duration| total / count;
        let stats = FrameStats {
            frames: count,
            avg_draw: average(self.total_draw),
            max_draw: self.max_draw,
            avg_layout: average(self.total_layout),
            avg_prepaint: average(self.total_prepaint),
            avg_paint: average(self.total_paint),
            late_frames: self.late,
        };
        self.reset_accumulator();
        self.latest = Some(stats);
        Some(stats)
    }

    fn reset_accumulator(&mut self) {
        self.frames = 0;
        self.total_draw = Duration::ZERO;
        self.max_draw = Duration::ZERO;
        self.total_layout = Duration::ZERO;
        self.total_prepaint = Duration::ZERO;
        self.total_paint = Duration::ZERO;
        self.late = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_frames_keeps_last_result() {
        let mut profiler = FrameProfiler::new();
        assert_eq!(profiler.take_second(), None);
        profiler.latest = Some(FrameStats {
            frames: 3,
            avg_draw: Duration::from_millis(4),
            ..FrameStats::default()
        });
        assert_eq!(profiler.take_second().map(|stats| stats.frames), Some(3));
    }

    #[test]
    fn averages_are_derived_from_totals() {
        let mut profiler = FrameProfiler::new();
        profiler.frames = 2;
        profiler.total_draw = Duration::from_millis(12);
        let stats = profiler.take_second().expect("frames accumulated");
        assert_eq!(stats.frames, 2);
        assert_eq!(stats.avg_draw, Duration::from_millis(6));
        // 取走之后累加器清零，下一次没有新帧时返回同一份旧结果。
        assert_eq!(profiler.take_second(), Some(stats));
    }
}
