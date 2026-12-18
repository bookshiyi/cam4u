//! 界面文案国际化。
//!
//! 文案放在仓库根目录的 `locales/`，由 `rust_i18n::i18n!` 在编译期打包。
//! 目录按语言组织，每个语言再按领域拆分（`ui`、`control`、`update`）：
//!
//! ```text
//! locales/en/ui.en.yml
//! locales/en/control.en.yml
//! locales/en/update.en.yml
//! locales/zh-CN/ui.zh-CN.yml
//! ...
//! ```
//!
//! 文件名必须是 `<领域>.<locale>.yml`：rust-i18n 从文件名的最后一段识别 locale，
//! 并递归合并同一个 `locales/` 下的全部文件。新增领域时同时添加两种语言的文件，
//! key 结构必须保持一致（`tests/consistency.rs` 会检查）。
//!
//! 启动时读取一次系统语言：中文（`zh*`）用简体中文，其余语言回退到英文。
//! 这样 `gpui-kit` / `gpui-component` 自带的组件文案也会跟着切换。
//!
//! 组件自己的文案（例如 gpui-component 内置的 `ui.yml`）由其自身的 rust-i18n
//! 后端负责，这里只设置一次全局 locale，不重复手写；码制名称、`ffmpeg`、
//! `PATH`、`Release` 等专有/技术名词也保持原样。驱动报告的控制项名称在
//! `domain::control` 中映射到 `control.*`，因此 mac/Linux 驱动的专有名称也会
//! 跟随当前语言。
//!
//! 注意：`i18n!` 在编译期读取 `locales/`，但 Cargo 不会把该目录当作宏输入。
//! 修改文案后如果增量构建没生效，`touch src/lib.rs` 或 `cargo clean -p cam4u`。

/// 应用实际提供的语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    En,
    ZhCn,
}

impl Language {
    /// 所有支持的语言；新增语言时只需改这里和 `locales/`。
    pub const ALL: [Language; 2] = [Self::En, Self::ZhCn];

    /// rust-i18n 的 locale 名称，同时也是 `locales/<name>/` 目录名。
    pub fn locale(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::ZhCn => "zh-CN",
        }
    }

    /// 把系统语言（例如 `zh-CN`、`en-US`、`zh-Hans-CN`）映射到支持的语言。
    fn from_system(locale: &str) -> Self {
        let locale = locale.to_ascii_lowercase();
        if locale.starts_with("zh") {
            Self::ZhCn
        } else {
            Self::En
        }
    }
}

/// 读取系统语言并设置全局 locale；必须在创建窗口前调用一次。
pub fn init() {
    let locale = sys_locale::get_locale().unwrap_or_default();
    let language = Language::from_system(&locale);
    log::info!("ui locale: system={locale:?}, using={}", language.locale());
    rust_i18n::set_locale(language.locale());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_locales_map_to_simplified_chinese() {
        for locale in ["zh", "zh-CN", "zh-Hans-CN", "zh-TW", "ZH-hk"] {
            assert_eq!(Language::from_system(locale), Language::ZhCn, "{locale}");
        }
    }

    #[test]
    fn other_locales_fall_back_to_english() {
        for locale in ["", "en-US", "ja-JP", "fr", "de-DE"] {
            assert_eq!(Language::from_system(locale), Language::En, "{locale}");
        }
    }

    #[test]
    fn locales_are_loaded_at_compile_time() {
        assert_eq!(
            rust_i18n::t!("metrics.app_resources", locale = "en").to_string(),
            "App resources"
        );
        assert_eq!(
            rust_i18n::t!("metrics.app_resources", locale = "zh-CN").to_string(),
            "应用资源"
        );
    }
}
