//! cam4u：多 USB 相机实时预览。
//!
//! 分层约定：
//! - [`domain`]：纯领域类型与规则，不依赖 UI/硬件；
//! - [`capture`]：nokhwa / ffmpeg / 平台采集适配器；
//! - [`platform`]：CPU / GPU / 内存等运行时观测；
//! - [`app`]：应用编排与 GPUI 视图；
//! - [`ui`]：可复用的展示组件，不反向依赖 `app`；
//! - [`update`]：更新清单、下载与替换，不依赖 UI；
//! - [`vision`]：帧分析入口；
//! - [`i18n`]：启动时检测系统语言并加载编译期文案；`t!` 是编译期宏，可在各层直接使用；
//! - `util`：跨层小工具（环境变量、字节格式化、panic 文案），不依赖任何业务模块。

// 在 crate 根加载 `locales/`；`t!` 会展开成 `crate::_rust_i18n_t!`，所以必须放在根模块。
rust_i18n::i18n!("locales", fallback = "en");

pub mod app;
pub mod capture;
pub mod domain;
pub mod i18n;
pub mod platform;
pub mod ui;
pub mod update;
mod util;
pub mod vision;

/// 按相机分配组统计堆内存占用；见 [`platform`]。
///
/// 放在库中而不是 `main.rs`，保证单元测试和二进制使用同一个 allocator。
#[global_allocator]
static GLOBAL_ALLOCATOR: tracking_allocator::Allocator<std::alloc::System> =
    tracking_allocator::Allocator::system();
