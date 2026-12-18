//! 应用内更新：GPUI 状态、左下角入口和详情对话框。
//!
//! 清单获取、下载、校验、替换在 [`crate::update`]。

use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{AnyElement, Context, SharedString, div, prelude::*, px, rgba};

use super::Cam4uApp;
use crate::domain::error::Issue;
use crate::ui::theme;
use crate::update::{
    AvailableUpdate, UpdateChannel, UpdateEvent, app_version, build_channel, load_channel, restart,
    save_channel, spawn_check, spawn_install, updates_enabled,
};
use crate::util::format_bytes;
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
    CheckFailed(String),
    InstallFailed(String),
}

pub(crate) struct UpdateModel {
    pub status: UpdateStatus,
    pub info: Option<AvailableUpdate>,
    pub dialog_open: bool,
    /// 用户选择的更新渠道；持久化在配置目录，重启后保留。
    pub channel: UpdateChannel,
    manual_check: bool,
}

impl UpdateModel {
    pub(crate) fn new() -> Self {
        Self {
            status: UpdateStatus::default(),
            info: None,
            dialog_open: false,
            channel: load_channel(),
            manual_check: false,
        }
    }

    fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        )
    }

    fn has_known_update(&self) -> bool {
        self.info.is_some() && !self.is_busy()
    }

    /// 下载/安装期间不允许关闭对话框，避免用户误以为可以中断替换。
    fn dialog_locked(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        )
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
                self.update.status = UpdateStatus::CheckFailed(message);
                self.update.dialog_open = true;
                cx.notify();
            }
            return;
        }

        self.update.manual_check = manual;
        self.update.status = UpdateStatus::Checking;
        if manual {
            self.update.dialog_open = true;
        }
        cx.notify();

        let (tx, rx) = async_channel::bounded(64);
        spawn_check(tx, self.update.channel, manual);
        self.listen_for_update_events(rx, cx);
    }

    /// 切换更新渠道：保存选择，并立即按新渠道检查一次。
    ///
    /// 检查结果可能是一次“降级”（nightly → stable），所以不能用
    /// `is_update_available()` 把它过滤掉；真正安装时按清单里的版本号精确安装。
    pub(crate) fn set_update_channel(&mut self, channel: UpdateChannel, cx: &mut Context<Self>) {
        if self.update.channel == channel || self.update.is_busy() {
            return;
        }

        // debug 构建默认不检查更新，也不该改掉本机上正式版保存的渠道偏好。
        let save_result = if !updates_enabled() {
            log::debug!("update channel not persisted in debug build");
            Ok(())
        } else {
            save_channel(channel)
        };
        self.update.channel = channel;
        self.update.info = None;
        if let Err(error) = save_result {
            self.report_issue(Issue::warning(
                t!("update.channel_save_failed"),
                t!("update.channel_save_failed_detail", error = error),
            ));
        }
        // 手动检查会打开对话框，让用户看到目标渠道的版本号和“切换”说明。
        self.start_update_check(true, cx);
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
                if self.update.manual_check {
                    self.update.dialog_open = true;
                }
                self.update.manual_check = false;
            }
            UpdateEvent::UpToDate => {
                // 已经是最新版本时，之前缓存的可用版本信息就过期了。
                self.update.info = None;
                if self.update.manual_check {
                    self.update.status = UpdateStatus::UpToDate;
                    self.update.dialog_open = true;
                } else {
                    self.update.status = UpdateStatus::Idle;
                }
                self.update.manual_check = false;
            }
            UpdateEvent::CheckFailed(error) => {
                // 手动检查也要进日志，用户反馈问题时能看到完整原因。
                log::warn!("update check failed: {error}");
                if self.update.manual_check {
                    self.update.status = UpdateStatus::CheckFailed(error);
                    self.update.dialog_open = true;
                } else {
                    // 自动检查失败不打扰用户，下次启动再试。
                    self.update.status = UpdateStatus::Idle;
                }
                self.update.manual_check = false;
            }
            UpdateEvent::Progress { downloaded, total } => {
                self.update.status = UpdateStatus::Downloading { downloaded, total };
            }
            UpdateEvent::Installed => {
                log::info!("update installed; restarting cam4u");
                self.update.status = UpdateStatus::Installed;
                self.update.dialog_open = true;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(RESTART_DELAY).await;
                    // restart() 成功时不会返回（Unix 用 exec，Windows 启动新进程后退出），
                    // 因此能走到这里的只有错误分支。
                    if let Err(error) = restart() {
                        log::error!("failed to restart after update: {error}");
                        let _ = this.update(cx, |app, cx| {
                            app.update.status = UpdateStatus::InstallFailed(
                                t!("update.restart_failed", error = error).to_string(),
                            );
                            cx.notify();
                        });
                    }
                })
                .detach();
                return;
            }
            UpdateEvent::InstallFailed(error) => {
                log::error!("update install failed: {error}");
                self.update.status = UpdateStatus::InstallFailed(error);
                self.update.dialog_open = true;
            }
        }

        cx.notify();
    }

    pub(crate) fn open_update_dialog(&mut self, cx: &mut Context<Self>) {
        if self.update.info.is_some() {
            self.update.dialog_open = true;
            cx.notify();
        }
    }

    pub(crate) fn close_update_dialog(&mut self, cx: &mut Context<Self>) {
        if self.update.dialog_locked() {
            return;
        }
        self.update.dialog_open = false;
        cx.notify();
    }

    pub(crate) fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update.is_busy() {
            return;
        }
        let Some(version) = self.update.info.as_ref().map(|info| info.version.clone()) else {
            return;
        };

        // 更新会重启应用，先让用户停止录像，避免丢帧或文件损坏。
        if self.recording_count() > 0 {
            self.update.status =
                UpdateStatus::InstallFailed(t!("update.stop_recording_first").to_string());
            self.update.dialog_open = true;
            cx.notify();
            return;
        }

        self.update.status = UpdateStatus::Downloading {
            downloaded: 0,
            total: None,
        };
        self.update.dialog_open = true;
        cx.notify();

        // 精确安装用户看到的版本：跨渠道降级也走同一条路径，
        // 不再把 current_version 降到 0.0.0 让所有版本都显得“更新”。
        let (tx, rx) = async_channel::bounded(64);
        spawn_install(tx, self.update.channel, version);
        self.listen_for_update_events(rx, cx);
    }
}

