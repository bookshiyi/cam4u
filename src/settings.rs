//! 应用级设置：持久化到本地数据目录，供启动时加载和设置对话框保存。

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use url::Url;

use crate::util::data_file_path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppSettings {
    /// 扫码 Webhook 目标 URL；空字符串表示关闭推送。
    pub webhook_url: String,
    /// 推送扫码事件时是否附带当时相机的完整画面（PNG + base64）。
    pub include_scan_image: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebhookUrlError {
    Scheme,
    MissingHost,
    Invalid,
    Credentials,
    Whitespace,
}

#[derive(Debug)]
pub enum SaveSettingsError {
    InvalidUrl(WebhookUrlError),
    Io(io::Error),
}

/// 设置文件位置：`CAM4U_SETTINGS` 优先，否则使用系统本地数据目录下的
/// `cam4u/settings.json`。
pub fn settings_path() -> PathBuf {
    data_file_path("CAM4U_SETTINGS", "settings.json")
}

pub fn load_settings(path: &Path) -> AppSettings {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return AppSettings::default(),
        Err(error) => {
            log::warn!("settings: could not read {}: {error}", path.display());
            return AppSettings::default();
        }
    };
    match parse_settings(&text) {
        Ok(settings) => settings,
        Err(error) => {
            log::warn!("settings: ignoring invalid {}: {error}", path.display());
            AppSettings::default()
        }
    }
}

fn parse_settings(text: &str) -> Result<AppSettings, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let object = value
        .as_object()
        .ok_or_else(|| "settings must be a JSON object".to_string())?;
    if object.get("v").and_then(Value::as_u64) != Some(1) {
        return Err("unsupported or missing settings version".to_string());
    }
    let raw_url = object
        .get("webhook_url")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing webhook_url".to_string())?;
    let webhook_url =
        validate_webhook_url(raw_url).map_err(|_| "invalid webhook_url".to_string())?;
    let include_scan_image = object
        .get("include_scan_image")
        .and_then(Value::as_bool)
        .ok_or_else(|| "missing include_scan_image".to_string())?;
    Ok(AppSettings {
        webhook_url,
        include_scan_image,
    })
}

/// 校验输入、写入设置文件并只在成功后更新 `current`，供 App 和测试共用。
pub fn save_app_settings(
    path: &Path,
    current: &mut AppSettings,
    webhook_input: &str,
    include_scan_image: bool,
) -> Result<AppSettings, SaveSettingsError> {
    let webhook_url = validate_webhook_url(webhook_input).map_err(SaveSettingsError::InvalidUrl)?;
    let next = AppSettings {
        webhook_url,
        include_scan_image,
    };
    save_settings(path, &next).map_err(SaveSettingsError::Io)?;
    *current = next.clone();
    Ok(next)
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let temp_path = parent.join(format!(
        ".{file_name}.{}.{timestamp}.{sequence}.tmp",
        std::process::id()
    ));

    let result = (|| -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temp_path)?;
        let payload = json!({
            "v": 1,
            "webhook_url": settings.webhook_url,
            "include_scan_image": settings.include_scan_image,
        });
        writeln!(file, "{payload}")?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp_path, path)?;
        #[cfg(unix)]
        {
            if let Ok(directory) = fs::File::open(parent) {
                let _ = directory.sync_all();
            }
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

pub fn validate_webhook_url(input: &str) -> Result<String, WebhookUrlError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if trimmed
        .chars()
        .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(WebhookUrlError::Whitespace);
    }
    let Some((_, rest)) = trimmed.split_once("://") else {
        return Err(WebhookUrlError::Scheme);
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.starts_with(':') || authority.ends_with('@') {
        return Err(WebhookUrlError::MissingHost);
    }
    let url = Url::parse(trimmed).map_err(|_| WebhookUrlError::Invalid)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(WebhookUrlError::Scheme);
    }
    if url.host_str().is_none() {
        return Err(WebhookUrlError::MissingHost);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(WebhookUrlError::Credentials);
    }
    Ok(url.to_string())
}

/// 日志里只保留 `scheme://host[:port]`，避免泄露路径 token、查询参数与 userinfo。
pub fn redact_webhook_url(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return "<empty>".to_string();
    }
    let Ok(url) = Url::parse(trimmed) else {
        return "<invalid url>".to_string();
    };
    let Some(host) = url.host_str() else {
        return "<invalid url>".to_string();
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    }
}

#[cfg(test)]
mod tests;
