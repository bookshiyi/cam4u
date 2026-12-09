//! 平滑帧率统计。

use std::time::Instant;

/// 用指数滑动平均平滑瞬时帧率，避免 UI 数字频繁跳动。
#[derive(Debug, Default)]
pub struct FpsMeter {
    last: Option<Instant>,
    fps: f32,
}

impl FpsMeter {
    pub fn tick(&mut self) -> f32 {
        self.tick_at(Instant::now())
    }

    /// 可注入时间，便于单元测试。
    pub(crate) fn tick_at(&mut self, now: Instant) -> f32 {
        if let Some(last) = self.last {
            let delta = now.saturating_duration_since(last).as_secs_f32();
            if delta > 0.0 && delta < 2.0 {
                let instant = 1.0 / delta;
                self.fps = if self.fps == 0.0 {
                    instant
                } else {
                    self.fps * 0.85 + instant * 0.15
                };
            }
        }
        self.last = Some(now);
        self.fps
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn first_tick_has_no_rate() {
        let mut meter = FpsMeter::default();
        assert_eq!(meter.tick_at(Instant::now()), 0.0);
    }

    #[test]
    fn measures_interval_between_ticks() {
        let start = Instant::now();
        let mut meter = FpsMeter::default();
        meter.tick_at(start);
        let fps = meter.tick_at(start + Duration::from_millis(33));
        assert!((fps - 30.3).abs() < 1.0, "unexpected fps: {fps}");
    }

    #[test]
    fn ignores_long_stalls() {
        let start = Instant::now();
        let mut meter = FpsMeter::default();
        meter.tick_at(start);
        assert_eq!(meter.tick_at(start + Duration::from_secs(3)), 0.0);
    }

    #[test]
    fn smooths_toward_new_rate() {
        let start = Instant::now();
        let mut meter = FpsMeter::default();
        meter.tick_at(start);
        meter.tick_at(start + Duration::from_millis(100)); // 10 fps
        let fps = meter.tick_at(start + Duration::from_millis(120)); // 50 fps
        assert!(
            fps > 10.0 && fps < 50.0,
            "expected smoothed value, got {fps}"
        );
    }
}