/// 侧栏左下角：版本号（手动检查）和检测到新版本时出现的更新按钮。
pub(crate) fn sidebar_update_controls(
    model: &UpdateModel,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let version_label = match &model.status {
        UpdateStatus::Checking => t!("update.checking").to_string(),
        UpdateStatus::Downloading { .. } => t!("update.updating").to_string(),
        UpdateStatus::Installed => t!("update.restarting").to_string(),
        _ => format!("v{}", app_version()),
    };

    let has_known_update = model.has_known_update();
    let version_tooltip = if has_known_update {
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

    let version_button = Button::new("check-updates")
        .text()
        .xsmall()
        .label(version_label)
        .tooltip(version_tooltip)
        .disabled(model.is_busy())
        .on_click(cx.listener(|app, _, _, cx| {
            if app.update.has_known_update() {
                app.open_update_dialog(cx);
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
                .label(if model.channel != build_channel() {
                    t!("update.switch_button")
                } else {
                    t!("update.update_button")
                })
                .tooltip(t!("update.update_to", version = info.version))
                .on_click(cx.listener(|app, _, _, cx| app.open_update_dialog(cx)))
                .into_any_element()
        });

    div()
        .flex()
        .items_center()
        .gap_2()
        .child(version_button)
        .when_some(update_button, |row, button| row.child(button))
        .into_any_element()
}

/// 更新对话框：查看版本信息、打开 Release 页面、确认下载、显示进度。
pub(crate) fn update_dialog(model: &UpdateModel, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let info = model.info.as_ref();
    let version = info.map(|info| info.version.as_str()).unwrap_or_default();
    let date = info.and_then(|info| info.date.as_deref());
    let notes_url = info.and_then(|info| info.notes_url.clone());
    // 跨渠道安装时版本可能降低或不变，文案和行为都要按“切换”处理。
    let switching = model.channel != build_channel();

    let mut body = div().flex().flex_col().gap_2().min_w_0();
    let mut footer = div().flex().items_center().justify_end().gap_2();

    // 更新说明直接打开该版本的 Release 页面，不额外维护 notes 文件。
    if let Some(url) = notes_url.clone() {
        footer = footer.child(
            Button::new("update-notes")
                .xsmall()
                .label(t!("update.view_changes"))
                .on_click(cx.listener(move |_app, _, _, cx| cx.open_url(&url))),
        );
    }

    match &model.status {
        UpdateStatus::Checking => {
            body = body
                .child(Progress::new("update-progress").loading(true).w_full())
                .child(muted_text(&t!("update.checking_long")));
            footer = footer.child(close_button(cx));
        }
        UpdateStatus::Available => {
            body = body
                .child(body_text(&if switching {
                    t!(
                        "update.channel_switch",
                        current = app_version(),
                        latest = version,
                        channel = model.channel.label()
                    )
                    .to_string()
                } else {
                    t!(
                        "update.available",
                        current = app_version(),
                        latest = version
                    )
                    .to_string()
                }))
                .when_some(date, |element, date| {
                    element.child(muted_text(&t!("update.published_at", date = date)))
                })
                .child(muted_text(&if switching {
                    t!("update.channel_switch_hint").to_string()
                } else {
                    t!("update.release_hint").to_string()
                }));
            footer = footer.child(close_button(cx)).child(
                Button::new("update-install")
                    .xsmall()
                    .primary()
                    .label(if switching {
                        t!("update.switch_and_update").to_string()
                    } else {
                        t!("update.download_and_update").to_string()
                    })
                    .on_click(cx.listener(|app, _, _, cx| app.install_update(cx))),
            );
        }
        UpdateStatus::Downloading { downloaded, total } => {
            let percent = total
                .filter(|total| *total > 0)
                .map(|total| (*downloaded as f32 / total as f32) * 100.0)
                .unwrap_or(0.0);
            let progress_text = match total {
                Some(total) => t!(
                    "update.downloaded_of",
                    done = format_bytes(*downloaded),
                    total = format_bytes(*total)
                )
                .to_string(),
                None => t!("update.downloaded", done = format_bytes(*downloaded)).to_string(),
            };
            let finished = total.is_some_and(|total| *downloaded >= total);
            let status_text = if finished {
                t!("update.download_done").to_string()
            } else {
                progress_text
            };

            body = body
                .child(if total.is_some() {
                    Progress::new("update-progress").value(percent).w_full()
                } else {
                    Progress::new("update-progress").loading(true).w_full()
                })
                .child(body_text(&status_text))
                .child(muted_text(&t!("update.download_hint")));
        }
        UpdateStatus::Installed => {
            body = body
                .child(Progress::new("update-progress").loading(true).w_full())
                .child(body_text(&t!("update.updated_restarting")));
        }
        UpdateStatus::CheckFailed(error) => {
            body = body
                .child(body_text(&t!("update.check_failed")))
                .child(muted_text(error))
                .child(muted_text(&t!(
                    "update.current_channel",
                    channel = model.channel.label()
                )))
                .child(muted_text(&t!("update.check_failed_hint")));
            if notes_url.is_none() {
                footer = footer.child(release_page_button(model.channel, cx));
            }
            footer = footer.child(close_button(cx)).child(
                Button::new("update-recheck")
                    .xsmall()
                    .primary()
                    .label(t!("update.recheck"))
                    .on_click(cx.listener(|app, _, _, cx| app.start_update_check(true, cx))),
            );
        }
        UpdateStatus::InstallFailed(error) => {
            body = body
                .child(body_text(&t!("update.failed")))
                .child(muted_text(error))
                .child(muted_text(&t!("update.failed_hint")));
            if notes_url.is_none() {
                footer = footer.child(release_page_button(model.channel, cx));
            }
            footer = footer.child(close_button(cx)).child(
                Button::new("update-retry")
                    .xsmall()
                    .primary()
                    .label(t!("update.retry"))
                    .on_click(cx.listener(|app, _, _, cx| app.install_update(cx))),
            );
        }
        UpdateStatus::UpToDate | UpdateStatus::Idle => {
            body = body.child(body_text(&t!("update.up_to_date", version = app_version())));
            footer = footer.child(close_button(cx));
        }
    }

    let card = div()
        .w(px(560.0))
        .max_w_full()
        .flex()
        .flex_col()
        .gap_4()
        .p_5()
        .rounded(px(theme::RADIUS))
        .border_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap_2()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(t!("update.title").to_string()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(muted_text(&format!("cam4u {}", app_version())))
                        .child(channel_selector(model, cx)),
                ),
        )
        .child(body)
        .child(footer);

    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .bg(rgba(0x000000AA))
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .child(card)
        .into_any_element()
}

/// 渠道切换：两个小按钮，当前渠道高亮。下载/安装期间禁用。
fn channel_selector(model: &UpdateModel, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let mut row = div().flex().items_center().gap_1();
    for (channel, id, tooltip) in [
        (
            UpdateChannel::Stable,
            "update-channel-stable",
            t!("update.channel_stable_hint"),
        ),
        (
            UpdateChannel::Nightly,
            "update-channel-nightly",
            t!("update.channel_nightly_hint"),
        ),
    ] {
        let mut button = Button::new(id)
            .xsmall()
            .label(channel.label())
            .tooltip(tooltip);
        if model.channel == channel {
            button = button.primary();
        }
        row = row.child(button.disabled(model.is_busy()).on_click(cx.listener(
            move |app, _, _, cx| {
                app.set_update_channel(channel, cx);
            },
        )));
    }
    row.into_any_element()
}

fn release_page_button(channel: UpdateChannel, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let url = channel.release_page_url();
    Button::new("update-release-page")
        .xsmall()
        .label(t!("update.open_release_page"))
        .on_click(cx.listener(move |_app, _, _, cx| cx.open_url(url)))
        .into_any_element()
}

fn close_button(cx: &mut Context<Cam4uApp>) -> AnyElement {
    Button::new("update-close")
        .xsmall()
        .label(t!("update.close"))
        .on_click(cx.listener(|app, _, _, cx| app.close_update_dialog(cx)))
        .into_any_element()
}

fn body_text(value: &str) -> AnyElement {
    div()
        .text_sm()
        .child(SharedString::from(value.to_string()))
        .into_any_element()
}

fn muted_text(value: &str) -> AnyElement {
    div()
        .text_xs()
        .text_color(theme::muted())
        .child(SharedString::from(value.to_string()))
        .into_any_element()
}
