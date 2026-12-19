//! 应用级设置窗口：Webhook 区域（总开关 / URL / 测试服务 / 完整画面）与更新渠道。

use gpui_kit::component::Disableable as _;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::switch::Switch;
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, Render, Subscription, WeakEntity, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use chrono::{DateTime, Local};

use super::Cam4uApp;
use super::notices;
use super::scan_pipeline::{ScanPipeline, WebhookConfigChange};
use crate::domain::camera::CameraId;
use crate::settings::{
    SaveSettingsError, UpdateChannel, WebhookUrlError, load_settings, redact_webhook_url,
    save_app_settings, save_settings, settings_path,
};
use crate::test_service::TestService;
use crate::ui::theme;
use rust_i18n::t;

pub(crate) struct TestServiceEndpoints {
    pub(crate) page_url: String,
    pub(crate) hook_url: String,
}

fn webhook_runtime_needs_retry(scan: &ScanPipeline) -> bool {
    scan.webhook_enabled() && !scan.webhook_url().is_empty() && !scan.webhook_running()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppSettingsDraft {
    webhook_enabled: bool,
    webhook_url: String,
    include_scan_image: bool,
    channel: UpdateChannel,
}

/// 设置窗口内容；输入框、开关和单选变化都会即时刷新“应用”按钮的可用状态。
struct AppSettingsView {
    input: Entity<InputState>,
    _input_subscription: Subscription,
    initial: AppSettingsDraft,
    webhook_enabled: bool,
    include_scan_image: bool,
    channel: UpdateChannel,
    /// 启动时 Webhook 发送线程失败后，允许用未改动的内容再次点击“应用”重试。
    needs_retry: bool,
    app: WeakEntity<Cam4uApp>,
}

impl AppSettingsView {
    fn new(
        app: WeakEntity<Cam4uApp>,
        initial: AppSettingsDraft,
        needs_retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("app_settings.webhook_placeholder").to_string())
                .default_value(initial.webhook_url.clone())
        });
        let input_subscription = cx.subscribe(&input, |_view, _input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            input,
            _input_subscription: input_subscription,
            webhook_enabled: initial.webhook_enabled,
            include_scan_image: initial.include_scan_image,
            channel: initial.channel,
            initial,
            needs_retry,
            app,
        }
    }

    fn current_draft(&self, cx: &App) -> AppSettingsDraft {
        AppSettingsDraft {
            webhook_enabled: self.webhook_enabled,
            webhook_url: self.input.read(cx).value().to_string(),
            include_scan_image: self.include_scan_image,
            channel: self.channel,
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        let draft = self.current_draft(cx);
        let runtime_inactive = self
            .app
            .upgrade()
            .is_some_and(|app| webhook_runtime_needs_retry(&app.read(cx).scan));
        draft != self.initial
            || ((self.needs_retry || runtime_inactive)
                && draft.webhook_enabled
                && !draft.webhook_url.trim().is_empty())
    }

    fn open_test_service(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.app.update(cx, |app, _| app.ensure_test_service()) {
            Ok(Ok(endpoints)) => {
                self.input.update(cx, |state, cx| {
                    state.set_value(endpoints.hook_url, window, cx)
                });
                cx.open_url(&endpoints.page_url);
                cx.notify();
            }
            Ok(Err(message)) => {
                notices::warning(message).push(window, cx);
            }
            Err(_) => window.remove_window(),
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.current_draft(cx);
        let result = self.app.update(cx, |app, cx| {
            app.save_app_preferences(
                &draft.webhook_url,
                draft.webhook_enabled,
                draft.include_scan_image,
                draft.channel,
                cx,
            )
        });
        match result {
            Ok(Ok(saved_url)) => {
                self.input.update(cx, |state, cx| {
                    state.set_value(saved_url.clone(), window, cx)
                });
                self.initial = AppSettingsDraft {
                    webhook_url: saved_url,
                    ..draft
                };
                self.needs_retry = false;
                cx.notify();
            }
            Ok(Err(message)) => {
                notices::warning(message).push(window, cx);
            }
            Err(_) => window.remove_window(),
        }
    }
}

impl Render for AppSettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.is_dirty(cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::window_bg())
            .text_color(theme::text())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(self.webhook_section(cx))
                    .child(self.update_channel_section(cx)),
            )
            .child(
                div().flex().justify_end().px_4().pb_4().child(
                    Button::new("app-settings-apply")
                        .xsmall()
                        .primary()
                        .label(t!("app_settings.apply"))
                        .disabled(!dirty)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.apply(window, cx);
                        })),
                ),
            )
    }
}

