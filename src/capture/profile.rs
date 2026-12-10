//! 预览链路的可选性能采样。
//!
//! 只有 `CAM4U_PROFILE` 为真（`1/true/yes/on`）时才输出日志，避免正常运行时刷屏。
//! 目的不是做通用 profiler，而是把「取帧 / 解码 / vision 提交 / 发布」
//! 拆开，快速判断 CPU 时间到底花在哪一段。

use std::time::{Duration, Instant};

const REPORT_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub struct PreviewProfiler {
    enabled: bool,
    label: String,
    frames: u64,
    capture_wait: Duration,
    decode: Duration,
    vision: Duration,
    publish: Duration,
    frame_total: Duration,
    started: Instant,
}

impl Default for PreviewProfiler {
    fn default() -> Self {
        Self {
            enabled: false,
            label: String::new(),
            frames: 0,
            capture_wait: Duration::ZERO,
            decode: Duration::ZERO,
            vision: Duration::ZERO,
            publish: Duration::ZERO,
            frame_total: Duration::ZERO,
            started: Instant::now(),
        }
    }
}

pub(crate) fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| parse_flag(&value))
        .unwrap_or(false)
}

fn parse_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

impl PreviewProfiler {
    pub fn from_env(label: impl Into<String>) -> Self {
        Self {
            enabled: env_flag("CAM4U_PROFILE"),
            label: label.into(),
            started: Instant::now(),
            ..Self::default()
        }
    }

    pub fn record(
        &mut self,
        capture_wait: Duration,
        decode: Duration,
        vision: Duration,
        publish: Duration,
        frame_total: Duration,
    ) {
        if !self.enabled {
            return;
        }

        self.frames += 1;
        self.capture_wait += capture_wait;
        self.decode += decode;
        self.vision += vision;
        self.publish += publish;
        self.frame_total += frame_total;

        let elapsed = self.started.elapsed();
        if elapsed < REPORT_INTERVAL || self.frames == 0 {
            return;
        }

        let frames = self.frames as f32;
        let average_ms = |duration: Duration| duration.as_secs_f64() * 1000.0 / f64::from(frames);
        log::info!(
            "preview profile [{}]: {:.1} fps | capture_wait {:.1} ms | decode {:.1} ms | vision_bridge {:.2} ms | publish {:.2} ms | frame {:.1} ms",
            self.label,
            frames / elapsed.as_secs_f32(),
            average_ms(self.capture_wait),
            average_ms(self.decode),
            average_ms(self.vision),
            average_ms(self.publish),
            average_ms(self.frame_total),
        );

        self.frames = 0;
        self.capture_wait = Duration::ZERO;
        self.decode = Duration::ZERO;
        self.vision = Duration::ZERO;
        self.publish = Duration::ZERO;
        self.frame_total = Duration::ZERO;
        self.started = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_truthy_and_falsy_flags() {
        for value in ["1", "true", "TRUE", "yes", "on"] {
            assert!(parse_flag(value), "{value} should be true");
        }
        for value in ["0", "false", "no", "off", ""] {
            assert!(!parse_flag(value), "{value} should be false");
        }
    }
}
