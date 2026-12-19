//! 相机参数面板：nokhwa 相机控制（滑动条 / Switch / 重置）。

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    AnyElement, App, Context, Entity, MouseButton, SharedString, div, prelude::*, px, relative,
};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use super::control_sliders::ControlSliders;
use crate::domain::camera::CameraId;
use crate::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};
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
        .child(header(tile, sliders, cx))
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

fn header(tile: &CameraTile, sliders: &ControlSliders, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let device = tile.info.id.clone();
    let can_reset = tile.capabilities().is_some_and(|capabilities| {
        capabilities.controls.iter().any(|control| {
            let slider = sliders.entity(&tile.info.id, control.id);
            control_modified(control, slider.as_ref(), cx)
        })
    });

    div()
        .flex()
        .items_start()
        .gap_2()
        .p_3()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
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
                .gap_1()
                .child(
                    Button::new(format!("settings-reset-{}", tile.info.id))
                        .xsmall()
                        .ghost()
                        .icon(IconName::RotateCcw)
                        .disabled(!can_reset)
                        .accessibility_label(t!("settings.reset"))
                        .tooltip(t!("settings.reset_tooltip"))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.reset_camera_controls(&device, cx);
                        })),
                )
                .child(
                    Button::new("settings-close")
                        .xsmall()
                        .ghost()
                        .icon(IconName::X)
                        .accessibility_label(t!("settings.close"))
                        .tooltip(t!("settings.close"))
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

    let mut element = div().flex().flex_col().gap_4();

    if capabilities.controls.is_empty() {
        element = element.child(section_text(t!("settings.no_controls").to_string()));
    } else {
        for control in &capabilities.controls {
            let slider = sliders.entity(device, control.id);
            let pointer_dragging = sliders.pointer_dragging(device, control.id);
            element = element.child(control_row(control, device, slider, pointer_dragging, cx));
        }
    }

    element.into_any_element()
}

fn control_row(
    control: &ControlInfo,
    device: &CameraId,
    slider: Option<Entity<SliderState>>,
    pointer_dragging: Option<Rc<Cell<bool>>>,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let label = control.label();
    let description = control.description();
    let name = label_with_info(control, device, &label, description);
    let default_fraction = slider_default_fraction(control);

    match &control.kind {
        ControlKind::Integer { value: current, .. } => {
            let modified = control_modified(control, slider.as_ref(), cx);
            let Some(slider) = slider else {
                let value = value_text(control.integer_value_label(*current), modified);
                let reset = reset_control_button(control, device, modified, cx);
                return static_row(name, value, reset);
            };

            let current = match displayed_control_value(control, Some(&slider), cx) {
                ControlValue::Integer(value) => value,
                _ => *current,
            };
            let value = value_text(control.integer_value_label(current), modified);
            let reset = reset_control_button(control, device, modified, cx);
            slider_row(
                name,
                value,
                reset,
                slider,
                &label,
                default_fraction,
                pointer_dragging,
                device,
                control.id,
            )
        }
        ControlKind::Boolean { value } => {
            let modified = control_modified(control, None, cx);
            let switch_device = device.clone();
            let id = control.id;
            let app = cx.entity();
            let switch = Switch::new(format!("ctl-switch-{switch_device}-{id:?}"))
                .checked(*value)
                .accessibility_label(label)
                .on_click(move |checked: &bool, _, cx| {
                    app.update(cx, |app, cx| {
                        app.set_camera_control(
                            &switch_device,
                            id,
                            ControlValue::Boolean(*checked),
                            cx,
                        );
                    });
                });
            let value = if modified {
                div()
                    .relative()
                    .flex_none()
                    .pr(px(8.0))
                    .child(switch)
                    .child(modified_star())
                    .into_any_element()
            } else {
                div().flex_none().child(switch).into_any_element()
            };
            let reset = reset_control_button(control, device, modified, cx);
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(name)
                .child(value)
                .child(reset)
                .into_any_element()
        }
        ControlKind::Enum { value: current, .. } => {
            let modified = control_modified(control, slider.as_ref(), cx);
            let Some(slider) = slider else {
                let value = value_text(control.enum_value_label(*current), modified);
                let reset = reset_control_button(control, device, modified, cx);
                return static_row(name, value, reset);
            };

            // 枚举滑块使用候选值下标；拖动时显示当前下标对应的模式名称。
            let value = match displayed_control_value(control, Some(&slider), cx) {
                ControlValue::Enum(value) => value,
                _ => *current,
            };
            let label_text = value_text(control.enum_value_label(value), modified);
            let reset = reset_control_button(control, device, modified, cx);
            slider_row(
                name,
                label_text,
                reset,
                slider,
                &label,
                default_fraction,
                pointer_dragging,
                device,
                control.id,
            )
        }
    }
}

