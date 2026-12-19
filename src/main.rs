use std::cell::Cell;
use std::rc::Rc;

use cam4u::app::Cam4uApp;
use cam4u::capture;
use cam4u::platform;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext, Bounds, WindowBounds, WindowOptions, px, size};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 界面文案跟随系统语言；必须在创建窗口和初始化组件之前设置。
    cam4u::i18n::init();

    // 未捕获的 panic 也进入日志，方便用户按同一套日志反馈问题。
    // 默认 hook 仍然保留，终端里依旧能看到原始 panic 输出。
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));

    // 必须在启动相机之前安装分配跟踪器。
    platform::init();
    // macOS 首次运行会请求相机权限；其他平台为空操作。
    capture::initialize();

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx: &mut App| {
            // 初始化 GPUI Kit 的组件层、主题、图标和全局状态。
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            // 主窗口关闭时退出进程，避免仅剩设置窗口时相机线程继续运行；
            // 其余窗口全部关闭时也退出。
            let main_window_id = Rc::new(Cell::new(None));
            let closed_window_id = Rc::clone(&main_window_id);
            cx.on_window_closed(move |cx, window_id| {
                if closed_window_id.get() == Some(window_id) || cx.windows().is_empty() {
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

            let built_window_id = Rc::clone(&main_window_id);
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                window.set_window_title("cam4u");
                built_window_id.set(Some(window.window_handle().window_id()));
                cx.new(Cam4uApp::new)
            });
            cx.spawn(async move |_cx| {
                if let Err(error) = opened.await {
                    log::error!("could not open main window: {error}");
                }
            })
            .detach();

            cx.activate(true);
        });
}
