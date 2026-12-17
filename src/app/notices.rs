//! 把后台错误转换成 GPUI Kit 的通知。
//!
//! 采集线程、视觉线程等后台路径没有 `Window`，先把 `Issue` 放进队列，
//! 由根视图在渲染时交给已有的 `WindowExt::push_notification`，避免自己
//! 维护一套通知面板和关闭逻辑。

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, SharedString, Window};
use rust_i18n::t;

use super::Cam4uApp;
use crate::domain::error::{Issue, Severity};
use crate::domain::recording::RecordingSummary;

/// 已保存文件通知里要定位的文件。
///
/// 多台相机同时保存时，`reveal_target` 选择最后写入的那个文件：
/// 它通常就是用户刚操作结束、最想查看的媒体。
pub(crate) fn reveal_target(paths: &[PathBuf]) -> Option<&Path> {
    paths.last().map(PathBuf::as_path)
}

/// 最多保留多少条待展示通知，避免后台错误在渲染暂停时无限堆积。
const MAX_PENDING_NOTICES: usize = 32;

/// 错误通知的稳定 key，用于让同一条错误替换上一条，而不是不断堆叠。
struct IssueNotification;

/// 截图已保存通知的 key；每批新截图替换上一批，避免通知堆叠。
struct SnapshotSavedNotification;

/// 录像已保存通知的 key；连续保存时替换上一条，避免通知越积越多。
struct RecordingSavedNotification;

/// 通知里的“打开所在文件夹”图标按钮。
///
/// 点击后交给 GPUI 的平台层 `reveal_path`：macOS 用 Finder 定位文件，
/// Windows 用资源管理器选中文件，Linux 交给桌面环境的文件管理器，
/// 不再自己拼 `explorer` / `xdg-open` 命令。
fn folder_button(path: PathBuf) -> Button {
    let label = t!("actions.open_folder").to_string();
    Button::new("open-folder")
        .icon(IconName::FolderOpen)
        .ghost()
        .tooltip(label.clone())
        .accessibility_label(label)
        .on_click(move |_, _, cx| {
            // 文件可能已被移动/删除；退回打开仍然存在的父目录，避免点击无反应。
            if path.exists() {
                cx.reveal_path(&path);
            } else if let Some(parent) = path.parent().filter(|parent| parent.exists()) {
                cx.reveal_path(parent);
            } else {
                log::warn!("cannot reveal missing media path {}", path.display());
            }
        })
}

/// 截图保存成功后的通知；有文件时附带打开文件夹按钮。
pub(crate) fn snapshot_saved_notification(saved: usize, paths: Vec<PathBuf>) -> Notification {
    let target = reveal_target(&paths).map(Path::to_path_buf);
    let notification = Notification::success(t!("actions.saved_count", saved = saved))
        .title(t!("actions.snapshot_saved_title"))
        .id::<SnapshotSavedNotification>();

    match target {
        Some(path) => notification.action(move |_, _, _| folder_button(path.clone())),
        None => notification,
    }
}

/// 一次“停止录像”操作累计的成功结果。
///
/// 多台相机的收尾报告可能落在不同渲染帧里，必须跨帧累计，通知里的数量
/// 才不会从 4 变回 1；开始新一次录像时由应用层清空。
#[derive(Debug, Default)]
pub(crate) struct RecordingSavedTotals {
    saved: usize,
    frames: u64,
    path: Option<PathBuf>,
}

