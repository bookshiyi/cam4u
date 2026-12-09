//! 截图 / 录像的输出路径。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// `~/Pictures/cam4u`（Windows 使用系统图片目录），无法读取时退回当前目录。
pub fn media_dir() -> PathBuf {
    dirs::picture_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cam4u")
}

pub fn snapshot_path(camera_index: u32) -> PathBuf {
    media_dir().join(format!("snapshot_{camera_index}_{}.png", timestamp()))
}

pub fn recording_path(camera_index: u32) -> PathBuf {
    media_dir().join(format!("record_{camera_index}_{}.mkv", timestamp()))
}

fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
