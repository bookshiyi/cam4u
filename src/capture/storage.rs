//! 截图 / 录像的输出路径。

use std::path::PathBuf;
use std::sync::Once;
use std::time::{SystemTime, UNIX_EPOCH};

/// `~/Pictures/cam4u`（Windows 使用系统图片目录），无法读取时退回当前目录。
fn media_dir() -> PathBuf {
    match dirs::picture_dir() {
        Some(directory) => directory.join("cam4u"),
        None => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!("system picture directory is unavailable; saving to ./cam4u");
            });
            PathBuf::from(".").join("cam4u")
        }
    }
}

pub fn snapshot_path(camera_index: u32) -> PathBuf {
    media_dir().join(snapshot_file_name(camera_index, timestamp()))
}

pub fn recording_path(camera_index: u32) -> PathBuf {
    media_dir().join(recording_file_name(camera_index, timestamp()))
}

pub(crate) fn snapshot_file_name(camera_index: u32, timestamp: u128) -> String {
    format!("snapshot_{camera_index}_{timestamp}.png")
}

pub(crate) fn recording_file_name(camera_index: u32, timestamp: u128) -> String {
    format!("record_{camera_index}_{timestamp}.mkv")
}

fn timestamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_names_include_camera_and_timestamp() {
        assert_eq!(snapshot_file_name(3, 1234), "snapshot_3_1234.png");
    }

    #[test]
    fn recording_names_include_camera_and_timestamp() {
        assert_eq!(recording_file_name(0, 99), "record_0_99.mkv");
    }
}
