//! 相机信息条的格式下拉框和选项生成。
//!
//! 合法的「分辨率 / 格式 / FPS」组合由 [`crate::domain::camera::CameraCapabilities`]
//! 的 `pick_format` 统一保证；这里只负责把能力列表变成下拉选项，缓存由
//! `CameraTile` 持有。

use std::sync::Arc;

use gpui_kit::component::Sizable;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::{AnyElement, Entity, prelude::*};

use super::Cam4uApp;
use crate::domain::camera::{CameraCapabilities, CameraId, StreamFormat};

/// 一个下拉框对应的字段。
#[derive(Clone, Copy)]
pub(crate) enum FormatField {
    Resolution,
    FrameRate,
    PixelFormat,
}

pub(crate) struct FormatOptions {
    pub resolutions: Vec<(String, StreamFormat)>,
    pub formats: Vec<(String, StreamFormat)>,
    pub frame_rates: Vec<(String, StreamFormat)>,
}

impl FormatOptions {
    fn field(&self, field: FormatField) -> &[(String, StreamFormat)] {
        match field {
            FormatField::Resolution => &self.resolutions,
            FormatField::FrameRate => &self.frame_rates,
            FormatField::PixelFormat => &self.formats,
        }
    }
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
    options: Arc<FormatOptions>,
    field: FormatField,
    device: &CameraId,
    app: &Entity<Cam4uApp>,
) -> AnyElement {
    let device = device.clone();
    let app = app.clone();
    let selected_for_menu = selected.clone();

    Button::new(id)
        .xsmall()
        .dropdown_caret(true)
        .label(selected)
        .dropdown_menu(move |mut menu, _, _| {
            for (label, format) in options.field(field) {
                let format = *format;
                let app = app.clone();
                let device = device.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(*label == selected_for_menu)
                        .on_click(move |_, _, cx| {
                            app.update(cx, |app, cx| {
                                app.set_camera_format(&device, format, cx);
                            });
                        }),
                );
            }
            menu
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::camera::{CameraCapabilities, PixelFormat};

    fn capabilities() -> CameraCapabilities {
        CameraCapabilities {
            current: StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            formats: vec![
                StreamFormat::new(640, 480, PixelFormat::Mjpeg, 15),
                StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
                StreamFormat::new(640, 480, PixelFormat::Yuyv, 30),
                StreamFormat::new(1280, 720, PixelFormat::Mjpeg, 30),
                StreamFormat::new(1280, 720, PixelFormat::Yuyv, 10),
            ],
            controls: Vec::new(),
        }
    }

    #[test]
    fn every_option_resolves_to_a_supported_combination() {
        let capabilities = capabilities();
        let options = options_for(&capabilities, &capabilities.current);

        for (_, format) in options
            .resolutions
            .iter()
            .chain(&options.formats)
            .chain(&options.frame_rates)
        {
            assert!(
                capabilities.formats.contains(format),
                "dropdown option is not supported: {format:?}"
            );
        }
    }

    #[test]
    fn option_labels_match_the_target_format() {
        let capabilities = capabilities();
        let options = options_for(&capabilities, &capabilities.current);

        for (label, format) in &options.formats {
            assert_eq!(label, &format.pixel_format.to_string());
        }
        for (label, format) in &options.frame_rates {
            assert_eq!(label, &format!("{} fps", format.frame_rate));
        }
        for (label, format) in &options.resolutions {
            assert_eq!(label, &format!("{}×{}", format.width, format.height));
        }
    }

    #[test]
    fn empty_capabilities_produce_empty_options() {
        let capabilities = CameraCapabilities {
            current: StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            formats: Vec::new(),
            controls: Vec::new(),
        };
        let options = options_for(&capabilities, &capabilities.current);

        assert!(options.resolutions.is_empty());
        assert!(options.formats.is_empty());
        assert!(options.frame_rates.is_empty());
    }
}
