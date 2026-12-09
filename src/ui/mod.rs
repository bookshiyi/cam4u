//! 应用 UI：顶栏、相机网格与空状态。

pub mod camera_tile;
pub mod metrics;
pub mod theme;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use gpui_kit::component::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle};
use gpui_kit::component::tag::Tag;
use gpui_kit::{AnyElement, Context, SharedString, div, prelude::*, px};

use crate::app::Cam4uApp;
use crate::camera::CameraInfo;
use crate::ui::camera_tile::CameraTile;

/// 顶栏需要的应用状态。
pub struct HeaderStats {
    pub camera_count: usize,
    pub live_count: usize,
    pub recording_count: usize,
    pub has_frames: bool,
    pub focused: bool,
    pub perf_visible: bool,
}

pub fn header(stats: HeaderStats, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let all_live = stats.camera_count > 0 && stats.live_count == stats.camera_count;
    let mut live_tag = if all_live {
        Tag::success()
    } else {
        Tag::secondary()
    };
    live_tag = live_tag
        .rounded_full()
        .child(format!("{}/{} live", stats.live_count, stats.camera_count));

    let snapshot_all = Button::new("snapshot-all")
        .label("Snapshot all")
        .disabled(!stats.has_frames)
        .tooltip("Save a PNG from every camera")
        .on_click(cx.listener(|app, _, window, cx| app.save_all_snapshots(window, cx)));

    let record_all = if stats.recording_count > 0 {
        Button::new("record-all").danger().label("Stop all")
    } else {
        Button::new("record-all").label("Record all")
    }
    .disabled(stats.live_count == 0)
    .tooltip(if stats.recording_count > 0 {
        "Stop all recordings"
    } else {
        "Start recording on all live cameras"
    })
    .on_click(cx.listener(|app, _, window, cx| {
        app.toggle_all_recordings(window, cx);
    }));

    let perf = Button::new("toggle-perf")
        .label(if stats.perf_visible {
            "Hide HUD"
        } else {
            "HUD"
        })
        .tooltip("Toggle the gpui-fps performance HUD")
        .on_click(cx.listener(|app, _, _, cx| app.toggle_perf(cx)));

    let actions = div()
        .flex()
        .items_center()
        .gap_2()
        .child(snapshot_all)
        .child(record_all)
        .child(perf)
        .when(stats.focused, |element| {
            element.child(
                Button::new("show-grid")
                    .label("Grid")
                    .on_click(cx.listener(|app, _, _, cx| app.show_grid(cx))),
            )
        });

    div()
        .flex()
        .items_center()
        .justify_between()
        .h(px(56.0))
        .px_4()
        .bg(theme::surface())
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_lg()
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .child("cam4u"),
                )
                .child(live_tag)
                .when(stats.recording_count > 0, |element| {
                    element.child(
                        Tag::danger()
                            .rounded_full()
                            .child(format!("REC {}", stats.recording_count)),
                    )
                }),
        )
        .child(actions)
        .into_any_element()
}

pub fn camera_grid(
    cameras: &[CameraTile],
    auto_show_metrics: bool,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let columns = match cameras.len() {
        0 | 1 => 1,
        2..=4 => 2,
        _ => 3,
    };

    div()
        .flex()
        .flex_col()
        .gap_3()
        .size_full()
        .children(cameras.chunks(columns).map(|row| {
            div()
                .flex()
                .flex_row()
                .gap_3()
                .flex_1()
                .min_h_0()
                .children(row.iter().map(|camera| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(camera.render(cx, auto_show_metrics))
                }))
                .children((row.len()..columns).map(|_| div().flex_1()))
        }))
        .into_any_element()
}

pub fn empty_state(has_discovered: bool) -> AnyElement {
    let (title, description) = if has_discovered {
        (
            "No cameras selected",
            "Enable at least one camera from the selector above.",
        )
    } else if crate::camera::CAPTURE_SUPPORTED {
        (
            "No cameras found",
            "Connect a UVC camera. Devices are detected automatically.",
        )
    } else {
        (
            "No cameras found",
            "The UI and recording layers are ready. Camera capture on this platform is not implemented yet.",
        )
    };

    Empty::new()
        .size_full()
        .header(
            EmptyHeader::new()
                .title(EmptyTitle::new().child(title))
                .description(EmptyDescription::new().child(description)),
        )
        .into_any_element()
}

/// 顶部相机选择器：勾选才显示并启动对应相机。
pub fn camera_selector(
    discovered: &BTreeMap<PathBuf, CameraInfo>,
    enabled: &BTreeSet<PathBuf>,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    let mut cameras: Vec<&CameraInfo> = discovered.values().collect();
    cameras.sort_by_key(|info| info.index);

    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_3()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(theme::border())
        .child(div().text_xs().text_color(theme::muted()).child("Cameras"))
        .children(cameras.into_iter().map(|info| {
            let device = info.device.clone();
            let checked = enabled.contains(&device);
            Checkbox::new(SharedString::from(format!(
                "camera-toggle-{}",
                info.device.display()
            )))
            .checked(checked)
            .label(info.short_name().to_string())
            .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                app.set_camera_enabled(&device, *checked, cx);
            }))
        }))
        .into_any_element()
}
