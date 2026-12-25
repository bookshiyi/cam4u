//! 应用内更新：GPUI 状态、左下角入口与系统原生提示框。
//!
//! 清单获取、下载、校验、替换在 [`crate::update`]。
//! 提示框使用 GPUI 的平台提示 API：macOS / Windows 调用系统原生弹窗，
//! Linux 由 GPUI 的窗口内兜底渲染，避免自己维护一套更新对话框。

use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    AnyElement, App, Context, PromptButton, PromptLevel, WeakEntity, Window, div, prelude::*,
};

use super::Cam4uApp;
use crate::settings::UpdateChannel;
use crate::update::{
    AvailableUpdate, UpdateEvent, app_version, build_channel, restart, spawn_check, spawn_install,
    updates_enabled,
};
use rust_i18n::t;

/// 替换完成后留一点时间让界面显示“正在重启”。
const RESTART_DELAY: Duration = Duration::from_millis(800);

#[derive(Clone, Debug, Default)]
pub(crate) enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    Available,
    UpToDate,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Installed,
    CheckFailed,
    InstallFailed,
}

/// 用户在系统提示框里选中的动作。
#[derive(Clone, Debug)]
enum PromptAction {
    Dismiss,
    Install,
    Recheck,
    OpenUrl(String),
}

/// 一次待展示的系统提示框。
struct UpdatePrompt {
    level: PromptLevel,
    message: String,
    detail: Option<String>,
    answers: Vec<(PromptButton, PromptAction)>,
}

impl UpdatePrompt {
    fn notice(level: PromptLevel, message: String, detail: Option<String>) -> Self {
        Self {
            level,
            message,
            detail,
            answers: vec![(
                PromptButton::ok(t!("update.close").to_string()),
                PromptAction::Dismiss,
            )],
        }
    }
}

pub(crate) struct UpdateModel {
    pub status: UpdateStatus,
    pub info: Option<AvailableUpdate>,
    /// 用户选择的更新渠道；随应用设置持久化到 `settings.json`。
    pub channel: UpdateChannel,
    manual_check: bool,
    /// 下一次渲染后要展示的系统提示框，由事件处理或按钮点击入队。
    pending_prompt: Option<UpdatePrompt>,
    /// 系统提示框正在显示；避免重复弹出或覆盖当前交互。
    prompt_open: bool,
}

impl UpdateModel {
    pub(crate) fn new(saved_channel: Option<UpdateChannel>) -> Self {
        Self {
            status: UpdateStatus::default(),
            info: None,
            channel: saved_channel.unwrap_or_else(build_channel),
            manual_check: false,
            pending_prompt: None,
            prompt_open: false,
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        )
    }

    fn has_known_update(&self) -> bool {
        self.info.is_some() && !self.is_busy()
    }

    fn queue_prompt(&mut self, prompt: UpdatePrompt) {
        // 槽位只保留最新一条；若当前提示仍打开，等它结束后下一帧再展示。
        self.pending_prompt = Some(prompt);
    }
}

impl Cam4uApp {
    /// 启动时自动检查，或用户点“检查更新”时手动检查。
    pub(crate) fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update.is_busy() {
            return;
        }

        // 默认不让 debug 构建覆盖自己；需要联调时设置 CAM4U_UPDATE_DEV=1。
        if !updates_enabled() {
            if manual {
                let message = t!("update.dev_skip").to_string();
                log::warn!("update check skipped: {message}");
                self.update.status = UpdateStatus::CheckFailed;
                self.request_update_prompt(
                    UpdatePrompt::notice(PromptLevel::Warning, message, None),
                    cx,
                );
            }
            return;
        }

        self.update.manual_check = manual;
        self.update.status = UpdateStatus::Checking;
        cx.notify();

