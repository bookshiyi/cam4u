//! 相机信息条的格式下拉框和选项生成。
//!
//! 分辨率 / 格式 / FPS 的约束关系只在这里实现；设置页不再重复提供格式选择。

use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::{AnyElement, Entity, prelude::*};

use super::Cam4uApp;
use crate::domain::camera::{CameraCapabilities, CameraId, StreamFormat};

pub(crate) struct FormatOptions {
    pub resolutions: Vec<(String, StreamFormat)>,
    pub formats: Vec<(String, StreamFormat)>,
    pub frame_rates: Vec<(String, StreamFormat)>,
}

pub(crate) fn options_for(
    capabilities: &CameraCapabilities,
    current: &StreamFormat,
) -> FormatOptions {
    let resolutions = capabilities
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
    let formats = capabilities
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
    let frame_rates = capabilities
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

    FormatOptions {
        resolutions,
        formats,
        frame_rates,
    }
}

pub(crate) fn dropdown(
    id: String,
    selected: String,
    options: Vec<(String, StreamFormat)>,
    device: &CameraId,
    app: &Entity<Cam4uApp>,
    full_width: bool,
) -> AnyElement {
    let device = device.clone();
    let app = app.clone();
    let selected_for_menu = selected.clone();
    let mut button = Button::new(id)
        .xsmall()
        .dropdown_caret(true)
        .label(selected);
    if full_width {
        button = button.w_full();
    }

    button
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
