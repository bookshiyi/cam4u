//! 与业务无关的小工具，供各层复用。
//!
//! 这里只放纯函数，避免 `capture` / `vision` / `app` 为了复用而互相依赖。

use std::any::Any;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{LazyLock, Once};

pub(crate) const BYTES_PER_MIB: f64 = 1_048_576.0;

/// 按比例缩放到最长边不超过 `max_dim`。
pub(crate) fn fit_within(width: u32, height: u32, max_dim: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= max_dim || longest == 0 {
        return (width, height);
    }
    let scale = max_dim as f32 / longest as f32;
    let scaled_width = ((width as f32 * scale).round() as u32).max(1);
    let scaled_height = ((height as f32 * scale).round() as u32).max(1);
    (scaled_width, scaled_height)
}

/// `CAM4U_DEBUG_DETECTIONS` 开关；只读取一次环境变量，避免热路径反复访问。
pub(crate) fn debug_detections() -> bool {
    static DEBUG: LazyLock<bool> = LazyLock::new(|| env_flag("CAM4U_DEBUG_DETECTIONS"));
    *DEBUG
}

/// 把字节数格式化成易读单位。
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;

    if bytes >= GIB {
        format!("{:.1} GB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes / KIB)
    } else {
        format!("{} B", bytes as u64)
    }
}

/// 读取布尔环境变量：`1/true/yes/on` 视为开启，其余视为关闭。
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

/// 本地数据文件的完整路径：`env_name` 指向的非空路径优先，否则使用
/// `<系统本地数据目录>/cam4u/<file_name>`（不可用时退回 `./cam4u/<file_name>`）。
pub(crate) fn data_file_path(env_name: &str, file_name: &str) -> PathBuf {
    let override_path = std::env::var_os(env_name).filter(|value| !value.is_empty());
    data_file_path_with(override_path, file_name)
}

pub(crate) fn data_file_path_with(override_path: Option<OsString>, file_name: &str) -> PathBuf {
    if let Some(path) = override_path {
        return PathBuf::from(path);
    }
    match dirs::data_local_dir().or_else(dirs::data_dir) {
        Some(directory) => directory.join("cam4u").join(file_name),
        None => {
            static WARNED: Once = Once::new();
            WARNED.call_once(|| {
                log::warn!("system data directory is unavailable; using ./cam4u");
            });
            PathBuf::from(".").join("cam4u").join(file_name)
        }
    }
}

/// 从 panic payload 中取出可读信息，避免异常时只剩一句 “panicked”。
pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        rust_i18n::t!("util.unknown_panic").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_preserves_aspect_ratio() {
        assert_eq!(fit_within(1920, 1080, 1280), (1280, 720));
        assert_eq!(fit_within(640, 480, 1280), (640, 480));
        assert_eq!(fit_within(1, 4000, 1000), (1, 1000));
    }

    #[test]
    fn data_file_path_prefers_explicit_override() {
        assert_eq!(
            data_file_path_with(
                Some(OsString::from("/tmp/custom/data.json")),
                "settings.json"
            ),
            PathBuf::from("/tmp/custom/data.json")
        );
        let default = data_file_path_with(None, "settings.json");
        assert_eq!(
            default.file_name().and_then(|name| name.to_str()),
            Some("settings.json")
        );
        assert_eq!(
            default
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str()),
            Some("cam4u")
        );
    }

    #[test]
    fn parses_truthy_and_falsy_flags() {
        for value in ["1", "true", "TRUE", "yes", "on", " On "] {
            assert!(parse_flag(value), "{value} should be true");
        }
        for value in ["0", "false", "no", "off", "", "enabled"] {
            assert!(!parse_flag(value), "{value} should be false");
        }
    }

    #[test]
    fn extracts_readable_panic_messages() {
        let payload: Box<dyn Any + Send> = Box::new("boom");
        assert_eq!(panic_message(payload.as_ref()), "boom");

        let payload: Box<dyn Any + Send> = Box::new(String::from("wrapped"));
        assert_eq!(panic_message(payload.as_ref()), "wrapped");

        let payload: Box<dyn Any + Send> = Box::new(42u32);
        assert_eq!(
            panic_message(payload.as_ref()),
            rust_i18n::t!("util.unknown_panic").to_string()
        );
    }
}