        let (tx, rx) = async_channel::bounded(64);
        spawn_check(tx, self.update.channel, manual);
        self.listen_for_update_events(rx, cx);
    }

    /// 更新渠道保存成功后提交运行态；由应用设置窗口调用。
    pub(crate) fn apply_update_channel(&mut self, channel: UpdateChannel) {
        self.update.channel = channel;
        self.update.info = None;
    }

    fn listen_for_update_events(&self, rx: Receiver<UpdateEvent>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this
                    .update(cx, |app, cx| app.handle_update_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn handle_update_event(&mut self, event: UpdateEvent, cx: &mut Context<Self>) {
        match event {
            UpdateEvent::Available(info) => {
                log::info!("update available: v{}", info.version);
                self.update.info = Some(info);
                self.update.status = UpdateStatus::Available;
                let manual = std::mem::take(&mut self.update.manual_check);
                if manual {
                    self.open_update_prompt(cx);
                }
            }
            UpdateEvent::UpToDate => {
                // 已经是最新版本时，之前缓存的可用版本信息就过期了。
                self.update.info = None;
                if std::mem::take(&mut self.update.manual_check) {
                    self.update.status = UpdateStatus::UpToDate;
                    self.request_update_prompt(
                        UpdatePrompt::notice(
                            PromptLevel::Info,
                            t!("update.up_to_date", version = app_version()).to_string(),
                            None,
                        ),
                        cx,
                    );
                } else {
                    self.update.status = UpdateStatus::Idle;
                }
            }
            UpdateEvent::CheckFailed(error) => {
                // 手动检查也要进日志，用户反馈问题时能看到完整原因。
                log::warn!("update check failed: {error}");
                if std::mem::take(&mut self.update.manual_check) {
                    self.update.status = UpdateStatus::CheckFailed;
                    let prompt = UpdatePrompt {
                        level: PromptLevel::Warning,
                        message: t!("update.check_failed").to_string(),
                        detail: Some(error),
                        answers: vec![
                            (
                                PromptButton::ok(t!("update.recheck").to_string()),
                                PromptAction::Recheck,
                            ),
                            (
                                PromptButton::new(t!("update.open_release_page").to_string()),
                                PromptAction::OpenUrl(
                                    self.update.channel.release_page_url().to_string(),
                                ),
                            ),
                            (
                                PromptButton::cancel(t!("update.close").to_string()),
                                PromptAction::Dismiss,
                            ),
                        ],
                    };
                    self.request_update_prompt(prompt, cx);
                } else {
                    // 自动检查失败不打扰用户，下次启动再试。
                    self.update.status = UpdateStatus::Idle;
                }
            }
            UpdateEvent::Progress { downloaded, total } => {
                self.update.status = UpdateStatus::Downloading { downloaded, total };
            }
            UpdateEvent::Installed => {
                log::info!("update installed; restarting cam4u");
                self.update.status = UpdateStatus::Installed;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RESTART_DELAY).await;
                    // restart() 成功时不会返回（Unix 用 exec，Windows 启动新进程后退出），
                    // 因此能走到这里的只有错误分支。
                    if let Err(error) = restart() {
                        log::error!("failed to restart after update: {error}");
                        let detail = t!("update.restart_failed", error = error).to_string();
                        let _ = this.update(cx, |app, cx| {
                            app.update.status = UpdateStatus::InstallFailed;
                            app.request_update_prompt(
                                UpdatePrompt::notice(
                                    PromptLevel::Critical,
                                    t!("update.restart_failed_title").to_string(),
                                    Some(detail),
                                ),
                                cx,
                            );
                        });
                    }
                })
                .detach();
                return;
            }
            UpdateEvent::InstallFailed(error) => {
                log::error!("update install failed: {error}");
                self.update.status = UpdateStatus::InstallFailed;
                self.request_update_prompt(install_failed_prompt(self, error), cx);
            }
        }

        cx.notify();
    }

    /// 打开“发现新版本”的确认提示框。
    pub(crate) fn open_update_prompt(&mut self, cx: &mut Context<Self>) {
        if self.update.is_busy() {
            return;
        }
        let Some(info) = self.update.info.as_ref() else {
            return;
        };
        let switching = self.update.channel != build_channel();
        let prompt = available_prompt(info, switching, self.update.channel);
        self.request_update_prompt(prompt, cx);
    }

    fn request_update_prompt(&mut self, prompt: UpdatePrompt, cx: &mut Context<Self>) {
        // 当前提示仍打开时保留最新请求，等 finish_update_prompt 释放槽位后
        // 在下一帧渲染中展示，避免并发检查/切换渠道的提示被静默丢弃。
        self.update.queue_prompt(prompt);
        cx.notify();
    }

    /// 在渲染后把排队的更新提示交给平台弹窗。
    ///
    /// 使用 `Window::defer`，避免在 `Render::render` 期间进入原生模态事件循环。
    pub(crate) fn flush_update_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update.prompt_open {
            return;
        }
        let Some(prompt) = self.update.pending_prompt.take() else {
            return;
        };
        self.update.prompt_open = true;
        let app = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            present_update_prompt(app, prompt, window, cx);
        });
    }

    fn finish_update_prompt(&mut self, action: PromptAction, cx: &mut Context<Self>) {
        self.update.prompt_open = false;
        match action {
            PromptAction::Dismiss => {}
            PromptAction::Install => {
                // 新操作会接管更新状态；旧的待展示提示已过期，避免下载中或
                // 重新检查时又弹出上一轮提示。
                self.update.pending_prompt = None;
                self.install_update(cx);
            }
            PromptAction::Recheck => {
                self.update.pending_prompt = None;
                self.start_update_check(true, cx);
            }
            PromptAction::OpenUrl(url) => cx.open_url(&url),
        }
        cx.notify();
    }

    fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update.is_busy() {
            return;
        }
        let Some(version) = self.update.info.as_ref().map(|info| info.version.clone()) else {
            return;
        };

        // 更新会重启应用，先让用户停止录像，避免丢帧或文件损坏。
        if self.recording_count() > 0 {
            self.request_update_prompt(
                UpdatePrompt::notice(
                    PromptLevel::Warning,
                    t!("update.cannot_update").to_string(),
                    Some(t!("update.stop_recording_first").to_string()),
                ),
                cx,
            );
            return;
        }

        self.update.status = UpdateStatus::Downloading {
            downloaded: 0,
            total: None,
        };
        cx.notify();

        // 精确安装用户看到的版本：跨渠道降级也走同一条路径，
        // 不再把 current_version 降到 0.0.0 让所有版本都显得“更新”。
        let (tx, rx) = async_channel::bounded(64);
        spawn_install(tx, self.update.channel, version);
        self.listen_for_update_events(rx, cx);
    }
}

