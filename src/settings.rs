//! 应用级设置：持久化到本地数据目录，供启动时加载和应用设置窗口保存。

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::util::data_file_path;

/// 更新渠道偏好；未保存过时由当前二进制的构建渠道决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateChannel {
    Stable,
    Nightly,
}

impl UpdateChannel {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }

    pub fn from_key(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Self::Stable),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppSettings {
    /// Webhook 总开关；关闭时保留 URL，但不再推送扫码事件。
    pub webhook_enabled: bool,
    /// 扫码 Webhook 目标 URL；启用总开关时必须非空。
    pub webhook_url: String,
    /// 推送扫码事件时是否附带当时相机的完整画面（PNG + base64）。
    pub include_scan_image: bool,
    /// 用户显式选择的更新渠道；`None` 表示跟随当前构建渠道。
    pub update_channel: Option<UpdateChannel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebhookUrlError {
    Empty,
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

/// 设置文件里的 JSON 结构；v2 新增 `webhook_enabled`。读取兼容旧版 v1
/// （缺 `webhook_enabled` 时按 URL 是否非空推断），写入统一使用 v2，
/// 避免旧版本程序把已关闭的 Webhook 按非空 URL 重新启用。
#[derive(Debug, Serialize, Deserialize)]
struct StoredSettings {
    v: u32,
    /// 旧版 v1 文件没有这个字段，读取时按 URL 是否非空推断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    webhook_enabled: Option<bool>,
    webhook_url: String,
    include_scan_image: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    update_channel: Option<String>,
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
    let stored: StoredSettings = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let webhook_url =
        validate_webhook_url(&stored.webhook_url).map_err(|_| "invalid webhook_url".to_string())?;
    let webhook_enabled = match stored.v {
        1 => stored.webhook_enabled.unwrap_or(!webhook_url.is_empty()),
        2 => stored
            .webhook_enabled
            .ok_or_else(|| "missing webhook_enabled".to_string())?,
        _ => return Err("unsupported or missing settings version".to_string()),
    };
    if webhook_enabled && webhook_url.is_empty() {
        return Err("webhook_enabled requires webhook_url".to_string());
    }
    let update_channel = match stored.update_channel {
        Some(raw) => Some(
            UpdateChannel::from_key(&raw).ok_or_else(|| "invalid update_channel".to_string())?,
        ),
        None => None,
    };
    Ok(AppSettings {
        webhook_enabled,
        webhook_url,
        include_scan_image: stored.include_scan_image,
        update_channel,
    })
}

/// 校验输入、写入设置文件并只在成功后更新 `current`，供 App 和测试共用。
pub fn save_app_settings(
    path: &Path,
    current: &mut AppSettings,
    webhook_enabled: bool,
    webhook_input: &str,
    include_scan_image: bool,
) -> Result<AppSettings, SaveSettingsError> {
    let webhook_url = validate_webhook_url(webhook_input).map_err(SaveSettingsError::InvalidUrl)?;
    if webhook_enabled && webhook_url.is_empty() {
        return Err(SaveSettingsError::InvalidUrl(WebhookUrlError::Empty));
    }
    let next = AppSettings {
        webhook_enabled,
        webhook_url,
        include_scan_image,
        update_channel: current.update_channel,
    };
    save_settings(path, &next).map_err(SaveSettingsError::Io)?;
    *current = next.clone();
    Ok(next)
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> io::Result<()> {
    let validated = validate_webhook_url(&settings.webhook_url)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid webhook URL"))?;
    if settings.webhook_enabled && validated.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "webhook enabled requires non-empty URL",
        ));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let stored = StoredSettings {
        v: 2,
        webhook_enabled: Some(settings.webhook_enabled),
        webhook_url: settings.webhook_url.clone(),
        include_scan_image: settings.include_scan_image,
        update_channel: settings
            .update_channel
            .map(|channel| channel.key().to_string()),
    };

    // tempfile 在同目录创建唯一临时文件（Unix 默认 0600），persist 原子替换目标；
    // 失败时 Drop 会自动清理临时文件。
    let mut file = tempfile::Builder::new()
        .prefix(".settings.")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), &stored).map_err(io::Error::other)?;
    file.as_file_mut().write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;

    #[cfg(unix)]
    {
        if let Ok(directory) = fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(())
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
