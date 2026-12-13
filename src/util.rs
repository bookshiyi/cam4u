//! 与业务无关的小工具，供各层复用。
//!
//! 这里只放纯函数，避免 `capture` / `vision` / `app` 为了复用而互相依赖。

use std::any::Any;

pub(crate) const BYTES_PER_MIB: f64 = 1_048_576.0;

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
