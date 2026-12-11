//! 根视图、左侧栏、相机网格和选择器。

use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle};
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, Context, IntoElement, Pixels, Render, SharedString, TextRun, Window, div,
    font as text_font, prelude::*, px,
};

use super::Cam4uApp;
use super::camera_settings::settings_view;
use super::camera_tile::CameraTile;
use super::registry::CameraRegistry;
use crate::ui::{metrics, theme};

/// 侧栏操作按钮需要的应用状态。
pub struct SidebarStats {
    pub live_count: usize,
    pub recording_count: usize,
    pub has_frames: bool,
    pub focused: bool,
}

pub fn sidebar_actions(stats: SidebarStats, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let snapshot_all = Button::new("snapshot-all")
        .icon(IconName::Camera)
        .disabled(!stats.has_frames)
        .accessibility_label("Save snapshots from all cameras")
        .tooltip("Save a PNG from every camera")
        .on_click(cx.listener(|app, _, window, cx| app.save_all_snapshots(window, cx)));

    let record_all = if stats.recording_count > 0 {
        Button::new("record-all")
            .danger()
            .icon(IconName::CircleStop)
            .accessibility_label("Stop all recordings")
    } else {
        Button::new("record-all")
            .icon(IconName::Video)
            .accessibility_label("Start recording on all live cameras")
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

    let actions = div()
        .flex()
        .flex_row()
        .items_center()
        .flex_none()
        .gap_2()
        .child(snapshot_all)
        .child(record_all)
        .when(stats.focused, |element| {
            element.child(
                Button::new("show-grid")
                    .icon(IconName::LayoutGrid)
                    .accessibility_label("Back to grid")
                    .tooltip("Back to grid")
                    .on_click(cx.listener(|app, _, _, cx| app.show_grid(cx))),
            )
        });

    actions.into_any_element()
}

pub fn camera_grid(cameras: &[CameraTile], cx: &mut Context<Cam4uApp>) -> AnyElement {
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
                .children(
                    row.iter()
                        .map(|camera| div().flex_1().min_w_0().child(camera.render(cx))),
                )
                .children((row.len()..columns).map(|_| div().flex_1()))
        }))
        .into_any_element()
}

pub fn empty_state(has_discovered: bool) -> AnyElement {
    let (title, description) = if has_discovered {
        (
            "No cameras selected",
            "Enable at least one camera from the list on the left.",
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

/// 左侧栏相机选择器：勾选才显示并启动对应相机。
pub fn camera_selector(registry: &CameraRegistry, cx: &mut Context<Cam4uApp>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .min_w_0()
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

fn text_width(window: &mut Window, text: &str, font_size: Pixels) -> f32 {
    let run = TextRun {
        len: text.len(),
        font: text_font(".SystemUIFont"),
        color: theme::text().into(),
        ..TextRun::default()
    };
    window
        .text_system()
        .shape_line(
            SharedString::from(text.to_string()),
            font_size,
            &[run],
            None,
        )
        .width()
        .into()
}

impl Render for Cam4uApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app_metrics.record_frame();

        let focused = self.is_focused();
        let body = if let Some(tile) = self.settings_tile() {
            settings_view(tile, &self.control_sliders, cx)
        } else if let Some(tile) = self.focused_tile() {
            div().size_full().child(tile.render(cx)).into_any_element()
        } else if self.cameras.is_empty() {
            empty_state(!self.registry.discovered().is_empty())
        } else {
            camera_grid(&self.cameras, cx)
        };
        let selector =
            (!self.registry.discovered().is_empty()).then(|| camera_selector(&self.registry, cx));
        let recording_count = self.recording_count();
        let actions = sidebar_actions(
            SidebarStats {
                live_count: self.live_count(),
                recording_count,
                has_frames: self.has_frames(),
                focused,
            },
            cx,
        );

        let camera_group = div()
            .flex()
            .flex_col()
            .when_some(selector, |element, selector| element.child(selector))
            .when(recording_count > 0, |element| {
                element.child(
                    Tag::danger()
                        .rounded_full()
                        .child(format!("REC {recording_count}")),
                )
            });

        let actions_group = div().flex().flex_col().child(actions);

        let metrics_group = div()
            .flex()
            .flex_col()
            .child(metrics::metrics_column(self.summary, &self.summary_history));

        // 侧栏宽度跟随最长的设备名，并给勾选框、内边距和操作按钮留出余量。
        let device_name_width = self
            .registry
            .sorted_infos()
            .into_iter()
            .map(|info| text_width(window, info.short_name(), px(14.0)))
            .fold(0.0_f32, f32::max);
        let sidebar_width = px((device_name_width + 56.0).max(160.0));

        let sidebar = div()
            .w(sidebar_width)
            .h_full()
            .flex()
            .flex_col()
            .justify_between()
            .gap_4()
            .p_3()
            .border_r_1()
            .border_color(theme::border())
            .bg(theme::surface())
            .child(camera_group)
            .child(actions_group)
            .child(metrics_group);

        div()
            .flex()
            .flex_row()
            .size_full()
            .relative()
            .bg(theme::window_bg())
            .text_color(theme::text())
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p(px(theme::GAP))
                    .child(body),
            )
            .child(gpui_fps::fps_monitor(window, cx))
    }
}
