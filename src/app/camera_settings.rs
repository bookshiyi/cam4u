//! 相机参数面板：格式选择 + nokhwa 相机控制。

use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::{AnyElement, Context, Entity, SharedString, div, prelude::*, px};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use crate::domain::camera::{CameraId, StreamFormat};
use crate::domain::control::ControlInfo;
use crate::ui::theme;

pub fn settings_view(tile: &CameraTile, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let device = tile.info.id.clone();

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

fn content(tile: &CameraTile, device: &CameraId, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let Some(capabilities) = tile.capabilities() else {
        return section_text("Waiting for camera capabilities…");
    };

    let current = capabilities.current.clone();
    let app = cx.entity();
    let resolution_options = capabilities
        .resolutions()
        .into_iter()
        .filter_map(|(width, height)| {
            let target = capabilities.pick_format(
                width,
                height,
                &current.pixel_format,
                current.frame_rate,
            )?;
            Some((format!("{width}×{height}"), target))
        })
        .collect();
    let format_options = capabilities
        .pixel_formats_for((current.width, current.height))
        .into_iter()
        .filter_map(|pixel_format| {
            let target = capabilities.pick_format(
                current.width,
                current.height,
                &pixel_format,
                current.frame_rate,
            )?;
            Some((pixel_format.to_string(), target))
        })
        .collect();
    let fps_options = capabilities
        .frame_rates_for((current.width, current.height), &current.pixel_format)
        .into_iter()
        .filter_map(|frame_rate| {
            let target = capabilities.pick_format(
                current.width,
                current.height,
                &current.pixel_format,
                frame_rate,
            )?;
            Some((format!("{frame_rate} fps"), target))
        })
        .collect();

    let mut element = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(section_title("Resolution"))
        .child(format_dropdown(
            format!("resolution-{device}"),
            format!("{}×{}", current.width, current.height),
            resolution_options,
            device,
            &app,
        ))
        .child(section_title("Format"))
        .child(format_dropdown(
            format!("format-select-{device}"),
            current.pixel_format.to_string(),
            format_options,
            device,
            &app,
        ))
        .child(section_title("FPS"))
        .child(format_dropdown(
            format!("fps-select-{device}"),
            format!("{} fps", current.frame_rate),
            fps_options,
            device,
            &app,
        ))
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

fn format_dropdown(
    id: String,
    selected: String,
    options: Vec<(String, StreamFormat)>,
    device: &CameraId,
    app: &Entity<Cam4uApp>,
) -> AnyElement {
    let device = device.clone();
    let app = app.clone();
    let selected_for_menu = selected.clone();

    Button::new(id)
        .xsmall()
        .w_full()
        .dropdown_caret(true)
        .label(selected)
        .dropdown_menu(move |mut menu, _, _| {
            for (label, format) in options.clone() {
                let app = app.clone();
                let device = device.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(label == selected_for_menu)
                        .on_click(move |_, _, cx| {
                            app.update(cx, |app, cx| {
                                app.set_camera_format(&device, format.clone(), cx);
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}

fn control_row(control: &ControlInfo, device: &CameraId, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let id = control.id;
    let decrease = control.adjust(false);
    let increase = control.adjust(true);
    let device = device.clone();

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
                Button::new(format!("ctl-dec-{}-{id:?}", device))
                    .xsmall()
                    .label("-")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(value) = decrease {
                            app.set_camera_control(&decrease_device, id, value, cx);
                        }
                    })),
            )
            .child(value)
            .child(
                Button::new(format!("ctl-inc-{}-{id:?}", device))
                    .xsmall()
                    .label("+")
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(value) = increase {
                            app.set_camera_control(&increase_device, id, value, cx);
                        }
                    })),
            )
    } else {
        div().flex_none().child(
            Button::new(format!("ctl-toggle-{}-{id:?}", device))
                .xsmall()
                .label(control.value_label())
                .on_click(cx.listener(move |app, _, _, cx| {
                    if let Some(value) = increase {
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
