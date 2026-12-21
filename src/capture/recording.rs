//! 录像：通过 ffmpeg 子进程写入 MKV。
//!
//! - MJPG 相机：原始 JPEG 直接 `-c:v copy`，不重编码（创建录像时仍会校验
//!   `CAM4U_FFMPEG_ENCODER`，非法值同样报错，但合法值不会生成编码参数）。
//! - 其他格式：把已解码的 BGRA 交给 ffmpeg 编码为 H.264（默认 libx264，
//!   也可用 `CAM4U_FFMPEG_ENCODER` 显式选择硬件编码器；不做自动探测或运行时回退）。
//!
//! 写帧通过独立线程和有界队列完成，避免 ffmpeg/磁盘反压阻塞采集线程。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::domain::recording::RecordingSummary;

/// 收尾时等待 ffmpeg 退出的上限；超时后强杀子进程，避免采集/回收线程永久挂起。
const FINALIZE_TIMEOUT: Duration = Duration::from_secs(5);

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

    fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        let child = self
            .0
            .as_mut()
            .ok_or_else(|| io::Error::other("ffmpeg process is unavailable"))?;
        let status = child.try_wait()?;
        if status.is_some() {
            self.0 = None;
        }
        Ok(status)
    }

    fn wait_with_timeout(&mut self, timeout: Duration) -> io::Result<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => {}
                Err(error) => {
                    self.kill_and_wait();
                    return Err(error);
                }
            }
            if Instant::now() >= deadline {
                self.kill_and_wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("ffmpeg did not exit within {}s", timeout.as_secs()),
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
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

/// 录像队列里的待写帧。
///
/// 非 MJPEG 直接共享已解码帧的 `Arc<Vec<u8>>`，采集线程不做像素拷贝；
/// MJPEG 需要按 EOI 截断，复制进可回收的 `Vec` 缓冲（只复制有效 payload）。
enum RecordingFrame {
    Shared(Arc<Vec<u8>>),
    Owned(Vec<u8>),
}

impl RecordingFrame {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Shared(pixels) => pixels.as_slice(),
            Self::Owned(buffer) => buffer.as_slice(),
        }
    }
}

/// 录像队列的成功入队/丢帧计数。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct QueueCounters {
    frames: u64,
    dropped: u64,
}

/// 一个正在运行的 ffmpeg 录像进程。
pub struct FfmpegRecorder {
    tx: Option<SyncSender<RecordingFrame>>,
    writer: Option<JoinHandle<io::Result<()>>>,
    /// 子进程由 recorder 持有，收尾才能在超时后强制终止；写线程只持有 stdin。
    child: Option<ChildProcess>,
    error: Arc<Mutex<Option<String>>>,
    /// 写入线程回收的空闲缓冲；只用于需要复制/截断的 MJPEG payload。
    /// 最多保留 2 个，避免长时间录像囤积过多整帧内存。
    free_tx: mpsc::SyncSender<Vec<u8>>,
    free_rx: mpsc::Receiver<Vec<u8>>,
    path: PathBuf,
    mjpeg_input: bool,
    counters: QueueCounters,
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