/// 界面上显示的当前值：有滑动条时以滑动条的本地值为准，否则使用 capabilities 值。
fn displayed_control_value(
    control: &ControlInfo,
    slider: Option<&Entity<SliderState>>,
    cx: &App,
) -> ControlValue {
    let Some(slider) = slider else {
        return control.kind.current_value();
    };
    match &control.kind {
        ControlKind::Integer { .. } => {
            let raw = slider.read(cx).value().end().round() as i64;
            ControlValue::Integer(raw)
        }
        ControlKind::Boolean { .. } => control.kind.current_value(),
        ControlKind::Enum {
            value: current,
            possible,
        } => {
            let index = slider.read(cx).value().end().round() as usize;
            ControlValue::Enum(possible.get(index).copied().unwrap_or(*current))
        }
    }
}

/// 标题栏和参数行共用的“当前是否偏离默认值”判断。
fn control_modified(control: &ControlInfo, slider: Option<&Entity<SliderState>>, cx: &App) -> bool {
    displayed_control_value(control, slider, cx) != control.default
}

/// 单个参数的默认值重置按钮；当前值仍是默认值时禁用。
fn reset_control_button(
    control: &ControlInfo,
    device: &CameraId,
    modified: bool,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let device = device.clone();
    let id = control.id;
    let default = control.default;
    Button::new(format!("ctl-reset-{device}-{id:?}"))
        .xsmall()
        .ghost()
        .flex_none()
        .icon(IconName::RotateCcw)
        .disabled(!modified)
        .accessibility_label(t!("settings.reset_item"))
        .tooltip(t!("settings.reset_item_tooltip"))
        .on_click(cx.listener(move |app, _, _, cx| {
            app.set_camera_control(&device, id, default, cx);
        }))
        .into_any_element()
}

/// 标题行：控制项名称 + 信息按钮；信息按钮的 tooltip 使用当前语言。
fn label_with_info(
    control: &ControlInfo,
    device: &CameraId,
    label: &str,
    description: String,
) -> AnyElement {
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_1()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(SharedString::from(label.to_string())),
        )
        .child(
            Button::new(format!("ctl-info-{device}-{:?}", control.id))
                .xsmall()
                .ghost()
                .flex_none()
                .tab_stop(false)
                .icon(IconName::Info)
                .accessibility_label(description.clone())
                .tooltip(description),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn slider_row(
    name: AnyElement,
    value: AnyElement,
    reset: AnyElement,
    slider: Entity<SliderState>,
    label: &str,
    default_fraction: Option<f32>,
    pointer_dragging: Option<Rc<Cell<bool>>>,
    device: &CameraId,
    id: ControlId,
) -> AnyElement {
    let pointer_dragging = pointer_dragging.unwrap_or_else(|| Rc::new(Cell::new(false)));
    let pointer_down = Rc::clone(&pointer_dragging);
    let pointer_up = Rc::clone(&pointer_dragging);
    let pointer_out = Rc::clone(&pointer_dragging);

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
                .child(value)
                .child(reset),
        )
        .child(
            div()
                .id(SharedString::from(format!("ctl-slider-{device}-{id:?}")))
                .relative()
                .flex_1()
                .min_w_0()
                .capture_any_mouse_down(move |_, _, _| pointer_down.set(true))
                .on_mouse_up(MouseButton::Left, move |_, _, _| pointer_up.set(false))
                .on_mouse_up_out(MouseButton::Left, move |_, _, _| pointer_out.set(false))
                .child(
                    Slider::new(&slider)
                        .horizontal()
                        .w_full()
                        .accessibility_label(label.to_string()),
                )
                .when_some(default_fraction, |element, fraction| {
                    element.child(
                        div()
                            .absolute()
                            .bottom(px(1.0))
                            .left(relative(fraction))
                            .ml(px(-1.0))
                            .w(px(2.0))
                            .h(px(3.0))
                            .rounded_full()
                            .bg(theme::muted()),
                    )
                }),
        )
        .into_any_element()
}

