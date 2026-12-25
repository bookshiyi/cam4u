//! 根视图、左侧栏、相机选择器和 Render。

use std::sync::atomic::Ordering;
use std::time::Duration;

use gpui_fps::{FpsMonitor, FpsOverlay};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable, Sizable};
use gpui_kit::{
    Anchor, AnyElement, Context, Entity, IntoElement, Pixels, Render, SharedString,
    StyleRefinement, TextRun, Window, div, font as text_font, prelude::*, px,
};

use super::Cam4uApp;
use super::camera_layout::{LayoutSize, animated_camera_layout};
use super::camera_settings::settings_view;
use super::registry::CameraRegistry;
use super::update;
use crate::domain::camera::CameraInfo;
use crate::domain::detection::{ScanFormat, ScanFormats};
use crate::ui::{metrics, theme};
use rust_i18n::t;

/// 全局拍照/录像按钮的直径，比普通图标按钮更大，并用圆形包裹。
const ACTION_BUTTON_SIZE: f32 = 44.0;

/// 侧栏操作按钮需要的应用状态。
pub struct SidebarStats {
    pub live_count: usize,
    pub recording_count: usize,
    pub has_frames: bool,
    pub snapshotting: bool,
}

pub fn sidebar_actions(stats: SidebarStats, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let action_button = |id: &'static str, icon| {
        Button::new(id)
            .with_size(px(ACTION_BUTTON_SIZE))
            .rounded(px(ACTION_BUTTON_SIZE / 2.0))
            .icon(icon)
    };

    let snapshot_all = action_button("snapshot-all", IconName::Camera)
        .disabled(!stats.has_frames || stats.snapshotting)
        .accessibility_label(t!("sidebar.save_all_snapshots"))
        .tooltip(t!("sidebar.save_all_tooltip"))
        .on_click(cx.listener(|app, _, window, cx| app.save_all_snapshots(window, cx)));

    let record_icon = if stats.recording_count > 0 {
        IconName::CircleStop
    } else {
        IconName::Video
    };
    let record_all = action_button("record-all", record_icon)
        .danger()
        .disabled(stats.live_count == 0)
        .accessibility_label(if stats.recording_count > 0 {
            t!("sidebar.stop_all_record")
        } else {
            t!("sidebar.start_all_record")
        })
        .tooltip(if stats.recording_count > 0 {
            t!("sidebar.stop_all_record")
        } else {
            t!("sidebar.start_all_record")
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
        .child(record_all);

    actions.into_any_element()
}

pub fn empty_state(has_discovered: bool) -> AnyElement {
    let (title, description) = if has_discovered {
        (t!("empty.no_camera_selected"), t!("empty.select_hint"))
    } else {
        (t!("empty.no_camera_found"), t!("empty.connect_hint"))
    };

    Empty::new()
        .size_full()
        .header(
            EmptyHeader::new()
                .title(EmptyTitle::new().child(title.to_string()))
                .description(EmptyDescription::new().child(description.to_string())),
        )
        .into_any_element()
}

/// 左侧栏相机选择器：勾选才显示并启动对应相机。
pub fn camera_selector(
    infos: &[&CameraInfo],
    registry: &CameraRegistry,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .items_start()
        .gap_2()
        .min_w_0()
        .children(infos.iter().map(|info| {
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

/// 左侧栏相机列表下方的扫码检测码制选择，作用于所有相机。
pub fn scan_formats_selector(formats: ScanFormats, cx: &mut Context<Cam4uApp>) -> AnyElement {
    let app = cx.entity();

    Popover::new("scan-formats-popover")
        .trigger_style(StyleRefinement::default().w_full())
        .trigger(
            Button::new("scan-formats")
                .xsmall()
                .dropdown_caret(true)
                .label(t!("scan.summary", summary = formats.summary()))
                .w_full()
                .accessibility_label(t!("scan.detect_formats"))
                .tooltip(t!("scan.choose_formats")),
        )
        .content(move |_, _, _| {
            let mut barcodes = div().flex().flex_wrap().gap_1();
            for format in ScanFormat::BARCODES {
                barcodes = barcodes.child(scan_format_checkbox(format, formats, &app));
            }

            div()
                .flex()
                .flex_col()
                .gap_2()
                .w(px(260.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .child(t!("scan.detect").to_string()),
                        )
                        .child(
                            div().text_xs().text_color(theme::muted()).child(
                                t!(
                                    "scan.selected_count",
                                    selected = formats.len(),
                                    total = ScanFormat::ALL.len()
                                )
                                .to_string(),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_1()
                        .child(scan_preset_button(
                            "scan-preset-all",
                            t!("scan.all").to_string(),
                            ScanFormats::ALL,
                            formats,
                            &app,
                        ))
                        .child(scan_preset_button(
                            "scan-preset-barcode",
                            t!("scan.barcodes").to_string(),
                            ScanFormats::BARCODES_ONLY,
                            formats,
                            &app,
                        ))
                        .child(scan_preset_button(
                            "scan-preset-qr",
                            t!("scan.qr").to_string(),
                            ScanFormats::QR_ONLY,
                            formats,
                            &app,
                        ))
                        .child(scan_preset_button(
                            "scan-preset-none",
                            t!("scan.off").to_string(),
                            ScanFormats::NONE,
                            formats,
                            &app,
                        )),
                )
                .child(scan_section_label(t!("scan.barcodes").to_string()))
                .child(barcodes)
                .child(scan_section_label(t!("scan.qr").to_string()))
                .child(scan_format_checkbox(ScanFormat::QrCode, formats, &app))
        })
        .into_any_element()
}

/// 扫码下拉框下方的日志开关。
pub fn scan_log_toggle(
    enabled: bool,
    formats: ScanFormats,
    path: &std::path::Path,
    cx: &mut Context<Cam4uApp>,
) -> AnyElement {
    Switch::new("scan-log-toggle")
        .xsmall()
        .checked(enabled)
        .disabled(formats.is_empty() && !enabled)
        .label(t!("scan.log_toggle").to_string())
        .tooltip(t!("scan.log_tooltip", path = path.display().to_string()))
        .on_click(cx.listener(|app, checked: &bool, _, cx| {
            app.set_scan_logging(*checked, cx);
        }))
        .into_any_element()
}

fn scan_format_checkbox(
    format: ScanFormat,
    formats: ScanFormats,
    app: &Entity<Cam4uApp>,
) -> Checkbox {
    let app = app.clone();
    Checkbox::new(SharedString::from(format!("scan-format-{}", format.key())))
        .checked(formats.contains(format))
        .label(format.label().to_string())
        .on_click(move |checked: &bool, _, cx| {
            app.update(cx, |app, cx| app.set_scan_format(format, *checked, cx));
        })
}

fn scan_preset_button(
    id: &'static str,
    label: String,
    preset: ScanFormats,
    current: ScanFormats,
    app: &Entity<Cam4uApp>,
) -> Button {
    let app = app.clone();
    let button = Button::new(id).xsmall().label(label);
    let button = if current == preset {
        button.primary()
    } else {
        button
    };
    button.on_click(move |_, _, cx| {
        app.update(cx, |app, cx| app.set_scan_formats(preset, cx));
    })
}

fn scan_section_label(label: String) -> AnyElement {
    div()
        .text_xs()
        .text_color(theme::muted())
        .child(label)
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

/// 相机画布内容区尺寸；必须与根布局中的左右栏宽度和 CAMERA_PADDING 保持一致。
fn camera_canvas_size(
    viewport_width: f32,
    viewport_height: f32,
    sidebar_width: f32,
    settings_open: bool,
) -> LayoutSize {
    let settings_width = if settings_open {
        theme::SETTINGS_WIDTH
    } else {
        0.0
    };

    LayoutSize {
        width: (viewport_width - sidebar_width - settings_width - theme::CAMERA_PADDING * 2.0)
            .max(1.0),
        height: (viewport_height - theme::CAMERA_PADDING * 2.0).max(1.0),
    }
}

impl Render for Cam4uApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.control_sliders.schedule_pending_snaps(window, cx);
        self.flush_snapshot_reports(window, cx);
        self.flush_recording_reports(window, cx);
        self.flush_notices(window, cx);
        self.flush_update_prompt(window, cx);

        // 侧栏宽度跟随最长的设备名，并给勾选框、内边距和操作按钮留出余量。
        // 结果缓存到 Cam4uApp，设备集合或 DPI 变化时失效，避免每帧重新排版文本。
        let scale = window.scale_factor();
        if self.sidebar_scale != Some(scale) {
            self.sidebar_scale = Some(scale);
            self.sidebar_width = None;
        }
        let sidebar_width = px(if let Some(width) = self.sidebar_width {
            width
        } else {
            let device_name_width = self
                .registry
                .discovered()
                .values()
                .map(|info| text_width(window, info.short_name(), px(14.0)))
                .fold(0.0_f32, f32::max);
            let width = (device_name_width + 56.0).max(160.0);
            self.sidebar_width = Some(width);
            width
        });
        let infos = self.registry.sorted_infos();

        // 设置栏是否真正渲染，也决定相机会不会为它让出宽度。
        let settings_open = self.settings_tile().is_some();

        // 相机画布使用绝对坐标做布局过渡；这里先算出内容区尺寸。
        let viewport = window.viewport_size();
        let body_size = camera_canvas_size(
            viewport.width.as_f32(),
            viewport.height.as_f32(),
            sidebar_width.as_f32(),
            settings_open,
        );

        // 在构建画面元素前，按目标布局显示尺寸（含 DPI）更新每个相机的动态预览纹理；
        // 只有版本变化或显示尺寸变化时才上传，未绘制的中间帧不会创建纹理。
        // 上传/创建失败时在所有磁贴借用结束后统一安排延迟重试，避免在借用
        // self.cameras 期间再次触发渲染或修改应用状态。
        let mut needs_preview_retry = false;
        if !self.cameras.is_empty() {
            let areas = {
                let ids: Vec<_> = self.cameras.iter().map(|tile| &tile.info.id).collect();
                let focus = self
                    .focused
                    .as_ref()
                    .filter(|focused| ids.contains(focused));
                super::camera_layout::tile_display_areas(&ids, focus, body_size)
            };
            for (tile, area) in self.cameras.iter_mut().zip(areas) {
                needs_preview_retry |= tile.sync_preview(window, area.width, area.height, scale);
            }
        }
        let settings_tile = self.settings_tile();
        let body = if self.cameras.is_empty() {
            empty_state(!self.registry.discovered().is_empty())
        } else {
            animated_camera_layout(
                &self.cameras,
                self.focused.as_ref(),
                self.layout_previous_focus.as_ref(),
                body_size,
                self.layout_animation,
                cx,
            )
        };
        let settings_sidebar =
            settings_tile.map(|tile| settings_view(tile, &self.control_sliders, cx));
        let selector = (!infos.is_empty()).then(|| camera_selector(&infos, &self.registry, cx));
        // 侧栏选择器还持有 `infos` 对注册表的借用；等它构造完成后才能再次
        // 可变借用 `self` 来安排预览上传失败的延迟重试。
        if needs_preview_retry {
            self.schedule_preview_retry(cx);
        } else {
            self.preview_retry.reset_backoff();
        }
        let recording_count = self.recording_count();
        let actions = sidebar_actions(
            SidebarStats {
                live_count: self.live_count(),
                recording_count,
                has_frames: self.has_frames(),
                snapshotting: self.snapshot_in_flight,
            },
            cx,
        );

        let camera_group = div()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(selector, |element, selector| element.child(selector))
            .child(scan_formats_selector(self.scan_formats, cx))
            .child(scan_log_toggle(
                self.scan.logging(),
                self.scan_formats,
                self.scan.log_path(),
                cx,
            ));

        let actions_group = div().flex().flex_col().child(actions);

        let app_settings_button = Button::new("app-settings-open")
            .xsmall()
            .ghost()
            .flex_none()
            .icon(IconName::Settings)
            .accessibility_label(t!("app_settings.open"))
            .tooltip(t!("app_settings.open"))
            .on_click(cx.listener(|app, _, window, cx| app.open_app_settings(window, cx)));
        let bottom_controls = div()
            .flex()
            .items_center()
            .justify_center()
            .w_full()
            .min_w_0()
            .gap_2()
            .child(app_settings_button)
            .child(update::sidebar_update_controls(&self.update, cx));

        let metrics_group = div()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .child(metrics::metrics_column(
                self.summary(),
                &self.summary_history,
            ))
            .child(bottom_controls);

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

        // 复用同一个 HUD，并展开 gpui-fps 的完整能力：更长的帧曲线、
        // 资源占用、250ms 资源刷新；点击折叠、右键切换 MAX/Observed。
        let fps_hud = {
            let monitor = self.fps_monitor.get_or_insert_with(|| {
                cx.new(|cx| {
                    FpsMonitor::new(window, cx)
                        .capacity(240)
                        .show_resources(true)
                        .resource_interval(Duration::from_millis(250))
                })
            });
            FpsOverlay::new(monitor).anchor(Anchor::TopRight)
        };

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
                    .id("preview-blank-area")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .p(px(theme::CAMERA_PADDING))
                    // 点击预览区的空白处：先关闭设置面板，没有面板时回到网格。
                    // 相机磁贴会在自身根节点阻止点击继续冒泡。
                    .on_click(cx.listener(|app, _, _, cx| app.handle_preview_blank_click(cx)))
                    .child(body),
            )
            .when_some(settings_sidebar, |element, settings| {
                element.child(settings)
            })
            .child(fps_hud)
    }
}
