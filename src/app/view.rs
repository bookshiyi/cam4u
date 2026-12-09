//! 根视图、顶栏、相机网格和选择器。

use gpui_kit::component::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle};
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, Context, IntoElement, Render, SharedString, Window, div, prelude::*, px,
};

use super::Cam4uApp;
use super::camera_settings::settings_view;
use super::camera_tile::CameraTile;
use super::registry::CameraRegistry;
use crate::ui::{metrics, theme};

/// 顶栏需要的应用状态。
pub struct HeaderStats {
    pub live_count: usize,
    pub recording_count: usize,
    pub has_frames: bool,
    pub focused: bool,
    pub perf_visible: bool,
}

pub fn header(stats: HeaderStats, cx: &mut Context<Cam4uApp>) -> AnyElement {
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
    } else {
        (
            "No cameras found",
            "Connect a camera. Devices are detected automatically.",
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
pub fn camera_selector(registry: &CameraRegistry, cx: &mut Context<Cam4uApp>) -> AnyElement {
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
        .children(registry.sorted_infos().into_iter().map(|info| {
            let device = info.id.clone();
            let checked = registry.is_enabled(&device);
            Checkbox::new(SharedString::from(format!("camera-toggle-{}", info.id)))
                .checked(checked)
                .label(info.short_name().to_string())
                .on_click(cx.listener(move |app, checked: &bool, _, cx| {
                    app.set_camera_enabled(&device, *checked, cx);
                }))
        }))
        .into_any_element()
}

impl Render for Cam4uApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app_metrics.record_frame();

        let focused = self.is_focused();
        let body = if let Some(tile) = self.settings_tile() {
            settings_view(tile, cx)
        } else if let Some(tile) = self.focused_tile() {
            div()
                .size_full()
                .child(tile.render(cx, true))
                .into_any_element()
        } else if self.cameras.is_empty() {
            empty_state(!self.registry.discovered().is_empty())
        } else {
            camera_grid(&self.cameras, self.cameras.len() <= 2, cx)
        };
        let selector =
            (!self.registry.discovered().is_empty()).then(|| camera_selector(&self.registry, cx));

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::window_bg())
            .text_color(theme::text())
            .child(header(
                HeaderStats {
                    live_count: self.live_count(),
                    recording_count: self.recording_count(),
                    has_frames: self.has_frames(),
                    focused,
                    perf_visible: self.show_perf,
                },
                cx,
            ))
            .child(metrics::metrics_bar(self.summary, &self.summary_history))
            .when_some(selector, |element, selector| element.child(selector))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .p(px(theme::GAP))
                    .child(body)
                    .when(self.show_perf, |element| {
                        element.child(gpui_fps::fps_monitor(window, cx))
                    }),
            )
    }
}