fn static_row(name: AnyElement, value: AnyElement, reset: AnyElement) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(name)
        .child(value)
        .child(reset)
        .into_any_element()
}

/// 数值右上角的非默认星号提示。
fn modified_star() -> AnyElement {
    div()
        .absolute()
        .top(px(-4.0))
        .right_0()
        .text_xs()
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(theme::warning())
        .child("*")
        .into_any_element()
}

fn value_text(text: String, modified: bool) -> AnyElement {
    div()
        .relative()
        .flex_none()
        .min_w(px(64.0))
        .text_right()
        .when(modified, |element| element.pr(px(8.0)))
        .child(
            div()
                .truncate()
                .text_sm()
                .text_color(theme::text())
                .child(SharedString::from(text)),
        )
        .when(modified, |element| element.child(modified_star()))
        .into_any_element()
}

/// 默认值在滑动条轨道上的位置比例。
fn slider_default_fraction(control: &ControlInfo) -> Option<f32> {
    match (&control.kind, control.default) {
        (ControlKind::Integer { min, max, .. }, ControlValue::Integer(default)) if max > min => {
            let default = default.clamp(*min, *max);
            Some(((default - min) as f32 / (max - min) as f32).clamp(0.0, 1.0))
        }
        (ControlKind::Enum { possible, .. }, ControlValue::Enum(default)) => {
            let index = possible.iter().position(|value| *value == default)?;
            (possible.len() > 1).then(|| index as f32 / (possible.len().saturating_sub(1)) as f32)
        }
        _ => None,
    }
}

fn section_text(text: String) -> AnyElement {
    div()
        .text_sm()
        .text_color(theme::muted())
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::control::ControlId;

    fn control(kind: ControlKind, default: ControlValue) -> ControlInfo {
        ControlInfo {
            id: ControlId::Brightness,
            name: "Brightness".to_string(),
            kind,
            default,
        }
    }

    #[test]
    fn default_fraction_maps_integer_values_onto_the_track() {
        let control = control(
            ControlKind::Integer {
                min: 0,
                max: 200,
                step: 1,
                value: 100,
            },
            ControlValue::Integer(50),
        );
        assert_eq!(slider_default_fraction(&control), Some(0.25));
    }

    #[test]
    fn default_fraction_maps_enum_defaults_by_index() {
        let control = control(
            ControlKind::Enum {
                value: 2,
                possible: vec![0, 1, 2, 3],
            },
            ControlValue::Enum(3),
        );
        assert_eq!(slider_default_fraction(&control), Some(1.0));
    }

    #[test]
    fn default_fraction_is_missing_when_default_is_not_a_mode() {
        let control = control(
            ControlKind::Enum {
                value: 2,
                possible: vec![0, 1, 2],
            },
            ControlValue::Enum(9),
        );
        assert_eq!(slider_default_fraction(&control), None);
    }
}