impl AppSettingsView {
    fn section_card(&self) -> gpui_kit::Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(px(theme::RADIUS))
            .border_1()
            .border_color(theme::border())
            .bg(theme::surface())
    }

    fn webhook_section(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let webhook_label = t!("app_settings.webhook_label").to_string();
        let include_image_label = t!("app_settings.include_image").to_string();
        let include_image_tooltip = t!("app_settings.include_image_tooltip").to_string();

        self.section_card()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(webhook_label.clone()),
                    )
                    .child(
                        Switch::new("app-settings-webhook-enabled")
                            .xsmall()
                            .checked(self.webhook_enabled)
                            .accessibility_label(webhook_label)
                            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                view.webhook_enabled = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(Input::new(&self.input).cleanable(true)),
                            )
                            .child(
                                Button::new("app-settings-test-service")
                                    .xsmall()
                                    .outline()
                                    .label(t!("app_settings.test_service_open"))
                                    .tooltip(t!("app_settings.test_service_tooltip"))
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.open_test_service(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(t!("app_settings.test_service_hint").to_string()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(div().text_sm().child(include_image_label.clone()))
                    .child(
                        Switch::new("app-settings-include-image")
                            .xsmall()
                            .checked(self.include_scan_image)
                            .accessibility_label(include_image_label)
                            .tooltip(include_image_tooltip)
                            .on_click(cx.listener(|view, checked: &bool, _, cx| {
                                view.include_scan_image = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    fn update_channel_section(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let selected = match self.channel {
            UpdateChannel::Stable => 0,
            UpdateChannel::Nightly => 1,
        };
        self.section_card()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(t!("app_settings.update_channel_label").to_string()),
            )
            .child(
                RadioGroup::horizontal("app-settings-update-channel")
                    .selected_index(Some(selected))
                    .on_change(cx.listener(|view, index: &usize, _, cx| {
                        let channel = if *index == 0 {
                            UpdateChannel::Stable
                        } else {
                            UpdateChannel::Nightly
                        };
                        if view.channel != channel {
                            view.channel = channel;
                            cx.notify();
                        }
                    }))
                    .child(
                        Radio::new("app-settings-update-channel-stable")
                            .xsmall()
                            .label(UpdateChannel::Stable.label())
                            .tooltip(t!("update.channel_stable_hint")),
                    )
                    .child(
                        Radio::new("app-settings-update-channel-nightly")
                            .xsmall()
                            .label(UpdateChannel::Nightly.label())
                            .tooltip(t!("update.channel_nightly_hint")),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(t!("app_settings.update_channel_hint").to_string()),
            )
            .into_any_element()
    }
}

impl Cam4uApp {
    /// 打开独立的原生应用设置窗口；重复打开时激活已有窗口。
    pub(crate) fn open_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.main_window_handle = Some(window.window_handle());
        if let Some(handle) = self.app_settings_window {
            if cx.windows().contains(&handle) {
                let _ = cx.update_window(handle, |_, window, _| window.activate_window());
                return;
            }
            self.app_settings_window = None;
        }
        if self.app_settings_opening {
            return;
        }

        let initial = AppSettingsDraft {
            webhook_enabled: self.scan.webhook_enabled(),
            webhook_url: self.scan.webhook_url().to_string(),
            include_scan_image: self.scan.include_scan_image(),
            channel: self.update.channel,
        };
        let needs_retry = webhook_runtime_needs_retry(&self.scan);
        self.app_settings_opening = true;
        let app = cx.entity().downgrade();
        let title = t!("app_settings.title").to_string();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(560.0), px(400.0)), cx)),
            window_min_size: Some(size(px(460.0), px(300.0))),
            app_id: Some("cam4u".to_string()),
            ..Default::default()
        };
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title(&title);
            cx.new(|cx| AppSettingsView::new(app, initial, needs_retry, window, cx))
        });
        cx.spawn(async move |this, cx| match opened.await {
            Ok((handle, _view)) => {
                let _ = this.update(cx, |app, _| {
                    app.app_settings_opening = false;
                    app.app_settings_window = Some(handle);
                });
            }
            Err(error) => {
                log::error!("app settings: could not open window: {error}");
                let _ = this.update(cx, |app, _| app.app_settings_opening = false);
            }
        })
        .detach();
    }

    /// 启动（或复用已启动的）本机测试服务，返回页面和 Webhook 地址。
    fn ensure_test_service(&mut self) -> Result<TestServiceEndpoints, String> {
        if self.test_service.is_none() {
            let service = TestService::start().map_err(|error| {
                t!("app_settings.test_service_failed", error = error).to_string()
            })?;
            log::info!("test webhook service started: {}", service.base_url());
            self.test_service = Some(service);
        }
        let service = self
            .test_service
            .as_ref()
            .expect("test service was just ensured");
        Ok(TestServiceEndpoints {
            page_url: service.base_url().to_string(),
            hook_url: service.hook_url(),
        })
    }

    /// 校验并持久化应用设置；Webhook 配置成功后提交运行态，失败时回滚设置文件。
    /// 返回规范化后的 Webhook URL，供设置窗口同步输入框与“应用”按钮状态。
    fn save_app_preferences(
        &mut self,
        input: &str,
        webhook_enabled: bool,
        include_scan_image: bool,
        channel: UpdateChannel,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let channel_changed = channel != self.update.channel;
        if channel_changed && self.update.is_busy() {
            return Err(t!("app_settings.update_channel_busy").to_string());
        }
        let cameras = self.active_camera_ids();
        let change = persist_webhook_settings(
            &settings_path(),
            &mut self.scan,
            input,
            webhook_enabled,
            include_scan_image,
            channel_changed.then_some(channel),
            &cameras,
            Local::now(),
        )?;

        let normalized_url = self.scan.webhook_url().to_string();
        let image = self.scan.include_scan_image();
        let enabled = self.scan.webhook_enabled();
        if !enabled && (change.enabled_changed || change.url_changed) {
            log::info!(
                "app settings: webhook disabled (url_changed={}, include_scan_image={})",
                change.url_changed,
                image
            );
        } else if change.url_changed {
            log::info!(
                "app settings: webhook target updated ({}) (include_scan_image={})",
                redact_webhook_url(&normalized_url),
                image
            );
        } else if change.enabled_changed || change.activated {
            log::info!(
                "app settings: webhook activated ({}) (include_scan_image={})",
                redact_webhook_url(&normalized_url),
                image
            );
        } else if change.image_changed {
            log::info!("app settings: include_scan_image={image}");
        }

        if channel_changed {
            self.apply_update_channel(channel);
            log::info!("app settings: update channel={}", channel.key());
            // 切换渠道后按新渠道手动检查一次，让用户看到目标版本并确认安装。
            self.start_update_check(true, cx);
            // 更新对话框渲染在主窗口里；把主窗口带到前台，避免提示被设置窗口遮挡。
            if let Some(handle) = self.main_window_handle
                && cx.windows().contains(&handle)
            {
                let _ = cx.update_window(handle, |_, window, _| window.activate_window());
            }
        }
        Ok(normalized_url)
    }
}

