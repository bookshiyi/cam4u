//! 录像：通过 ffmpeg 子进程写入 MKV。
//!
//! - MJPG 相机：原始 JPEG 直接 `-c:v copy`，不重编码。
//! - YUYV 相机：把已解码的 RGBA 交给 ffmpeg 编码为 H.264。
//!
//! 这样不需要自己实现 AVI/MP4 封装。运行时需要系统安装 `ffmpeg`。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::Instant;

use super::PixelFormat;

/// 录像状态，随采集快照同步给 UI。
#[derive(Clone, Debug, Default)]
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

/// UI → 采集线程的录像控制命令。
pub(crate) enum RecordingCommand {
    Start(PathBuf),
    Stop,
}

pub struct RecordingSummary {
    pub path: PathBuf,
    pub frames: u64,
    pub duration: std::time::Duration,
    pub bytes: u64,
}

/// 一个正在运行的 ffmpeg 录像进程。
pub struct FfmpegRecorder {
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    path: PathBuf,
    format: PixelFormat,
    frames: u64,
    started_at: Instant,
    finalized: bool,
}

impl FfmpegRecorder {
    pub fn create(
        path: &Path,
        format: PixelFormat,
        width: u32,
        height: u32,
        fps: f32,
    ) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            30.0
        };
        let fps_arg = format!("{fps:.3}");
        let size_arg = format!("{width}x{height}");

        let mut command = Command::new("ffmpeg");
        command.args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-use_wallclock_as_timestamps",
            "1",
            "-fflags",
            "+genpts",
        ]);

        match format {
            PixelFormat::Mjpeg => {
                command.args(["-f", "mjpeg", "-framerate", &fps_arg]);
            }
            PixelFormat::Yuyv => {
                command.args([
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgba",
                    "-s",
                    &size_arg,
                    "-framerate",
                    &fps_arg,
                ]);
            }
        }

        command.args(["-i", "pipe:0"]);

        match format {
            PixelFormat::Mjpeg => {
                command.args(["-c:v", "copy"]);
            }
            PixelFormat::Yuyv => {
                command.args([
                    "-fps_mode",
                    "vfr",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-pix_fmt",
                    "yuv420p",
                ]);
            }
        }

        command
            .args(["-f", "matroska"])
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("ffmpeg stdin is unavailable"))?;

        Ok(Self {
            child: Some(child),
            stdin: Some(stdin),
            path: path.to_path_buf(),
            format,
            frames: 0,
            started_at: Instant::now(),
            finalized: false,
        })
    }

    /// 写入一帧。MJPG 使用 `raw`，YUYV 使用 `rgba`。
    pub fn push_frame(&mut self, raw: &[u8], rgba: &[u8]) -> io::Result<()> {
        let data = match self.format {
            PixelFormat::Mjpeg => raw,
            PixelFormat::Yuyv => rgba,
        };

        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "recording stopped"))?;
        stdin.write_all(data)?;
        self.frames += 1;
        Ok(())
    }

    /// 关闭 stdin，等待 ffmpeg 写完后返回摘要。
    pub fn finalize(&mut self) -> io::Result<RecordingSummary> {
        if self.finalized {
            return Ok(self.summary());
        }
        self.finalized = true;

        drop(self.stdin.take());
        if let Some(mut child) = self.child.take() {
            let status = child.wait()?;
            if !status.success() {
                return Err(io::Error::other(format!("ffmpeg exited with {status}")));
            }
        }

        Ok(self.summary())
    }

    fn summary(&self) -> RecordingSummary {
        RecordingSummary {
            path: self.path.clone(),
            frames: self.frames,
            duration: self.started_at.elapsed(),
            bytes: fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0),
        }
    }
}

impl Drop for FfmpegRecorder {
    fn drop(&mut self) {
        if let Err(error) = self.finalize() {
            log::error!(
                "failed to finalize recording {}: {error}",
                self.path.display()
            );
        }
    }
}