impl RecordingSavedTotals {
    pub(crate) fn add(&mut self, summary: RecordingSummary) {
        self.saved += 1;
        self.frames += summary.frames;
        self.path = Some(summary.path);
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// 累计结果对应的通知；没有结果时不生成任何通知。
    pub(crate) fn notification(&self) -> Option<Notification> {
        if self.saved == 0 {
            return None;
        }
        let notification = Notification::success(t!(
            "actions.recordings_saved_message",
            saved = self.saved,
            frames = self.frames
        ))
        .title(t!("actions.recording_saved_title"))
        .id::<RecordingSavedNotification>();

        match self.path.clone() {
            Some(path) => Some(notification.action(move |_, _, _| folder_button(path.clone()))),
            None => Some(notification),
        }
    }
}

fn notification_for(issue: Issue) -> Notification {
    // key 包含级别、摘要和原因：同一类错误反复出现时替换旧通知，
    // 但不同原因的控制项/录制错误不会互相覆盖。
    let key = format!("{:?}|{}", issue.severity, issue.log_text());
    let title = SharedString::from(issue.summary.clone());
    let mut message = issue.detail;
    if let Some(hint) = issue.hint {
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str(&hint);
    }

    let notification = match issue.severity {
        Severity::Warning => Notification::warning(message),
        Severity::Error => Notification::error(message),
    };

    notification
        .title(title)
        .id1::<IssueNotification>(key)
        .autohide(false)
}

impl Cam4uApp {
    /// 记录日志并把同一条 `Issue` 交给 UI，避免两处文案漂移。
    pub(crate) fn report_issue(&mut self, issue: Issue) {
        let severity = issue.severity;
        self.report_issue_at(issue, severity);
    }

    /// 用指定日志级别记录，但 UI 仍按 `Issue` 自身级别展示。
    pub(crate) fn report_issue_at(&mut self, issue: Issue, severity: Severity) {
        issue.log_at(severity);
        self.show_issue(issue);
    }

    /// 添加一条待展示的通知。真正入队到窗口由 [`Cam4uApp::flush_notices`] 完成。
    pub(crate) fn show_issue(&mut self, issue: Issue) {
        if self.pending_notices.contains(&issue) {
            return;
        }
        if self.pending_notices.len() >= MAX_PENDING_NOTICES {
            self.pending_notices.pop_front();
        }
        self.pending_notices.push_back(issue);
    }

    /// 在渲染后把后台错误交给 GPUI Kit 的通知系统。
    ///
    /// 使用 `Window::defer`，避免在 `Render::render` 期间更新 GPUI 的 root 实体。
    pub(crate) fn flush_notices(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_notices.is_empty() {
            return;
        }
        let issues: Vec<Issue> = self.pending_notices.drain(..).collect();
        window.defer(cx, move |window, cx| {
            for issue in issues {
                window.push_notification(notification_for(issue), cx);
            }
        });
    }

    /// 把本轮排队的录像结果累计成一条可定位文件的通知。
    pub(crate) fn flush_recording_reports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending_recording_reports.is_empty() {
            return;
        }
        for report in self.pending_recording_reports.drain(..) {
            self.recording_saved.add(report);
        }
        if let Some(notification) = self.recording_saved.notification() {
            window.defer(cx, move |window, cx| {
                window.push_notification(notification, cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reveal_target_prefers_the_most_recent_file() {
        let paths = vec![
            PathBuf::from("/tmp/snapshot_0_1.png"),
            PathBuf::from("/tmp/snapshot_1_2.png"),
        ];

        assert_eq!(
            reveal_target(&paths),
            Some(Path::new("/tmp/snapshot_1_2.png"))
        );
    }

    #[test]
    fn reveal_target_is_none_without_saved_files() {
        assert_eq!(reveal_target(&[]), None);
    }

    fn recording_summary(path: &str, frames: u64) -> RecordingSummary {
        RecordingSummary {
            path: PathBuf::from(path),
            frames,
            dropped: 0,
            duration: std::time::Duration::from_secs(1),
            bytes: 1024,
        }
    }

    #[test]
    fn recording_totals_accumulate_across_flushes() {
        let mut totals = RecordingSavedTotals::default();
        totals.add(recording_summary("/tmp/record_0.mkv", 10));
        totals.add(recording_summary("/tmp/record_2.mkv", 20));

        assert_eq!(totals.saved, 2);
        assert_eq!(totals.frames, 30);
        assert_eq!(totals.path, Some(PathBuf::from("/tmp/record_2.mkv")));
        assert!(totals.notification().is_some());
    }

    #[test]
    fn clearing_recording_totals_hides_the_notification() {
        let mut totals = RecordingSavedTotals::default();
        totals.add(recording_summary("/tmp/record_0.mkv", 10));
        totals.clear();

        assert!(totals.notification().is_none());
    }
}
