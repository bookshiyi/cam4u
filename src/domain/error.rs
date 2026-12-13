//! 领域错误类型。
//!
//! 采集适配器负责把第三方错误（nokhwa、ffmpeg、io）转换成这里的类型；
//! 应用层只需要处理稳定的领域错误。
//!
//! 界面和日志共用 [`Issue`]：同一条错误只描述一次。UI 用 `summary` /
//! `detail` / `hint` 展示；日志使用 `summary` / `detail`（`hint` 仅 UI 展示），
//! 并可按场景把日志级别降为 warning，避免“日志里一个说法、界面上另一个说法”。

use std::io;

use rust_i18n::t;

/// 诊断 / 通知级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// 一条统一的诊断信息。
///
/// - `summary`：面向用户的短句，说明发生了什么；
/// - `detail`：第三方库或系统返回的技术原因；
/// - `hint`：用户可以尝试的处理方式（可选）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub severity: Severity,
    pub summary: String,
    pub detail: String,
    pub hint: Option<String>,
}

impl Issue {
    pub fn new(severity: Severity, summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            severity,
            summary: summary.into(),
            detail: detail.into(),
            hint: None,
        }
    }

    pub fn error(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Severity::Error, summary, detail)
    }

    pub fn warning(summary: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Severity::Warning, summary, detail)
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// 日志与 UI 共用的完整描述。
    pub fn log_text(&self) -> String {
        if self.detail.is_empty() {
            self.summary.clone()
        } else {
            format!("{}: {}", self.summary, self.detail)
        }
    }

    /// 按级别输出日志，内容与 UI 展示完全一致。
    pub fn log(&self) {
        self.log_at(self.severity);
    }

    /// 用指定级别输出同一条文案。
    ///
    /// 用于“非致命但 Issue 本身是 Error”的场景，例如采集线程已退出的命令失败；
    /// 界面仍按 `severity` 展示，日志可以降为 warning 避免误导。
    pub fn log_at(&self, severity: Severity) {
        match severity {
            Severity::Error => log::error!("{}", self.log_text()),
            Severity::Warning => log::warn!("{}", self.log_text()),
            Severity::Info => log::info!("{}", self.log_text()),
        }
    }
}

/// 把常见的系统 IO 错误翻译成可执行建议。
pub fn io_hint(kind: io::ErrorKind) -> Option<String> {
    match kind {
        io::ErrorKind::PermissionDenied => Some(t!("io_hint.permission").to_string()),
        io::ErrorKind::NotFound => Some(t!("io_hint.not_found").to_string()),
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            Some(t!("io_hint.storage_full").to_string())
        }
        io::ErrorKind::ReadOnlyFilesystem => Some(t!("io_hint.read_only").to_string()),
        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionAborted => {
            Some(t!("io_hint.interrupted").to_string())
        }
        _ => None,
    }
}

/// 采集层可能返回的错误。
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("camera enumeration failed: {0}")]
    Enumerate(String),

    #[error("camera {camera}: {message}")]
    Camera { camera: String, message: String },

    #[error("camera thread failed to start: {0}")]
    Spawn(#[from] io::Error),
}

impl CaptureError {
    pub fn camera(camera: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Camera {
            camera: camera.into(),
            message: message.into(),
        }
    }

    /// 转换成界面/日志共用的诊断信息。
    pub fn issue(&self) -> Issue {
        match self {
            Self::Enumerate(message) => Issue::error(t!("issue.enumerate"), message.clone())
                .with_hint(t!("issue.enumerate_hint")),
            Self::Camera { camera, message } => {
                Issue::error(t!("issue.camera_failed", camera = camera), message.clone())
            }
            Self::Spawn(error) => {
                let mut issue = Issue::error(t!("issue.spawn_failed"), error.to_string());
                if let Some(hint) = io_hint(error.kind()) {
                    issue = issue.with_hint(hint);
                }
                issue
            }
        }
    }
}

pub type CaptureResult<T> = Result<T, CaptureError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_log_text_includes_summary_and_detail() {
        let issue = Issue::error("相机不可用", "device busy");
        assert_eq!(issue.log_text(), "相机不可用: device busy");
        assert_eq!(issue.severity, Severity::Error);
    }

    #[test]
    fn issue_log_text_omits_empty_detail() {
        let issue = Issue::warning("部分控制项未生效", "");
        assert_eq!(issue.log_text(), "部分控制项未生效");
        assert_eq!(issue.severity, Severity::Warning);
    }

    #[test]
    fn common_io_errors_have_actionable_hints() {
        assert!(io_hint(io::ErrorKind::PermissionDenied).is_some());
        assert!(io_hint(io::ErrorKind::NotFound).is_some());
        assert!(io_hint(io::ErrorKind::StorageFull).is_some());
        assert!(io_hint(io::ErrorKind::Other).is_none());
    }

    #[test]
    fn capture_errors_convert_to_localized_issues() {
        let issue = CaptureError::camera("HIK", "open failed").issue();
        assert!(issue.summary.contains("HIK"));
        assert_eq!(issue.detail, "open failed");

        let issue = CaptureError::Enumerate("backend missing".to_string()).issue();
        assert!(issue.hint.is_some());
    }
}
