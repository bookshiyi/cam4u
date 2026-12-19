//! 应用级设置：持久化到本地数据目录，供启动时加载和设置对话框保存。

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
    /// 扫码 Webhook 目标 URL；空字符串表示关闭推送。
    pub webhook_url: String,
    /// 推送扫码事件时是否附带当时相机的完整画面（PNG + base64）。
    pub include_scan_image: bool,
    /// 用户显式选择的更新渠道；`None` 表示跟随当前构建渠道。
    pub update_channel: Option<UpdateChannel>,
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

/// 设置文件里的 JSON 结构；`update_channel` 可选，兼容只含 Webhook
/// 字段的旧版 v1 文件。
#[derive(Debug, Serialize, Deserialize)]
struct StoredSettings {
    v: u32,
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
    if stored.v != 1 {
        return Err("unsupported or missing settings version".to_string());
    }
    let webhook_url =
        validate_webhook_url(&stored.webhook_url).map_err(|_| "invalid webhook_url".to_string())?;
    let update_channel = match stored.update_channel {
        Some(raw) => Some(
            UpdateChannel::from_key(&raw).ok_or_else(|| "invalid update_channel".to_string())?,
        ),
        None => None,
    };
    Ok(AppSettings {
        webhook_url,
        include_scan_image: stored.include_scan_image,
        update_channel,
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
        update_channel: current.update_channel,
    };
    save_settings(path, &next).map_err(SaveSettingsError::Io)?;
    *current = next.clone();
    Ok(next)
}

/// 只更新更新渠道，保留同一设置文件里的 Webhook 配置。
pub fn save_update_channel(path: &Path, channel: UpdateChannel) -> io::Result<AppSettings> {
    let mut settings = load_settings(path);
    settings.update_channel = Some(channel);
    save_settings(path, &settings)?;
    Ok(settings)
}

pub fn save_settings(path: &Path, settings: &AppSettings) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let stored = StoredSettings {
        v: 1,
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
