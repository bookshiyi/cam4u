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
use crate::ui::metrics::format_bytes;
use crate::ui::theme;
use crate::update::{AvailableUpdate, UpdateEvent, manifest_url, spawn_check, spawn_install};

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

#[derive(Default)]
pub(crate) struct UpdateModel {
    pub status: UpdateStatus,
    pub info: Option<AvailableUpdate>,
    pub dialog_open: bool,
    manual_check: bool,
}

impl UpdateModel {
    fn is_busy(&self) -> bool {
        matches!(
            self.status,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        )
    }

    fn has_known_update(&self) -> bool {
        self.info.is_some() && !self.is_busy()
    }
}

impl Cam4uApp {
    /// 启动时自动检查，或用户点“检查更新”时手动检查。
    pub(crate) fn start_update_check(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.update.is_busy() {
            return;
        }

        // 默认不让 debug 构建覆盖自己；需要联调时设置 CAM4U_UPDATE_DEV=1。
        if cfg!(debug_assertions) && std::env::var_os("CAM4U_UPDATE_DEV").is_none() {
            if manual {
                let message = "开发构建不检查更新。设置 CAM4U_UPDATE_DEV=1 后可联调。";
                log::warn!("update check skipped: {message}");
                self.update.status = UpdateStatus::CheckFailed(message.to_string());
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
        spawn_check(tx, manifest_url(), !manual);
        self.listen_for_update_events(rx, cx);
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
                    let Err(error) = self_update::restart::restart();
                    log::error!("failed to restart after update: {error}");
                    let _ = this.update(cx, |app, cx| {
                        app.update.status = UpdateStatus::InstallFailed(format!(
                            "更新已完成，但自动重启失败：{error}。请手动重新打开 cam4u。"
                        ));
                        cx.notify();
                    });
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
        if matches!(
            self.update.status,
            UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        ) {
            return;
        }
        self.update.dialog_open = false;
        cx.notify();
    }

    pub(crate) fn install_update(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.update.status,
            UpdateStatus::Checking | UpdateStatus::Downloading { .. } | UpdateStatus::Installed
        ) {
            return;
        }
        if self.update.info.is_none() {
            return;
        }

        // 更新会重启应用，先让用户停止录像，避免丢帧或文件损坏。
        if self.recording_count() > 0 {
            self.update.status =
                UpdateStatus::InstallFailed("请先停止所有录像，再开始更新。".to_string());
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

        let (tx, rx) = async_channel::bounded(64);
        spawn_install(tx, manifest_url());
        self.listen_for_update_events(rx, cx);
    }
}

/// 侧栏左下角：版本号（手动检查）和检测到新版本时出现的更新按钮。
pub(crate) fn sidebar_update_controls(
    model: &UpdateModel,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let version_label = match &model.status {
        UpdateStatus::Checking => "检查更新中…".to_string(),
        UpdateStatus::Downloading { .. } => "正在更新…".to_string(),
        UpdateStatus::Installed => "正在重启…".to_string(),
        _ => format!("v{}", env!("CARGO_PKG_VERSION")),
    };

    let version_button = Button::new("check-updates")
        .text()
        .xsmall()
        .label(version_label)
        .tooltip("Check for updates")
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
        .filter(|_| model.has_known_update())
        .map(|info| {
            Button::new("update-available")
                .xsmall()
                .primary()
                .label("更新")
                .tooltip(format!("Update to v{}", info.version))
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

    let mut body = div().flex().flex_col().gap_2().min_w_0();
    let mut footer = div().flex().items_center().justify_end().gap_2();

    // 更新说明直接打开该版本的 Release 页面，不额外维护 notes 文件。
    if let Some(url) = notes_url.clone() {
        footer = footer.child(
            Button::new("update-notes")
                .xsmall()
                .label("查看更新内容")
                .on_click(cx.listener(move |_app, _, _, cx| cx.open_url(&url))),
        );
    }

    match &model.status {
        UpdateStatus::Checking => {
            body = body
                .child(Progress::new("update-progress").loading(true).w_full())
                .child(muted_text("正在检查更新…"));
            footer = footer.child(close_button(cx));
        }
        UpdateStatus::Available => {
            body = body
                .child(body_text(&format!(
                    "当前版本 v{}，新版本 v{}。",
                    env!("CARGO_PKG_VERSION"),
                    version
                )))
                .when_some(date, |element, date| {
                    element.child(muted_text(&format!("发布时间：{date}")))
                })
                .child(muted_text(
                    "更新内容请查看 Release 页面。点击更新后会下载、替换当前版本并自动重启。",
                ));
            footer = footer.child(close_button(cx)).child(
                Button::new("update-install")
                    .xsmall()
                    .primary()
                    .label("下载并更新")
                    .on_click(cx.listener(|app, _, _, cx| app.install_update(cx))),
            );
        }
        UpdateStatus::Downloading { downloaded, total } => {
            let percent = total
                .filter(|total| *total > 0)
                .map(|total| (*downloaded as f32 / total as f32) * 100.0)
                .unwrap_or(0.0);
            let progress_text = match total {
                Some(total) => format!(
                    "已下载 {} / {}",
                    format_bytes(*downloaded),
                    format_bytes(*total)
                ),
                None => format!("已下载 {}", format_bytes(*downloaded)),
            };
            let finished = total.is_some_and(|total| *downloaded >= total);

            body = body
                .child(if total.is_some() {
                    Progress::new("update-progress").value(percent).w_full()
                } else {
                    Progress::new("update-progress").loading(true).w_full()
                })
                .child(body_text(if finished {
                    "下载完成，正在校验并安装…"
                } else {
                    &progress_text
                }))
                .child(muted_text("下载完成后会自动安装并重启，请不要关闭应用。"));
        }
        UpdateStatus::Installed => {
            body = body
                .child(Progress::new("update-progress").loading(true).w_full())
                .child(body_text("更新完成，正在重启…"));
        }
        UpdateStatus::CheckFailed(error) => {
            body = body
                .child(body_text("检查更新失败"))
                .child(muted_text(error))
                .child(muted_text("可以重新检查，或稍后再试。"));
            footer = footer.child(close_button(cx)).child(
                Button::new("update-recheck")
                    .xsmall()
                    .primary()
                    .label("重新检查")
                    .on_click(cx.listener(|app, _, _, cx| app.start_update_check(true, cx))),
            );
        }
        UpdateStatus::InstallFailed(error) => {
            body = body
                .child(body_text("更新失败"))
                .child(muted_text(error))
                .child(muted_text(
                    "可以重试，或者打开 Release 页面手动下载对应平台的压缩包。",
                ));
            footer = footer.child(close_button(cx)).child(
                Button::new("update-retry")
                    .xsmall()
                    .primary()
                    .label("重试")
                    .on_click(cx.listener(|app, _, _, cx| app.install_update(cx))),
            );
        }
        UpdateStatus::UpToDate | UpdateStatus::Idle => {
            body = body.child(body_text(&format!(
                "当前已是最新版本 v{}。",
                env!("CARGO_PKG_VERSION")
            )));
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
                .gap_1()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("软件更新"),
                )
                .child(muted_text(&format!("cam4u {}", env!("CARGO_PKG_VERSION")))),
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

fn close_button(cx: &mut Context<Cam4uApp>) -> AnyElement {
    Button::new("update-close")
        .xsmall()
        .label("关闭")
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
