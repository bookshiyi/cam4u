//! 相机参数面板：nokhwa 相机控制（滑动条 / Switch / 重置）。

use gpui_kit::component::button::Button;
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{AnyElement, Context, Entity, SharedString, div, prelude::*, px};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use super::control_sliders::ControlSliders;
use crate::domain::camera::CameraId;
use crate::domain::control::{ControlInfo, ControlKind, ControlValue};
use crate::ui::theme;
use rust_i18n::t;

/// 右侧设置栏：容器样式与左侧竖栏保持一致（整列、侧边框、surface 背景）。
pub(crate) fn settings_view(
    tile: &CameraTile,
    sliders: &ControlSliders,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let device = tile.info.id.clone();

    div()
        .w(px(theme::SETTINGS_WIDTH))
        .h_full()
        .flex()
        .flex_col()
        .flex_none()
        .border_l_1()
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
                        .child(t!("settings.title").to_string()),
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
                        .label(t!("settings.reset"))
                        .disabled(!can_reset)
                        .tooltip(t!("settings.reset_tooltip"))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.reset_camera_controls(&device, cx);
                        })),
                )
                .child(
                    Button::new("settings-close")
                        .xsmall()
                        .label(t!("settings.close"))
                        .on_click(cx.listener(|app, _, _, cx| app.close_settings(cx))),
                ),
        )
        .into_any_element()
}

fn content(
    tile: &CameraTile,
    device: &CameraId,
    sliders: &ControlSliders,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let Some(capabilities) = tile.capabilities() else {
        return section_text(t!("settings.waiting").to_string());
    };

    let mut element = div()
        .flex()
        .flex_col()
        .gap_4()
        .child(section_title(t!("settings.controls").to_string()));

    if capabilities.controls.is_empty() {
        element = element.child(section_text(t!("settings.no_controls").to_string()));
    } else {
        for control in &capabilities.controls {
            let slider = sliders.entity(device, control.id);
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
        .child(SharedString::from(control.label().to_string()));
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
                            .accessibility_label(control.label().to_string()),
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
                        .accessibility_label(control.label().to_string())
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
                                .accessibility_label(t!(
                                    "settings.decrease",
                                    name = control.label()
                                ))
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
                                .accessibility_label(t!(
                                    "settings.increase",
                                    name = control.label()
                                ))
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

fn section_title(title: String) -> AnyElement {
    div()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(title)
        .into_any_element()
}

fn section_text(text: String) -> AnyElement {
    div()
        .text_sm()
        .text_color(theme::muted())
        .child(text)
        .into_any_element()
}
