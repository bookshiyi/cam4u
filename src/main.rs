use cam4u::app::Cam4uApp;
use cam4u::capture;
use cam4u::platform;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::{App, AppContext, Bounds, TaskExt, WindowBounds, WindowOptions, px, size};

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
