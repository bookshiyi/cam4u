//! 把后台错误和操作结果转换成统一的 GPUI Kit 通知。
//!
//! 所有通知都经由 [`Notice`] 构造与发送：固定右上角位置；普通通知自动消失，
//! 诊断类 `Issue` 通知保持到用户主动关闭，并使用独立的通知 id 交给 GPUI Kit
//! 原生通知栈叠放。采集线程、视觉线程等后台路径没有 `Window`，先把 `Issue`
//! 放进队列，由根视图在渲染时统一 flush。

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::{Anchor, App, Context, ElementId, SharedString, Window};
use rust_i18n::t;

use super::Cam4uApp;
use crate::domain::error::{Issue, Severity};
use crate::domain::recording::RecordingSummary;

/// 所有通知统一出现在右上角，避免不同调用点各自指定位置。
const NOTICE_PLACEMENT: Anchor = Anchor::TopRight;

/// 通知的统一封装。
///
/// GPUI Kit 的通知系统原生支持多条通知叠放（同一个 placement 下纵向排列），
/// 默认使用随机 id，因此普通通知会自然堆叠；需要替换旧通知的调用才显式设置 id。
pub(crate) struct Notice(Notification);

impl Notice {
    fn new(notification: Notification) -> Self {
        Self(notification.placement(NOTICE_PLACEMENT).autohide(true))
    }

    fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.0 = self.0.title(title);
        self
    }

    fn keyed1<T: 'static>(mut self, key: impl Into<ElementId>) -> Self {
        self.0 = self.0.id1::<T>(key);
        self
    }

    /// 让诊断类通知保持到用户主动关闭，避免重要错误在阅读前自动消失。
    fn persistent(mut self) -> Self {
        self.0 = self.0.autohide(false);
        self
    }

    fn action<F>(mut self, action: F) -> Self
    where
        F: Fn(&mut Notification, &mut Window, &mut Context<Notification>) -> Button + 'static,
    {
        // Notification::action 默认关闭自动隐藏；这里重新启用，保证带操作按钮的
        // 通知也会在固定时间后消失。
        self.0 = self
            .0
            .action(action)
            .placement(NOTICE_PLACEMENT)
            .autohide(true);
        self
    }

    pub(crate) fn push(self, window: &mut Window, cx: &mut App) {
        window.push_notification(self.0, cx);
    }
}

pub(crate) fn info(message: impl Into<SharedString>) -> Notice {
    Notice::new(Notification::info(message))
}

pub(crate) fn success(message: impl Into<SharedString>) -> Notice {
    Notice::new(Notification::success(message))
}

pub(crate) fn warning(message: impl Into<SharedString>) -> Notice {
    Notice::new(Notification::warning(message))
}

fn error(message: impl Into<SharedString>) -> Notice {
    Notice::new(Notification::error(message))
}

/// 识别结果复制成功的通知。
pub(crate) fn copied() -> Notice {
    success(t!("tile.copied"))
}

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

/// 录像保存累计结果的 key：同一轮停止录像替换上一条，不同轮次可以叠放。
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
pub(crate) fn snapshot_saved(saved: usize, paths: Vec<PathBuf>) -> Notice {
    let target = reveal_target(&paths).map(Path::to_path_buf);
    let notice =
        success(t!("actions.saved_count", saved = saved)).title(t!("actions.snapshot_saved_title"));

    match target {
        Some(path) => notice.action(move |_, _, _| folder_button(path.clone())),
        None => notice,
    }
}

/// 一次“停止录像”操作累计的成功结果。
///
/// 多台相机的收尾报告可能落在不同渲染帧里，必须跨帧累计，通知里的数量
/// 才不会从 4 变回 1；开始新一次录像时由应用层清空。
#[derive(Debug, Default)]
pub(crate) struct RecordingSavedTotals {
    generation: u64,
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

    /// 开始新一次录像时清空累计结果，并开启新的通知替换 key。
    pub(crate) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.saved = 0;
        self.frames = 0;
        self.path = None;
    }

    fn notification_key(&self) -> String {
        self.generation.to_string()
    }

    /// 累计结果对应的通知；没有结果时不生成任何通知。
    pub(crate) fn notification(&self) -> Option<Notice> {
        if self.saved == 0 {
            return None;
        }
        let notice = success(t!(
            "actions.recordings_saved_message",
            saved = self.saved,
            frames = self.frames
        ))
        .title(t!("actions.recording_saved_title"));

        let notice = match self.path.clone() {
            Some(path) => notice.action(move |_, _, _| folder_button(path.clone())),
            None => notice,
        };
        Some(notice.keyed1::<RecordingSavedNotification>(self.notification_key()))
    }
}

fn notification_for(issue: Issue) -> Notice {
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

    let notice = match issue.severity {
        Severity::Warning => warning(message),
        Severity::Error => error(message),
    };

    notice
        .title(title)
        .keyed1::<IssueNotification>(key)
        .persistent()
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
                notification_for(issue).push(window, cx);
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
                notification.push(window, cx);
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

    #[test]
    fn recording_notifications_replace_within_one_generation_but_stack_across_runs() {
        let mut totals = RecordingSavedTotals::default();
        totals.add(recording_summary("/tmp/record_0.mkv", 10));
        let first_key = totals.notification_key();
        totals.add(recording_summary("/tmp/record_2.mkv", 20));
        assert_eq!(totals.notification_key(), first_key);

        totals.clear();
        assert_ne!(totals.notification_key(), first_key);
    }
}