        // 无论是否 MJPEG 都先校验编码器环境变量；非法值在开始录像时统一报错。
        let encoder = recording_encoder(mjpeg_input, super::ffmpeg::selected_encoder())
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        if !mjpeg_input {
            super::ffmpeg::log_selected_encoder(encoder);
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let args = FfmpegArgs::new(mjpeg_input, width, height, fps, encoder);
        let mut command = Command::new(bin);
        command
            .args(args.as_slice())
            .arg(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        let mut child = ChildProcess::new(command.spawn()?);
        let stdin = match child.stdin() {
            Ok(stdin) => stdin,
            Err(error) => {
                child.kill_and_wait();
                let _ = fs::remove_file(path);
                return Err(error);
            }
        };

        let (tx, rx) = mpsc::sync_channel::<RecordingFrame>(4);
        let (free_tx, free_rx) = mpsc::sync_channel::<Vec<u8>>(2);
        let error = Arc::new(Mutex::new(None));
        let writer_error = Arc::clone(&error);
        let writer_free = free_tx.clone();
        let writer = match thread::Builder::new()
            .name("camera-record".to_string())
            .spawn(move || write_frames(stdin, rx, writer_free, writer_error))
        {
            Ok(writer) => writer,
            Err(error) => {
                child.kill_and_wait();
                let _ = fs::remove_file(path);
                return Err(error);
            }
        };

        Ok(Self {
            tx: Some(tx),
            writer: Some(writer),
            child: Some(child),
            error,
            free_tx,
            free_rx,
            path: path.to_path_buf(),
            mjpeg_input,
            counters: QueueCounters::default(),
            started_at: Instant::now(),
            finalized: false,
        })
    }

    /// 写入一帧。MJPEG 输入使用 `raw`，其他格式零拷贝共享 `pixels`。
    ///
    /// 写入是 `try_send`，队列满时丢帧而不是阻塞采集线程。
    pub fn push_frame(&mut self, raw: &[u8], pixels: Arc<Vec<u8>>) -> io::Result<()> {
        if let Some(message) = self
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(io::Error::other(message));
        }

        let Some(tx) = self.tx.as_ref() else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "recording stopped",
            ));
        };

        enqueue_frame(
            tx,
            self.mjpeg_input,
            raw,
            pixels,
            &self.free_rx,
            &self.free_tx,
            &mut self.counters,
        )
    }

    pub fn frames(&self) -> u64 {
        self.counters.frames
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
        if let Err(error) = self.stop_process() {
            log::debug!(
                "failed to stop empty recording {}: {error}",
                self.path.display()
            );
        }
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
        // 先有界等待子进程退出（超时强杀会让阻塞中的 stdin 写入立即失败），
        // 再 join 写线程，保证整个收尾过程不会无限挂起。
        let child_result = self.stop_process();
        let writer_result = match self.writer.take() {
            Some(writer) => match writer.join() {
                Ok(result) => result,
                Err(_) => Err(io::Error::other("recording writer thread panicked")),
            },
            None => Ok(()),
        };

        if let Some(message) = self
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(io::Error::other(message));
        }
        child_result?;
        writer_result?;
        Ok(self.summary())
    }

    fn stop_process(&mut self) -> io::Result<()> {
        let result = match self.child.as_mut() {
            Some(child) => child.wait_with_timeout(FINALIZE_TIMEOUT),
            None => return Ok(()),
        };
        self.child = None;
        let status = result?;
        if !status.success() {
            return Err(io::Error::other(format!("ffmpeg exited with {status}")));
        }
        Ok(())
    }

    fn summary(&self) -> RecordingSummary {
        RecordingSummary {
            path: self.path.clone(),
            frames: self.counters.frames,
            dropped: self.counters.dropped,
            duration: self.started_at.elapsed(),
            bytes: fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0),
        }
    }
}

