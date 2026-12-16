//! 录像状态与结果。

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// 录像状态，随采集快照同步给 UI。
///
/// 输出路径只出现在 `RecordingSummary` 和日志里：UI 只需要开始时间算 REC 时长，
/// 每帧复制 `PathBuf` 没有收益。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecordingState {
    #[default]
    Idle,
    Recording {
        started_at: Instant,
    },
    /// 录像失败；具体原因通过 [`crate::domain::error::Issue`] 通知展示。
    Error,
}

impl RecordingState {
    pub fn is_recording(&self) -> bool {
        matches!(self, Self::Recording { .. })
    }
}

/// 一次录像结束后的统计。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingSummary {
    pub path: PathBuf,
    pub frames: u64,
    pub dropped: u64,
    pub duration: Duration,
    pub bytes: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_is_not_recording() {
        assert!(!RecordingState::Idle.is_recording());
    }

    #[test]
    fn recording_tracks_start_time() {
        let state = RecordingState::Recording {
            started_at: Instant::now(),
        };
        assert!(state.is_recording());
    }

    #[test]
    fn error_is_not_recording() {
        assert!(!RecordingState::Error.is_recording());
    }
}
