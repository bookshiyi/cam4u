mod app;
mod app_metrics;
mod camera;
mod metrics;
mod ui;
mod vision;

/// 按相机分配组统计堆内存占用；见 [`metrics`]。
#[global_allocator]
static GLOBAL_ALLOCATOR: tracking_allocator::Allocator<std::alloc::System> =
    tracking_allocator::Allocator::system();

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext, Bounds, TaskExt, WindowBounds, WindowOptions, px, size};

use crate::app::Cam4uApp;

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 必须在启动相机之前安装分配跟踪器。
    metrics::init();
    // macOS 首次运行会请求相机权限；其他平台为空操作。
    nokhwa::nokhwa_initialize(|granted| log::info!("camera permission granted: {granted}"));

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
