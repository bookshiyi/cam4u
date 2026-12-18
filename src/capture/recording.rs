//! 录像：通过 ffmpeg 子进程写入 MKV。
//!
//! - MJPG 相机：原始 JPEG 直接 `-c:v copy`，不重编码。
//! - 其他格式：把已解码的 BGRA 交给 ffmpeg 编码为 H.264。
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

use crate::domain::recording::RecordingSummary;

/// 保证 ffmpeg 子进程在 create 失败、写线程 panic 或提前返回时也被回收。
struct ChildProcess(Option<Child>);

impl ChildProcess {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn stdin(&mut self) -> io::Result<ChildStdin> {
        self.0
            .as_mut()
            .and_then(|child| child.stdin.take())
            .ok_or_else(|| io::Error::other("ffmpeg stdin is unavailable"))
    }

    fn wait(&mut self) -> io::Result<std::process::ExitStatus> {
        let child = self
            .0
            .as_mut()
            .ok_or_else(|| io::Error::other("ffmpeg process is unavailable"))?;
        let status = child.wait()?;
        self.0 = None;
        Ok(status)
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// 一个正在运行的 ffmpeg 录像进程。
pub struct FfmpegRecorder {
    tx: Option<SyncSender<Vec<u8>>>,
    writer: Option<JoinHandle<io::Result<()>>>,
    error: Arc<Mutex<Option<String>>>,
    /// 写入线程回收的空闲缓冲；`push_frame` 优先复用，避免每帧重新分配。
    /// 最多保留 2 个，避免长时间录像囤积过多整帧内存。
    free_tx: mpsc::SyncSender<Vec<u8>>,
    free_rx: mpsc::Receiver<Vec<u8>>,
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
        // 先解析 ffmpeg 再建目录：找不到时不去创建空的输出目录。
        let bin = super::ffmpeg::resolve()
            .map_err(|error| io::Error::new(io::ErrorKind::NotFound, error.to_string()))?;

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let args = FfmpegArgs::new(mjpeg_input, width, height, fps);
        let mut command = Command::new(bin);
        command
            .args(args.as_slice())
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        let mut child = ChildProcess::new(command.spawn()?);
        let stdin = child.stdin()?;

        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let (free_tx, free_rx) = mpsc::sync_channel::<Vec<u8>>(2);
        let error = Arc::new(Mutex::new(None));
        let writer_error = Arc::clone(&error);
        let writer_free = free_tx.clone();
        let writer = thread::Builder::new()
            .name("camera-record".to_string())
            .spawn(move || write_frames(stdin, child, rx, writer_free, writer_error))?;

        Ok(Self {
            tx: Some(tx),
            writer: Some(writer),
            error,
            free_tx,
            free_rx,
            path: path.to_path_buf(),
            mjpeg_input,
            frames: 0,
            dropped: 0,
            started_at: Instant::now(),
            finalized: false,
        })
    }

    /// 写入一帧。MJPEG 输入使用 `raw`，其他格式使用 `bgra`。
    ///
    /// 写入是 `try_send`，队列满时丢帧而不是阻塞采集线程。
    pub fn push_frame(&mut self, raw: &[u8], bgra: &[u8]) -> io::Result<()> {
        if let Some(message) = self.error.lock().ok().and_then(|mut error| error.take()) {
            return Err(io::Error::other(message));
        }

        let data = if self.mjpeg_input { raw } else { bgra };
        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "recording stopped",
            ));
        };

        // 复用写入线程归还的缓冲；没有空闲缓冲时才新建。
        let mut buffer = self.free_rx.try_recv().unwrap_or_default();
        buffer.clear();
        buffer.extend_from_slice(data);

        match tx.try_send(buffer) {
            Ok(()) => self.frames += 1,
            Err(TrySendError::Full(buffer)) => {
                self.dropped += 1;
                self.recycle(buffer);
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "recording writer stopped",
                ));
            }
        }
        Ok(())
    }

    fn recycle(&self, buffer: Vec<u8>) {
        // 池已满或接收端已销毁时直接丢弃缓冲。
        let _ = self.free_tx.try_send(buffer);
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 丢弃一段没有写入任何帧的录像，不等 ffmpeg 正常收尾。
    ///
    /// ffmpeg 在收不到任何帧时会以 "Output file does not contain any stream"
    /// 失败；与其把这条内部错误展示给用户，不如明确告知「这次录像没有内容」
    /// 并清掉可能残留的空文件。ffmpeg 自身的 stderr 仍会出现在进程日志里。
    pub fn discard(mut self) {
        self.finalized = true;
        drop(self.tx.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let _ = fs::remove_file(&self.path);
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
    mut child: ChildProcess,
    rx: mpsc::Receiver<Vec<u8>>,
    free: mpsc::SyncSender<Vec<u8>>,
    error: Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    while let Ok(data) = rx.recv() {
        if let Err(write_error) = stdin.write_all(&data) {
            let message = format!("ffmpeg input failed: {write_error}");
            if let Ok(mut error) = error.lock() {
                *error = Some(message);
            }
            // ffmpeg 可能已经退出，也可能还在等待输入；统一回收子进程，
            // 避免留下僵尸进程或让写线程卡住。
            child.kill_and_wait();
            return Err(write_error);
        }
        // 写完后把缓冲还给采集线程；池已满或接收端销毁时直接丢弃。
        let _ = free.try_send(data);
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

/// ffmpeg 输入/编码参数。
///
/// 单独抽出来是为了能在不启动 ffmpeg 的情况下做单元测试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FfmpegArgs {
    args: Vec<String>,
}

impl FfmpegArgs {
    pub(crate) fn new(mjpeg_input: bool, width: u32, height: u32, fps: f32) -> Self {
        let fps = if fps.is_finite() && fps > 0.0 {
            fps
        } else {
            30.0
        };
        let fps_arg = format!("{fps:.3}");
        let size_arg = format!("{width}x{height}");

        let mut args: Vec<String> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-use_wallclock_as_timestamps",
            "1",
            "-fflags",
            "+genpts",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        if mjpeg_input {
            args.extend(["-f", "mjpeg", "-framerate", &fps_arg].map(str::to_string));
        } else {
            args.extend(
                [
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "bgra",
                    "-s",
                    &size_arg,
                    "-framerate",
                    &fps_arg,
                ]
                .map(str::to_string),
            );
        }

        args.extend(["-i", "pipe:0"].map(str::to_string));

        if mjpeg_input {
            args.extend(["-c:v", "copy"].map(str::to_string));
        } else {
            args.extend(
                [
                    "-fps_mode",
                    "vfr",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-pix_fmt",
                    "yuv420p",
                ]
                .map(str::to_string),
            );
        }

        // 输出容器固定为 matroska；具体文件路径由调用方追加。
        args.extend(["-f", "matroska"].map(str::to_string));

        Self { args }
    }

    pub(crate) fn as_slice(&self) -> &[String] {
        &self.args
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mjpeg_is_copied_without_reencoding() {
        let args = FfmpegArgs::new(true, 1280, 720, 30.0);
        let args = args.as_slice().join(" ");
        assert!(args.contains("-f mjpeg"));
        assert!(args.contains("-c:v copy"));
        assert!(!args.contains("rawvideo"));
        assert!(!args.contains("libx264"));
    }

    #[test]
    fn raw_frames_are_encoded_as_h264() {
        let args = FfmpegArgs::new(false, 640, 480, 15.0);
        let args = args.as_slice().join(" ");
        assert!(args.contains("-f rawvideo"));
        assert!(args.contains("-pix_fmt bgra"));
        assert!(args.contains("-s 640x480"));
        assert!(args.contains("-framerate 15.000"));
        assert!(args.contains("-c:v libx264"));
        assert!(!args.contains("copy"));
    }

    #[test]
    fn invalid_fps_falls_back_to_thirty() {
        let args = FfmpegArgs::new(false, 640, 480, f32::NAN);
        assert!(args.as_slice().join(" ").contains("-framerate 30.000"));
    }

    #[test]
    fn output_container_is_appended_before_path() {
        let args = FfmpegArgs::new(true, 640, 480, 30.0);
        assert_eq!(args.as_slice().last().map(String::as_str), Some("matroska"));
    }
}
