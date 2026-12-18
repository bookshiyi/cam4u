//! 应用级设置对话框：扫码 Webhook URL、测试服务入口与扫码画面开关。

use gpui_kit::component::Sizable;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use chrono::{DateTime, Local};
use gpui_kit::{Context, Entity, IntoElement, Render, Window, div, prelude::*, px};

use super::Cam4uApp;
use super::scan_pipeline::{ScanPipeline, WebhookConfigChange};
use crate::domain::camera::CameraId;
use crate::settings::{
    AppSettings, SaveSettingsError, redact_webhook_url, save_app_settings, save_settings,
    settings_path,
};
use crate::test_service::TestService;
use crate::ui::theme;
use rust_i18n::t;

pub(crate) struct TestServiceEndpoints {
    pub(crate) page_url: String,
    pub(crate) hook_url: String,
}

/// 设置对话框里需要随点击即时更新（Switch 状态、输入框回填）的内容。
struct AppSettingsForm {
    input: Entity<InputState>,
    include_scan_image: bool,
    app: Entity<Cam4uApp>,
}

impl AppSettingsForm {
    fn open_test_service(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.app.update(cx, |app, _| app.ensure_test_service()) {
            Ok(endpoints) => {
                self.input.update(cx, |state, cx| {
                    state.set_value(endpoints.hook_url, window, cx)
                });
                cx.open_url(&endpoints.page_url);
            }
            Err(message) => {
                window.push_notification(Notification::warning(message), cx);
            }
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.input.read(cx).value().to_string();
        let include_scan_image = self.include_scan_image;
        match self.app.update(cx, |app, _| {
            app.save_webhook_settings(&url, include_scan_image)
        }) {
            Ok(()) => window.close_dialog(cx),
            Err(message) => {
                window.push_notification(Notification::warning(message), cx);
            }
        }
    }
}

impl Render for AppSettingsForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .text_sm()
                    .child(t!("app_settings.webhook_label").to_string()),
            )
            .child(Input::new(&self.input).cleanable(true))
            .child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(t!("app_settings.webhook_hint").to_string()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("app-settings-test-service")
                            .xsmall()
                            .outline()
                            .label(t!("app_settings.test_service_open"))
                            .tooltip(t!("app_settings.test_service_tooltip"))
                            .on_click(cx.listener(|form, _, window, cx| {
                                form.open_test_service(window, cx);
                            })),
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
                    .flex_col()
                    .gap_1()
                    .child(
                        Switch::new("app-settings-include-image")
                            .xsmall()
                            .checked(self.include_scan_image)
                            .label(t!("app_settings.include_image").to_string())
                            .tooltip(t!("app_settings.include_image_tooltip"))
                            .on_click(cx.listener(|form, checked: &bool, _, cx| {
                                form.include_scan_image = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(t!("app_settings.include_image_hint").to_string()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("app-settings-cancel")
                            .xsmall()
                            .label(t!("app_settings.cancel"))
                            .on_click(|_, window, cx| {
                                window.close_dialog(cx);
                            }),
                    )
                    .child(
                        Button::new("app-settings-save")
                            .xsmall()
                            .primary()
                            .label(t!("app_settings.save"))
                            .on_click(cx.listener(|form, _, window, cx| form.save(window, cx))),
                    ),
            )
    }
}

impl Cam4uApp {
    /// 打开应用级设置对话框；输入框每次打开时填入当前已保存的 URL。
    pub(crate) fn open_app_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("app_settings.webhook_placeholder").to_string())
                .default_value(self.scan.webhook_url().to_string())
        });
        let app = cx.entity();
        let form = cx.new(|_| AppSettingsForm {
            input,
            include_scan_image: self.scan.include_scan_image(),
            app,
        });
        let form_for_builder = form.clone();

        window.open_dialog(cx, move |dialog: Dialog, _window, _cx| {
            dialog
                .title(t!("app_settings.title").to_string())
                .w(px(500.0))
                .child(form_for_builder.clone())
        });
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

    /// 校验并持久化 Webhook 设置；发送器配置成功后提交运行态，失败时回滚设置文件。
    fn save_webhook_settings(
        &mut self,
        input: &str,
        include_scan_image: bool,
    ) -> Result<(), String> {
        let cameras = self.active_camera_ids();
        let change = persist_webhook_settings(
            &settings_path(),
            &mut self.scan,
            input,
            include_scan_image,
            &cameras,
            Local::now(),
        )?;

        let url = self.scan.webhook_url();
        let image = self.scan.include_scan_image();
        if change.url_changed {
            log::info!(
                "app settings: webhook {} (include_scan_image={})",
                if url.is_empty() {
                    "disabled".to_string()
                } else {
                    format!("target updated ({})", redact_webhook_url(url))
                },
                image
            );
        } else if change.image_changed {
            log::info!("app settings: include_scan_image={image}");
        } else if change.activated {
            log::info!(
                "app settings: webhook activated ({})",
                redact_webhook_url(url)
            );
        }
        Ok(())
    }
}

fn persist_webhook_settings(
    path: &Path,
    pipeline: &mut ScanPipeline,
    input: &str,
    include_scan_image: bool,
    cameras: &BTreeSet<CameraId>,
    at: DateTime<Local>,
) -> Result<WebhookConfigChange, String> {
    persist_webhook_settings_with(
        path,
        pipeline,
        input,
        include_scan_image,
        cameras,
        at,
        ScanPipeline::configure_webhook,
    )
}

fn persist_webhook_settings_with(
    path: &Path,
    pipeline: &mut ScanPipeline,
    input: &str,
    include_scan_image: bool,
    cameras: &BTreeSet<CameraId>,
    at: DateTime<Local>,
    configure: impl FnOnce(
        &mut ScanPipeline,
        &str,
        bool,
        &BTreeSet<CameraId>,
        DateTime<Local>,
    ) -> io::Result<WebhookConfigChange>,
) -> Result<WebhookConfigChange, String> {
    let previous_url = pipeline.webhook_url().to_string();
    let previous_image = pipeline.include_scan_image();
    let mut current = AppSettings {
        webhook_url: previous_url.clone(),
        include_scan_image: previous_image,
    };
    let persisted =
        save_app_settings(path, &mut current, input, include_scan_image).map_err(|error| {
            match error {
                SaveSettingsError::InvalidUrl(_) => t!("app_settings.invalid_url").to_string(),
                SaveSettingsError::Io(error) => {
                    t!("app_settings.save_failed", error = error).to_string()
                }
            }
        })?;

    match configure(
        pipeline,
        &persisted.webhook_url,
        persisted.include_scan_image,
        cameras,
        at,
    ) {
        Ok(change) => Ok(change),
        Err(error) => {
            // 运行态仍保持旧配置；尽量把已写入的设置文件也恢复为旧配置。
            let previous = AppSettings {
                webhook_url: previous_url,
                include_scan_image: previous_image,
            };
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