#[allow(clippy::too_many_arguments)]
fn persist_webhook_settings(
    path: &Path,
    pipeline: &mut ScanPipeline,
    input: &str,
    webhook_enabled: bool,
    include_scan_image: bool,
    update_channel: Option<UpdateChannel>,
    cameras: &BTreeSet<CameraId>,
    at: DateTime<Local>,
) -> Result<WebhookConfigChange, String> {
    persist_webhook_settings_with(
        path,
        pipeline,
        input,
        webhook_enabled,
        include_scan_image,
        update_channel,
        cameras,
        at,
        ScanPipeline::configure_webhook,
    )
}

#[allow(clippy::too_many_arguments)]
fn persist_webhook_settings_with(
    path: &Path,
    pipeline: &mut ScanPipeline,
    input: &str,
    webhook_enabled: bool,
    include_scan_image: bool,
    update_channel: Option<UpdateChannel>,
    cameras: &BTreeSet<CameraId>,
    at: DateTime<Local>,
    configure: impl FnOnce(
        &mut ScanPipeline,
        &str,
        bool,
        bool,
        &BTreeSet<CameraId>,
        DateTime<Local>,
    ) -> io::Result<WebhookConfigChange>,
) -> Result<WebhookConfigChange, String> {
    let previous_enabled = pipeline.webhook_enabled();
    let previous_url = pipeline.webhook_url().to_string();
    let previous_image = pipeline.include_scan_image();
    // 从磁盘读取旧设置，保留同一文件里的更新渠道偏好。
    let mut previous = load_settings(path);
    previous.webhook_enabled = previous_enabled;
    previous.webhook_url = previous_url;
    previous.include_scan_image = previous_image;
    let mut current = previous.clone();
    if let Some(channel) = update_channel {
        current.update_channel = Some(channel);
    }
    let persisted = save_app_settings(
        path,
        &mut current,
        webhook_enabled,
        input,
        include_scan_image,
    )
    .map_err(|error| match error {
        SaveSettingsError::InvalidUrl(WebhookUrlError::Empty) => {
            t!("app_settings.webhook_url_required").to_string()
        }
        SaveSettingsError::InvalidUrl(_) => t!("app_settings.invalid_url").to_string(),
        SaveSettingsError::Io(error) => t!("app_settings.save_failed", error = error).to_string(),
    })?;

    match configure(
        pipeline,
        &persisted.webhook_url,
        persisted.webhook_enabled,
        persisted.include_scan_image,
        cameras,
        at,
    ) {
        Ok(change) => Ok(change),
        Err(error) => {
            // 运行态仍保持旧配置；尽量把已写入的设置文件也恢复为旧配置。
            let mut message = t!("app_settings.webhook_restart_failed", error = error).to_string();
            if let Err(restore) = save_settings(path, &previous) {
                log::warn!(
                    "app settings: could not restore settings after webhook failure: {restore}"
                );
                message.push(' ');
                message
                    .push_str(t!("app_settings.webhook_restore_failed", error = restore).as_ref());
            }
            Err(message)
        }
    }
}

#[cfg(test)]
mod tests;
