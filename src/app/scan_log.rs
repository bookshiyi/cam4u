//! 扫码日志消费者：只负责把生产者产出的 [`ScanEvent`] 追加为 JSON Lines。
//!
//! 去重由上游 `ScanProducer` / `ScanTracker` 完成；这里保留写盘失败后的
//! 有界 pending 队列与退避重试，避免写盘问题反过来影响扫码事件判定。
//! 日志位置：`CAM4U_SCAN_LOG` 优先，否则使用系统本地数据目录下的
//! `cam4u/scan-events.jsonl`。

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::domain::scan::ScanEvent;
use crate::util::data_file_path;

/// 写盘失败后的重试间隔。
///
/// 扫码日志由 UI 在每帧快照里接收事件；磁盘满或目录不可写时，如果一直重试
/// 会产生持续的 syscall 和日志噪声。退避期间继续缓存事件，恢复后按顺序补写。
const WRITE_RETRY_DELAY: Duration = Duration::from_secs(5);

/// 写盘失败期间最多缓存的事件数，防止长期不可写时内存无限增长。
const MAX_PENDING_EVENTS: usize = 1024;

/// 日志位置：`CAM4U_SCAN_LOG` 优先，否则使用系统本地数据目录下的
/// `cam4u/scan-events.jsonl`。
pub fn scan_log_path() -> PathBuf {
    data_file_path("CAM4U_SCAN_LOG", "scan-events.jsonl")
}

/// 追加写入 JSONL 的扫码日志。
pub struct ScanLog {
    path: PathBuf,
    file: Option<File>,
    /// 已接收但尚未成功写盘的事件；按到达顺序补写。
    pending: VecDeque<ScanEvent>,
    /// 上次写盘失败后的最早重试时间；之前不再尝试打开/写入。
    retry_at: Option<Instant>,
    /// 队列溢出告警只记录一次，避免长期不可写时刷日志。
    overflow_warned: bool,
}

impl ScanLog {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: None,
            pending: VecDeque::new(),
            retry_at: None,
            overflow_warned: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 关闭文件句柄并丢弃未写出的 pending 事件。
    ///
    /// 关闭日志开关时调用：不会再补写旧事件，也避免长期占用已删除/已轮转的文件。
    pub fn close(&mut self) {
        if !self.pending.is_empty() {
            log::warn!(
                "scan log: closing with {} pending event(s) not written",
                self.pending.len()
            );
        }
        self.file = None;
        self.pending.clear();
        self.retry_at = None;
        self.overflow_warned = false;
    }

    /// 接收生产者事件并尝试写入；返回本次真正写出的条数。
    ///
    /// 退避期内只缓存事件不写盘且不报错；恢复后把 pending 与新事件按顺序补写。
    /// 写盘失败会保留未写事件、关闭句柄并重新进入退避。
    pub fn deliver(&mut self, events: &[ScanEvent], now: Instant) -> io::Result<usize> {
        for event in events {
            if self.pending.len() >= MAX_PENDING_EVENTS {
                self.pending.pop_front();
                if !self.overflow_warned {
                    self.overflow_warned = true;
                    log::warn!(
                        "scan log: pending queue full ({MAX_PENDING_EVENTS}); dropping oldest event"
                    );
                }
            }
            self.pending.push_back(event.clone());
        }

        if self.retry_at.is_some_and(|retry_at| now < retry_at) {
            return Ok(0);
        }

        let mut written = 0;
        while let Some(event) = self.pending.front() {
            let line = event.to_json_line();
            if let Err(error) = self.write_line(&line) {
                // 失败后关闭句柄并退避：目录不可写/磁盘满时不再每帧重试。
                self.file = None;
                self.retry_at = now.checked_add(WRITE_RETRY_DELAY);
                return Err(error);
            }
            self.pending.pop_front();
            written += 1;
        }
        self.retry_at = None;
        if self.pending.is_empty() {
            self.overflow_warned = false;
        }
        Ok(written)
    }

    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let file = match self.file.as_mut() {
            Some(file) => file,
            None => {
                // 目录只需要在首次打开文件时创建；已有句柄时不再重复 syscall。
                if let Some(parent) = self
                    .path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    fs::create_dir_all(parent)?;
                }
                let mut file = open_append(&self.path)?;
                repair_trailing_partial_line(&mut file)?;
                self.file.insert(file)
            }
        };
        let previous_len = file.metadata()?.len();
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        let result = file.write_all(&bytes).and_then(|()| file.flush());
        if result.is_err() {
            // 写失败（如磁盘满）可能已留下半行；回滚到本行写入前，避免污染 JSONL。
            let _ = file.set_len(previous_len);
        }
        result
    }
}

/// 如果上次崩溃/断电留下没有换行的半行，截断到最后一个完整换行之后。
fn repair_trailing_partial_line(file: &mut File) -> io::Result<()> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    if last[0] == b'\n' {
        return Ok(());
    }
    let mut position = len;
    let mut buffer = [0u8; 8192];
    let mut keep = 0u64;
    while position > 0 {
        let chunk = position.min(buffer.len() as u64) as usize;
        position -= chunk as u64;
        file.seek(SeekFrom::Start(position))?;
        let slice = &mut buffer[..chunk];
        file.read_exact(slice)?;
        if let Some(index) = slice.iter().rposition(|&byte| byte == b'\n') {
            keep = position + index as u64 + 1;
            break;
        }
    }
    file.set_len(keep)?;
    file.seek(SeekFrom::End(0))?;
    Ok(())
}

/// 以仅当前用户可读写的权限追加打开日志；需要读写以便失败时回滚/修复尾部。
fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `mode` 只对新建文件生效；旧版本创建的文件也要收紧权限。
        // 某些文件系统（FAT/FUSE）不支持 chmod，此时不应让整个日志写入失败。
        if let Err(error) = file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
            log::debug!("scan log: could not tighten file permissions: {error}");
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests;