fn available_prompt(
    info: &AvailableUpdate,
    switching: bool,
    channel: UpdateChannel,
) -> UpdatePrompt {
    let (message, detail) = if switching {
        (
            t!("update.channel_switch", channel = channel.label()).to_string(),
            t!(
                "update.channel_switch_detail",
                current = app_version(),
                latest = info.version
            )
            .to_string(),
        )
    } else {
        (
            t!("update.available", latest = info.version).to_string(),
            t!("update.current_version", current = app_version()).to_string(),
        )
    };

    let mut answers = vec![
        (
            PromptButton::ok(
                if switching {
                    t!("update.switch_and_update")
                } else {
                    t!("update.download_and_update")
                }
                .to_string(),
            ),
            PromptAction::Install,
        ),
        (
            PromptButton::cancel(t!("update.later").to_string()),
            PromptAction::Dismiss,
        ),
    ];
    // 更新说明仍指向该版本的 Release 页面，不额外维护 notes 文件。
    if let Some(url) = info.notes_url.clone() {
        answers.insert(
            1,
            (
                PromptButton::new(t!("update.view_changes").to_string()),
                PromptAction::OpenUrl(url),
            ),
        );
    }

    UpdatePrompt {
        level: PromptLevel::Info,
        message,
        detail: Some(detail),
        answers,
    }
}

fn install_failed_prompt(app: &Cam4uApp, error: String) -> UpdatePrompt {
    UpdatePrompt {
        level: PromptLevel::Critical,
        message: t!("update.failed").to_string(),
        detail: Some(error),
        answers: vec![
            (
                PromptButton::ok(t!("update.retry").to_string()),
                PromptAction::Install,
            ),
            (
                PromptButton::new(t!("update.open_release_page").to_string()),
                PromptAction::OpenUrl(app.update.channel.release_page_url().to_string()),
            ),
            (
                PromptButton::cancel(t!("update.close").to_string()),
                PromptAction::Dismiss,
            ),
        ],
    }
}

