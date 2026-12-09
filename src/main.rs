// 非 Linux 平台的采集后端尚未实现，录像 / 会话 / 视觉相关类型暂时不会被构造，
// 统一允许 dead_code，避免 macOS / Windows 构建产生无用警告。
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

mod app;
mod camera;
mod ui;
mod vision;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext, Bounds, TaskExt, WindowBounds, WindowOptions, px, size};

use crate::app::Cam4uApp;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx: &mut App| {
            // 初始化 GPUI Kit 的组件层、主题、图标和全局状态。
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            // 最后一个窗口关闭时退出进程，避免相机线程继续运行。
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let bounds = Bounds::centered(None, size(px(1280.0), px(800.0)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(720.0), px(480.0))),
                app_id: Some("cam4u".to_string()),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| {
                window.set_window_title("cam4u");
                cx.new(Cam4uApp::new)
            })
            .detach_and_log_err(cx);

            cx.activate(true);
        });
}
