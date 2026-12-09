//! 录像状态与结果。

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// 录像状态，随采集快照同步给 UI。
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecordingState {
    #[default]
    Idle,
    Recording {
        path: PathBuf,
        started_at: Instant,
    },
    Error(String),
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
            path: PathBuf::from("/tmp/out.mkv"),
            started_at: Instant::now(),
        };
        assert!(state.is_recording());
    }

    #[test]
    fn error_is_not_recording() {
        let state = RecordingState::Error("ffmpeg missing".to_string());
        assert!(!state.is_recording());
    }
}