fn write_frames(
    mut stdin: ChildStdin,
    rx: mpsc::Receiver<RecordingFrame>,
    free: mpsc::SyncSender<Vec<u8>>,
    error: Arc<Mutex<Option<String>>>,
) -> io::Result<()> {
    while let Ok(payload) = rx.recv() {
        if let Err(write_error) = write_payload(&mut stdin, payload, &free) {
            let message = format!("ffmpeg input failed: {write_error}");
            *error.lock().unwrap_or_else(PoisonError::into_inner) = Some(message);
            return Err(write_error);
        }
    }

    drop(stdin);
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

/// 校验编码器环境变量并决定实际使用的编码器。
///
/// 即使 `mjpeg_input` 为真也会先传播 `selected` 的错误，保证非法配置在
/// MJPEG 录像上同样报错；合法时 MJPEG 固定返回 `Libx264` 占位，参数构建
/// 仍只输出 `-c:v copy`。
fn recording_encoder(
    mjpeg_input: bool,
    selected: Result<super::ffmpeg::H264Encoder, String>,
) -> Result<super::ffmpeg::H264Encoder, String> {
    let selected = selected?;
    Ok(if mjpeg_input {
        super::ffmpeg::H264Encoder::Libx264
    } else {
        selected
    })
}

/// 把采集帧放进录像队列的形式：
/// - MJPEG 复用写入线程归还的缓冲并只复制有效 payload；
/// - 非 MJPEG 直接共享已解码帧的 `Arc`，不做像素拷贝。
fn prepare_frame(
    mjpeg_input: bool,
    raw: &[u8],
    pixels: Arc<Vec<u8>>,
    free_rx: &mpsc::Receiver<Vec<u8>>,
) -> RecordingFrame {
    if mjpeg_input {
        let mut buffer = free_rx.try_recv().unwrap_or_default();
        buffer.clear();
        buffer.extend_from_slice(raw);
        RecordingFrame::Owned(buffer)
    } else {
        RecordingFrame::Shared(pixels)
    }
}

/// 把一帧放入有界队列；队列满时累计丢帧并回收 MJPEG 的复制缓冲。
fn enqueue_frame(
    tx: &SyncSender<RecordingFrame>,
    mjpeg_input: bool,
    raw: &[u8],
    pixels: Arc<Vec<u8>>,
    free_rx: &mpsc::Receiver<Vec<u8>>,
    free_tx: &SyncSender<Vec<u8>>,
    counters: &mut QueueCounters,
) -> io::Result<()> {
    let payload = prepare_frame(mjpeg_input, raw, pixels, free_rx);
    match tx.try_send(payload) {
        Ok(()) => counters.frames += 1,
        Err(TrySendError::Full(payload)) => {
            counters.dropped += 1;
            recycle_payload(payload, free_tx);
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

/// 把需要复制的 MJPEG 缓冲还给采集线程；共享帧靠 `Arc` 自动释放。
fn recycle_payload(payload: RecordingFrame, free: &SyncSender<Vec<u8>>) {
    // 池已满或接收端已销毁时直接丢弃缓冲。
    if let RecordingFrame::Owned(buffer) = payload {
        let _ = free.try_send(buffer);
    }
}

/// 写入一帧，成功后立即回收可复用的 MJPEG 缓冲。
fn write_payload(
    writer: &mut impl Write,
    payload: RecordingFrame,
    free: &SyncSender<Vec<u8>>,
) -> io::Result<()> {
    writer.write_all(payload.bytes())?;
    recycle_payload(payload, free);
    Ok(())
}

impl FfmpegArgs {
    /// `mjpeg_input` 为真时固定 `-c:v copy`，此时 `encoder` 不产生任何参数。
    pub(crate) fn new(
        mjpeg_input: bool,
        width: u32,
        height: u32,
        fps: f32,
        encoder: super::ffmpeg::H264Encoder,
    ) -> Self {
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

        if !mjpeg_input && let Some(device) = encoder.vaapi_device() {
            args.extend(["-vaapi_device", device].map(str::to_string));
        }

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
            args.extend(["-fps_mode", "vfr"].map(str::to_string));
            args.extend(encoder.output_args().iter().map(|arg| (*arg).to_string()));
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
    use crate::capture::ffmpeg::H264Encoder;

    #[test]
    fn mjpeg_is_copied_without_reencoding() {
        let args = FfmpegArgs::new(true, 1280, 720, 30.0, H264Encoder::Libx264);
        let args = args.as_slice().join(" ");
        assert!(args.contains("-f mjpeg"));
        assert!(args.contains("-c:v copy"));
        assert!(!args.contains("rawvideo"));
        assert!(!args.contains("libx264"));
        assert!(args.contains("-f matroska"));
    }

    #[test]
    fn raw_frames_are_encoded_as_h264() {
        let args = FfmpegArgs::new(false, 640, 480, 15.0, H264Encoder::Libx264);
        let args = args.as_slice().join(" ");
        assert!(args.contains("-f rawvideo"));
        assert!(args.contains("-pix_fmt bgra"));
        assert!(args.contains("-s 640x480"));
        assert!(args.contains("-framerate 15.000"));
        assert!(args.contains("-c:v libx264"));
        assert!(args.contains("-preset veryfast"));
        assert!(args.contains("-pix_fmt yuv420p"));
        assert!(!args.contains("copy"));
    }

    #[test]
    fn invalid_fps_falls_back_to_thirty() {
        let args = FfmpegArgs::new(false, 640, 480, f32::NAN, H264Encoder::Libx264);
        assert!(args.as_slice().join(" ").contains("-framerate 30.000"));
    }

    #[test]
    fn output_container_is_appended_before_path() {
        let args = FfmpegArgs::new(true, 640, 480, 30.0, H264Encoder::Libx264);
        assert_eq!(args.as_slice().last().map(String::as_str), Some("matroska"));
    }

    #[cfg(unix)]
    #[test]
    fn stuck_process_wait_times_out_and_is_killed() {
        let child = Command::new("sh")
            .args(["-c", "exec sleep 5"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        let mut child = ChildProcess::new(child);
        let error = child
            .wait_with_timeout(Duration::from_millis(100))
            .expect_err("a stuck process must time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            child.0.is_none(),
            "timed-out child must be killed and reaped"
        );
    }

    #[cfg(unix)]
    #[test]
    fn waiting_for_an_already_reaped_process_is_an_error_not_a_timeout() {
        let child = Command::new("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn true");
        let mut child = ChildProcess::new(child);
        assert!(child.wait_with_timeout(Duration::from_secs(2)).is_ok());
        let error = child
            .wait_with_timeout(Duration::from_millis(50))
            .expect_err("a reaped process is unavailable");
        assert_ne!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn mjpeg_copy_stays_unchanged_with_encoder_choice() {
        for encoder in [
            H264Encoder::Libx264,
            H264Encoder::Nvenc,
            H264Encoder::Qsv,
            H264Encoder::Vaapi,
            H264Encoder::VideoToolbox,
            H264Encoder::MediaFoundation,
        ] {
            let args = FfmpegArgs::new(true, 1280, 720, 30.0, encoder);
            let args = args.as_slice().join(" ");
            assert!(args.contains("-f mjpeg"), "{encoder:?}: {args}");
            assert!(args.contains("-c:v copy"), "{encoder:?}: {args}");
            assert!(args.contains("-f matroska"), "{encoder:?}: {args}");
            assert!(!args.contains(encoder.codec_name()), "{encoder:?}: {args}");
            assert!(!args.contains("-vf "), "{encoder:?}: {args}");
            assert!(!args.contains("-vaapi_device"), "{encoder:?}: {args}");
        }
    }

    #[test]
    fn each_hardware_encoder_uses_its_codec_and_pixel_format() {
        for (encoder, codec, pixel_format) in [
            (H264Encoder::Nvenc, "h264_nvenc", "yuv420p"),
            (H264Encoder::Qsv, "h264_qsv", "nv12"),
            (H264Encoder::VideoToolbox, "h264_videotoolbox", "yuv420p"),
            (H264Encoder::MediaFoundation, "h264_mf", "nv12"),
        ] {
            let args = FfmpegArgs::new(false, 640, 480, 30.0, encoder);
            let joined = args.as_slice().join(" ");
            assert!(joined.contains("-f rawvideo"), "{encoder:?}: {joined}");
            assert!(joined.contains("-pix_fmt bgra"), "{encoder:?}: {joined}");
            assert!(joined.contains("-fps_mode vfr"), "{encoder:?}: {joined}");
            assert!(
                joined.contains(&format!("-c:v {codec}")),
                "{encoder:?}: {joined}"
            );
            assert!(
                joined.contains(&format!("-pix_fmt {pixel_format}")),
                "{encoder:?}: {joined}"
            );
            assert!(joined.contains("-f matroska"), "{encoder:?}: {joined}");
            assert!(!joined.contains("libx264"), "{encoder:?}: {joined}");
            assert!(!joined.contains("-vaapi_device"), "{encoder:?}: {joined}");
        }
    }

    #[test]
    fn vaapi_args_add_device_before_input_and_hwupload_filter() {
        let args = FfmpegArgs::new(false, 640, 480, 30.0, H264Encoder::Vaapi);
        let joined = args.as_slice().join(" ");
        let device = joined
            .find("-vaapi_device /dev/dri/renderD128")
            .expect("VAAPI device argument");
        let input = joined.find("-i pipe:0").expect("ffmpeg input");
        assert!(device < input, "device must precede input: {joined}");
        assert!(joined.contains("-vf format=nv12,hwupload"), "{joined}");
        assert!(joined.contains("-c:v h264_vaapi"), "{joined}");
        assert!(joined.contains("-f matroska"), "{joined}");
        assert!(!joined.contains("libx264"), "{joined}");
    }

    #[test]
    fn recording_encoder_validates_env_even_for_mjpeg() {
        assert_eq!(
            recording_encoder(true, Ok(H264Encoder::Nvenc)),
            Ok(H264Encoder::Libx264),
            "valid hardware encoder is ignored for MJPEG args"
        );
        assert_eq!(
            recording_encoder(false, Ok(H264Encoder::Nvenc)),
            Ok(H264Encoder::Nvenc)
        );
        let error = recording_encoder(true, Err("unknown encoder".to_string()))
            .expect_err("MJPEG recordings must still reject invalid encoder env values");
        assert_eq!(error, "unknown encoder");
    }

    #[test]
    fn shared_frames_keep_the_same_arc_through_the_queue() {
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let (tx, rx) = mpsc::sync_channel(1);
        let pixels = Arc::new(vec![1_u8, 2, 3, 4]);
        let mut counters = QueueCounters::default();

        enqueue_frame(
            &tx,
            false,
            &[],
            Arc::clone(&pixels),
            &free_rx,
            &free_tx,
            &mut counters,
        )
        .expect("queue accepts frame");
        assert_eq!(
            counters,
            QueueCounters {
                frames: 1,
                dropped: 0
            }
        );

        let queued = rx.try_recv().expect("frame queued");
        match &queued {
            RecordingFrame::Shared(shared) => {
                assert!(Arc::ptr_eq(shared, &pixels));
                assert_eq!(Arc::strong_count(&pixels), 2);
            }
            RecordingFrame::Owned(_) => panic!("non-MJPEG frame must share pixels"),
        }
        assert_eq!(queued.bytes(), &[1, 2, 3, 4]);
        assert!(
            free_rx.try_recv().is_err(),
            "shared frames must stay out of the MJPEG free pool"
        );
    }

    #[test]
    fn mjpeg_frames_copy_truncated_payload_into_recycled_buffer() {
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut reusable = Vec::with_capacity(1024);
        reusable.extend_from_slice(&[0xEE; 512]);
        let buffer_ptr = reusable.as_ptr();
        let buffer_capacity = reusable.capacity();
        free_tx.try_send(reusable).expect("reusable buffer queued");

        let shared = Arc::new(vec![9_u8; 4]);
        let raw = [0xFF_u8, 0xD8, 0x01, 0x02, 0xFF, 0xD9];
        let mut counters = QueueCounters::default();
        enqueue_frame(
            &tx,
            true,
            &raw,
            Arc::clone(&shared),
            &free_rx,
            &free_tx,
            &mut counters,
        )
        .expect("MJPEG frame queued");
        assert_eq!(
            counters,
            QueueCounters {
                frames: 1,
                dropped: 0
            }
        );

        let queued = rx.try_recv().expect("frame queued");
        match &queued {
            RecordingFrame::Owned(buffer) => {
                assert_eq!(
                    buffer.as_ptr(),
                    buffer_ptr,
                    "reused buffer must be recycled"
                );
                assert_eq!(buffer.capacity(), buffer_capacity);
                assert_eq!(
                    buffer.len(),
                    raw.len(),
                    "stale suffix from the recycled buffer must be cleared"
                );
            }
            RecordingFrame::Shared(_) => panic!("MJPEG frame must own a copy"),
        }
        assert_eq!(queued.bytes(), raw);
        assert_eq!(Arc::strong_count(&shared), 1);
        assert!(free_rx.try_recv().is_err());
    }

    #[test]
    fn queue_full_increments_dropped_and_recycles_owned_buffer() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(RecordingFrame::Owned(vec![0xAA]))
            .expect("queue prefill");
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let mut reusable = Vec::with_capacity(256);
        reusable.extend_from_slice(&[0xEE; 128]);
        let buffer_ptr = reusable.as_ptr();
        let buffer_capacity = reusable.capacity();
        free_tx.try_send(reusable).expect("reusable buffer queued");

        let shared = Arc::new(vec![9_u8; 4]);
        let mut counters = QueueCounters::default();
        enqueue_frame(
            &tx,
            true,
            &[0xFF, 0xD8, 0xFF, 0xD9],
            Arc::clone(&shared),
            &free_rx,
            &free_tx,
            &mut counters,
        )
        .expect("queue full drops instead of erroring");

        assert_eq!(
            counters,
            QueueCounters {
                frames: 0,
                dropped: 1
            }
        );
        assert_eq!(Arc::strong_count(&shared), 1);
        let recycled = free_rx
            .try_recv()
            .expect("queue-full must recycle the owned buffer");
        assert_eq!(recycled.as_ptr(), buffer_ptr);
        assert_eq!(recycled.capacity(), buffer_capacity);
        assert_eq!(recycled.as_slice(), &[0xFF, 0xD8, 0xFF, 0xD9]);
        assert_eq!(
            rx.try_recv().expect("prefilled frame remains").bytes(),
            &[0xAA]
        );
    }

    #[test]
    fn queue_full_drops_shared_frame_without_recycling_into_mjpeg_free_pool() {
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(RecordingFrame::Owned(vec![0xAA]))
            .expect("queue prefill");
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let pixels = Arc::new(vec![1_u8, 2, 3, 4]);
        let mut counters = QueueCounters::default();

        enqueue_frame(
            &tx,
            false,
            &[],
            Arc::clone(&pixels),
            &free_rx,
            &free_tx,
            &mut counters,
        )
        .expect("queue full drops instead of erroring");

        assert_eq!(
            counters,
            QueueCounters {
                frames: 0,
                dropped: 1
            }
        );
        assert_eq!(Arc::strong_count(&pixels), 1);
        assert!(
            free_rx.try_recv().is_err(),
            "dropped shared frames must not enter the MJPEG free pool"
        );
        let _ = rx;
    }

    #[test]
    fn written_owned_payload_returns_buffer_to_free_pool() {
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let mut buffer = Vec::with_capacity(64);
        buffer.extend_from_slice(&[1, 2, 3, 4]);
        let buffer_ptr = buffer.as_ptr();
        let buffer_capacity = buffer.capacity();
        let mut sink = Vec::new();

        write_payload(&mut sink, RecordingFrame::Owned(buffer), &free_tx).expect("write succeeds");
        assert_eq!(sink, [1, 2, 3, 4]);

        let recycled = free_rx
            .try_recv()
            .expect("written owned payload must return to the free pool");
        assert_eq!(recycled.as_ptr(), buffer_ptr);
        assert_eq!(recycled.capacity(), buffer_capacity);
    }

    #[test]
    fn written_shared_payload_is_not_recycled_into_mjpeg_free_pool() {
        let (free_tx, free_rx) = mpsc::sync_channel(1);
        let pixels = Arc::new(vec![5_u8, 6, 7, 8]);
        let mut sink = Vec::new();

        write_payload(
            &mut sink,
            RecordingFrame::Shared(Arc::clone(&pixels)),
            &free_tx,
        )
        .expect("write succeeds");
        assert_eq!(sink, [5, 6, 7, 8]);
        assert_eq!(Arc::strong_count(&pixels), 1);
        assert!(
            free_rx.try_recv().is_err(),
            "shared payloads must not enter the MJPEG free pool"
        );
    }
}
