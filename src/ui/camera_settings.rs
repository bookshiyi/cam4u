//! 相机参数面板：格式选择 + nokhwa 相机控制。

use std::path::Path;

use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::{AnyElement, Context, SharedString, div, prelude::*, px};

use crate::app::Cam4uApp;
use crate::camera::ControlInfo;
use crate::ui::camera_tile::CameraTile;
use crate::ui::theme;

pub fn settings_view(tile: &CameraTile, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let device = tile.info.device.clone();

    div()
        .flex()
        .gap_3()
        .size_full()
        .child(div().flex_1().min_w_0().child(tile.render(cx, true)))
        .child(
            div()
                .w(px(380.0))
                .h_full()
                .flex()
                .flex_col()
                .rounded(px(theme::RADIUS))
                .border_1()
                .border_color(theme::border())
                .bg(theme::surface())
                .child(header(tile, cx))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .p_3()
                        .child(content(tile, &device, cx)),
                ),
        )
        .into_any_element()
}

fn header(tile: &CameraTile, cx: &mut Context<Cam4uApp>) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .p_3()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child("Camera settings"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .truncate()
                        .child(SharedString::from(tile.info.short_name().to_string())),
                ),
        )
        .child(
            Button::new("settings-close")
                .xsmall()
                .label("Close")
                .on_click(cx.listener(|app, _, _, cx| app.close_settings(cx))),
        )
        .into_any_element()
}

fn content(tile: &CameraTile, device: &Path, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let Some(capabilities) = tile.capabilities() else {
        return section_text("Waiting for camera capabilities…");
    };

    let mut element =
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(section_title("Format"))
            .child(
                div().flex().flex_col().gap_1().children(
                    capabilities
                        .formats
                        .iter()
                        .enumerate()
                        .map(|(index, format)| {
                            let device = device.to_path_buf();
                            let requested = *format;
                            let selected = requested == capabilities.current;
                            let mut button =
                                Button::new(format!("format-{}-{index}", device.display()))
                                    .xsmall()
                                    .label(format.to_string());

                            if selected {
                                button = button.primary();
                            }

                            button.on_click(cx.listener(move |app, _, _, cx| {
                                app.set_camera_format(&device, requested, cx);
                            }))
                        }),
                ),
            )
            .child(section_title("Controls"));

    if capabilities.controls.is_empty() {
        element = element.child(section_text("No adjustable controls"));
    } else {
        for control in &capabilities.controls {
            element = element.child(control_row(control, device, cx));
        }
    }

    element.into_any_element()
}

fn control_row(control: &ControlInfo, device: &Path, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let id = control.id;
    let decrease = control.adjust(false);
    let increase = control.adjust(true);
    let device = device.to_path_buf();

    let value = div()
        .min_w(px(48.0))
        .text_sm()
        .text_color(theme::text())
        .child(SharedString::from(control.value_label()));

    let row = div().flex().items_center().justify_between().gap_2().child(
        div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_sm()
            .child(SharedString::from(control.name.clone())),
    );

    let controls = if control.can_step() {
        let decrease_device = device.clone();
        let increase_device = device.clone();
        div()
            .flex()
            .items_center()
            .gap_1()
            .flex_none()
            .child(
                Button::new(format!("ctl-dec-{}-{id:?}", device.display()))
                    .xsmall()
                    .label("-")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(value) = decrease.clone() {
                            app.set_camera_control(&decrease_device, id, value, cx);
                        }
                    })),
            )
            .child(value)
            .child(
                Button::new(format!("ctl-inc-{}-{id:?}", device.display()))
                    .xsmall()
                    .label("+")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(value) = increase.clone() {
                            app.set_camera_control(&increase_device, id, value, cx);
                        }
                    })),
            )
    } else {
        div().flex_none().child(
            Button::new(format!("ctl-toggle-{}-{id:?}", device.display()))
                .xsmall()
                .label(control.value_label())
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(value) = increase.clone() {
                        app.set_camera_control(&device, id, value, cx);
                    }
                })),
        )
    };

    row.child(controls).into_any_element()
}

fn section_title(title: &'static str) -> AnyElement {
    div()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(title)
        .into_any_element()
}

fn section_text(text: &'static str) -> AnyElement {
    div()
        .text_sm()
        .text_color(theme::muted())
        .child(text)
        .into_any_element()
}
