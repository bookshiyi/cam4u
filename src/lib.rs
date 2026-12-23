//! cam4u：多 USB 相机实时预览。
//!
//! 分层约定：
//! - [`domain`]：纯领域类型与规则，不依赖 UI/硬件；
//! - [`capture`]：nokhwa / ffmpeg / 平台采集适配器；
//! - [`platform`]：CPU / GPU / 内存等运行时观测；
//! - [`app`]：应用编排与 GPUI 视图；
//! - [`ui`]：可复用的展示组件，不反向依赖 `app`；
//! - [`update`]：更新清单、渠道、下载与替换，不依赖 UI；
//! - [`settings`]：应用设置（Webhook 总开关 / URL / 图片开关 / 更新渠道）持久化、URL 校验与脱敏，不依赖 UI；
//! - [`test_service`]：仅回环地址的本机调试 Webhook 测试服务，不依赖 UI；
//! - [`label_layout`]：预览与导出叠加共用的标签几何（旋转框、碰撞与上下放置）；
//! - [`overlay`]：把 ROI 框与扫码标签叠到完整画面（Webhook 图片与截图共用），不依赖 UI；
//! - [`webhook`]：扫码结果出站 Webhook 发送器（后台线程 + 有界队列），不依赖 UI；
//! - [`vision`]：帧分析入口；
//! - [`i18n`]：启动时检测系统语言并加载编译期文案；`t!` 是编译期宏，可在各层直接使用；
//! - [`util`]：跨层小工具（环境变量、数据路径、字节格式化、快速缩放、panic 文案），不依赖任何业务模块。

// 在 crate 根加载 `locales/`；`t!` 会展开成 `crate::_rust_i18n_t!`，所以必须放在根模块。
rust_i18n::i18n!("locales", fallback = "en");

pub mod app;
pub mod capture;
pub mod domain;
pub mod i18n;
mod label_layout;
pub mod overlay;
pub mod platform;
pub mod settings;
pub mod test_service;
pub mod ui;
pub mod update;
mod util;
pub mod vision;
pub mod webhook;

/// 按相机分配组统计堆内存占用；见 [`platform`]。
///
/// 放在库中而不是 `main.rs`，保证单元测试和二进制使用同一个 allocator。
#[global_allocator]
static GLOBAL_ALLOCATOR: tracking_allocator::Allocator<std::alloc::System> =
    tracking_allocator::Allocator::system();