fn present_update_prompt(
    app: WeakEntity<Cam4uApp>,
    prompt: UpdatePrompt,
    window: &mut Window,
    cx: &mut App,
) {
    let labels: Vec<PromptButton> = prompt
        .answers
        .iter()
        .map(|(button, _)| button.clone())
        .collect();
    let actions: Vec<PromptAction> = prompt
        .answers
        .into_iter()
        .map(|(_, action)| action)
        .collect();
    let response = window.prompt(
        prompt.level,
        &prompt.message,
        prompt.detail.as_deref(),
        &labels,
        cx,
    );
    cx.spawn(async move |cx| {
        let action = response
            .await
            .ok()
            .and_then(|index| actions.get(index).cloned())
            .unwrap_or(PromptAction::Dismiss);
        let _ = app.update(cx, |app, cx| app.finish_update_prompt(action, cx));
    })
    .detach();
}

/// 侧栏左下角：版本号（手动检查）和检测到新版本时出现的更新按钮。
pub(crate) fn sidebar_update_controls(
    model: &UpdateModel,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let version_label = match &model.status {
        UpdateStatus::Checking => t!("update.checking").to_string(),
        UpdateStatus::Downloading { downloaded, total } => total
            .filter(|total| *total > 0)
            .map(|total| {
                let percent = ((*downloaded as f64 / total as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u32;
                t!("update.updating_percent", percent = percent).to_string()
            })
            .unwrap_or_else(|| t!("update.updating").to_string()),
        UpdateStatus::Installed => t!("update.restarting").to_string(),
        _ => format!("v{}", app_version()),
    };

    let has_known_update = model.has_known_update();
    let version_hint = if has_known_update {
        t!("update.view_update_button").to_string()
    } else if model.channel != build_channel() {
        t!(
            "update.check_button_channel_pending",
            installed = build_channel().label(),
            channel = model.channel.label()
        )
        .to_string()
    } else {
        t!(
            "update.check_button_channel",
            channel = model.channel.label()
        )
        .to_string()
    };
    // 长版本号在按钮内省略显示，tooltip 保留完整版本号，避免信息丢失。
    let version_tooltip = format!("v{}\n{version_hint}", app_version());

    let version_button = Button::new("check-updates")
        .text()
        .xsmall()
        // 版本号可能很长（例如 nightly 预发布）；允许收缩并在按钮内省略，
        // 避免把同一行的设置按钮挤出侧栏。完整版本号仍可通过 tooltip 查看。
        .flex_initial()
        .min_w_0()
        .label(version_label)
        .tooltip(version_tooltip)
        .disabled(model.is_busy())
        .on_click(cx.listener(|app, _, _, cx| {
            if app.update.has_known_update() {
                app.open_update_prompt(cx);
            } else {
                app.start_update_check(true, cx);
            }
        }));

    let update_button = model
        .info
        .as_ref()
        .filter(|_| has_known_update)
        .map(|info| {
            Button::new("update-available")
                .xsmall()
                .primary()
                .flex_none()
                .label(if model.channel != build_channel() {
                    t!("update.switch_button")
                } else {
                    t!("update.update_button")
                })
                .tooltip(t!("update.update_to", version = info.version))
                .on_click(cx.listener(|app, _, _, cx| app.open_update_prompt(cx)))
                .into_any_element()
        });

    div()
        .flex()
        .items_center()
        .min_w_0()
        .gap_2()
        .child(version_button)
        .when_some(update_button, |row, button| row.child(button))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_prompt_is_queued_while_another_is_open() {
        let mut model = UpdateModel::new(Some(UpdateChannel::Stable));
        model.prompt_open = true;

        model.queue_prompt(UpdatePrompt::notice(
            PromptLevel::Info,
            "first".to_string(),
            None,
        ));
        model.queue_prompt(UpdatePrompt::notice(
            PromptLevel::Warning,
            "second".to_string(),
            Some("detail".to_string()),
        ));

        let pending = model.pending_prompt.as_ref().expect("pending prompt");
        assert_eq!(pending.message, "second");
        assert_eq!(pending.detail.as_deref(), Some("detail"));
        assert!(model.prompt_open, "the active prompt keeps its slot");
    }
}
