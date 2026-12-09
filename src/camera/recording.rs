//! 录像：通过 ffmpeg 子进程写入 MKV。
//!
//! - MJPG 相机：原始 JPEG 直接 `-c:v copy`，不重编码。
//! - 其他格式：把已解码的 RGBA 交给 ffmpeg 编码为 H.264。
//!
//! 写帧通过独立线程和有界队列完成，避免 ffmpeg/磁盘反压阻塞采集线程。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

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

pub struct RecordingSummary {
    pub path: PathBuf,
    pub frames: u64,
    pub dropped: u64,
    pub duration: std::time::Duration,
    pub bytes: u64,
}

/// 一个正在运行的 ffmpeg 录像进程。
pub struct FfmpegRecorder {
    tx: Option<SyncSender<Vec<u8>>>,
    writer: Option<JoinHandle<io::Result<()>>>,
    error: Arc<Mutex<Option<String>>>,
    path: PathBuf,
    mjpeg_input: bool,
    frames: u64,
    dropped: u64,
    started_at: Instant,
    finalized: bool,
}

impl FfmpegRecorder {
    pub fn create(
        path: &Path,
        mjpeg_input: bool,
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

        if mjpeg_input {
            command.args(["-f", "mjpeg", "-framerate", &fps_arg]);
        } else {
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

        command.args(["-i", "pipe:0"]);

        if mjpeg_input {
            command.args(["-c:v", "copy"]);
        } else {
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

        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let error = Arc::new(Mutex::new(None));
        let writer_error = Arc::clone(&error);
        let writer = thread::Builder::new()
            .name("camera-record".to_string())
            .spawn(move || write_frames(stdin, child, rx, writer_error))?;

        Ok(Self {
            tx: Some(tx),
            writer: Some(writer),
            error,
            path: path.to_path_buf(),
            mjpeg_input,
            frames: 0,
            dropped: 0,
            started_at: Instant::now(),
            finalized: false,
        })
    }

    /// 写入一帧。MJPEG 输入使用 `raw`，其他格式使用 `rgba`。
    ///
    /// 写入是 `try_send`，队列满时丢帧而不是阻塞采集线程。
    pub fn push_frame(&mut self, raw: &[u8], rgba: &[u8]) -> io::Result<()> {
        if let Some(message) = self.error.lock().ok().and_then(|mut error| error.take()) {
            return Err(io::Error::other(message));
        }

        let data = if self.mjpeg_input { raw } else { rgba };
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "recording stopped",
            ));
        };

        match tx.try_send(data.to_vec()) {
            Ok(()) => self.frames += 1,
            Err(TrySendError::Full(_)) => self.dropped += 1,
            Err(TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "recording writer stopped",
                ));
            }
        }
        Ok(())
    }

    /// 关闭队列，等待写入线程和 ffmpeg 退出。
    pub fn finalize(&mut self) -> io::Result<RecordingSummary> {
        if self.finalized {
            return Ok(self.summary());
        }
        self.finalized = true;

        drop(self.tx.take());
        if let Some(writer) = self.writer.take() {
            match writer.join() {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(io::Error::other("recording writer thread panicked"));
                }
            }
        }

        if let Some(message) = self.error.lock().ok().and_then(|mut error| error.take()) {
            return Err(io::Error::other(message));
        }

        Ok(self.summary())
    }

    fn summary(&self) -> RecordingSummary {
        RecordingSummary {
            path: self.path.clone(),
            frames: self.frames,
            dropped: self.dropped,
            duration: self.started_at.elapsed(),
            bytes: fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0),
        }
    }
}

fn write_frames(
    mut stdin: ChildStdin,
    mut child: Child,
    rx: mpsc::Receiver<Vec<u8>>,
    error: Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    while let Ok(data) = rx.recv() {
        if let Err(write_error) = stdin.write_all(&data) {
            let message = format!("ffmpeg input failed: {write_error}");
            if let Ok(mut error) = error.lock() {
                *error = Some(message);
            }
            return Err(write_error);
        }
    }

    drop(stdin);
    let status = child.wait()?;
    if !status.success() {
        let message = format!("ffmpeg exited with {status}");
        if let Ok(mut error) = error.lock() {
            *error = Some(message.clone());
        }
        return Err(io::Error::other(message));
    }

    Ok(())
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
