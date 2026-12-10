//! 相机参数面板：nokhwa 相机控制（滑动条 / Switch / Reset）。

use std::collections::BTreeMap;

use gpui_kit::component::button::Button;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{AnyElement, Context, Entity, SharedString, div, prelude::*, px};

use super::camera_tile::CameraTile;
use super::{Cam4uApp, ControlSlider};
use crate::domain::camera::CameraId;
use crate::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};
use crate::ui::theme;

pub(crate) fn settings_view(
    tile: &CameraTile,
    sliders: &BTreeMap<(CameraId, ControlId), ControlSlider>,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let device = tile.info.id.clone();

    div()
        .flex()
        .gap_3()
        .size_full()
        .child(div().flex_1().min_w_0().child(tile.render(cx)))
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
                        .child(content(tile, &device, sliders, cx)),
                ),
        )
        .into_any_element()
}

fn header(tile: &CameraTile, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let device = tile.info.id.clone();
    let can_reset = tile
        .capabilities()
        .is_some_and(|capabilities| !capabilities.controls.is_empty());

    div()
        .flex()
        .flex_col()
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
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Button::new(format!("settings-reset-{}", tile.info.id))
                        .xsmall()
                        .label("Reset")
                        .disabled(!can_reset)
                        .tooltip("Reset camera controls to defaults")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.reset_camera_controls(&device, cx);
                        })),
                )
                .child(
                    Button::new("settings-close")
                        .xsmall()
                        .label("Close")
                        .on_click(cx.listener(|app, _, _, cx| app.close_settings(cx))),
                ),
        )
        .into_any_element()
}

fn content(
    tile: &CameraTile,
    device: &CameraId,
    sliders: &BTreeMap<(CameraId, ControlId), ControlSlider>,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let Some(capabilities) = tile.capabilities() else {
        return section_text("Waiting for camera capabilities…");
    };

    let mut element = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(section_title("Controls"));

    if capabilities.controls.is_empty() {
        element = element.child(section_text("No adjustable controls"));
    } else {
        for control in &capabilities.controls {
            let slider = sliders
                .get(&(device.clone(), control.id))
                .map(|slider| slider.entity.clone());
            element = element.child(control_row(control, device, slider, cx));
        }
    }

    element.into_any_element()
}

fn control_row(
    control: &ControlInfo,
    device: &CameraId,
    slider: Option<Entity<SliderState>>,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let id = control.id;
    let name = div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_sm()
        .child(SharedString::from(control.name.clone()));
    let value_text = |text: String| {
        div()
            .flex_none()
            .min_w(px(56.0))
            .text_right()
            .text_sm()
            .text_color(theme::text())
            .child(SharedString::from(text))
    };

    match &control.kind {
        ControlKind::Integer {
            min,
            max,
            value: current,
            ..
        } => {
            let Some(slider) = slider.filter(|_| max > min) else {
                return div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(name)
                    .child(value_text(current.to_string()))
                    .into_any_element();
            };

            let current = slider.read(cx).value().end().round() as i64;
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(name)
                        .child(value_text(current.to_string())),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        Slider::new(&slider)
                            .horizontal()
                            .w_full()
                            .accessibility_label(control.name.clone()),
                    ),
                )
                .into_any_element()
        }
        ControlKind::Boolean { value } => {
            let device = device.clone();
            let app = cx.entity();
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(name)
                .child(
                    Switch::new(format!("ctl-switch-{device}-{id:?}"))
                        .checked(*value)
                        .accessibility_label(control.name.clone())
                        .on_click(move |checked: &bool, _, cx| {
                            app.update(cx, |app, cx| {
                                app.set_camera_control(
                                    &device,
                                    id,
                                    ControlValue::Boolean(*checked),
                                    cx,
                                );
                            });
                        }),
                )
                .into_any_element()
        }
        ControlKind::Enum { .. } => {
            let decrease = control.adjust(false);
            let increase = control.adjust(true);
            let device = device.clone();
            let decrease_device = device.clone();
            let increase_device = device.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(name)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .flex_none()
                        .child(
                            Button::new(format!("ctl-dec-{}-{id:?}", device))
                                .xsmall()
                                .label("-")
                                .accessibility_label(format!("Decrease {}", control.name))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(value) = decrease {
                                        app.set_camera_control(&decrease_device, id, value, cx);
                                    }
                                })),
                        )
                        .child(value_text(control.value_label()))
                        .child(
                            Button::new(format!("ctl-inc-{}-{id:?}", device))
                                .xsmall()
                                .label("+")
                                .accessibility_label(format!("Increase {}", control.name))
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    if let Some(value) = increase {
                                        app.set_camera_control(&increase_device, id, value, cx);
                                    }
                                })),
                        ),
                )
                .into_any_element()
        }
    }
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
