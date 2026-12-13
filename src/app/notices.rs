//! 把后台错误转换成 GPUI Kit 的通知。
//!
//! 采集线程、视觉线程等后台路径没有 `Window`，先把 `Issue` 放进队列，
//! 由根视图在渲染时交给已有的 `WindowExt::push_notification`，避免自己
//! 维护一套通知面板和关闭逻辑。

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, SharedString, Window};

use super::Cam4uApp;
use crate::domain::error::{Issue, Severity};

/// 最多保留多少条待展示通知，避免后台错误在渲染暂停时无限堆积。
const MAX_PENDING_NOTICES: usize = 32;

/// 错误通知的稳定 key，用于让同一条错误替换上一条，而不是不断堆叠。
struct IssueNotification;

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
        Severity::Info => Notification::info(message),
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
}
