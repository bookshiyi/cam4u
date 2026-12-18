//! 更新服务：读取 GitHub Release 的 `latest.json`，下载、校验并替换当前安装。
//!
//! macOS 的发布包是 `cam4u.app` 目录，替换的是整个 app bundle，而不是单个二进制。
//!
//! 这一层不依赖 GPUI，方便单独测试；UI 状态、对话框和应用编排在 `app` 模块。
//!
//! 更新说明不单独维护文件：`latest.json` 的 `notes_url` 指向该版本的
//! Release 页面，由发布流水线生成。

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use async_channel::Sender;
use rust_i18n::t;

use crate::util::panic_message;

/// 稳定渠道的清单：GitHub Release 的 `latest` 指针始终指向最新的正式版。
const DEFAULT_STABLE_MANIFEST: &str =
    "https://github.com/bookshiyi/cam4u/releases/latest/download/latest.json";

/// Nightly 渠道使用固定的 `nightly` 预发布 tag；流水线每天覆盖它的资产。
///
/// 固定 tag 让下载地址保持稳定，客户端不需要知道日期或构建号。
const DEFAULT_NIGHTLY_MANIFEST: &str =
    "https://github.com/bookshiyi/cam4u/releases/download/nightly/latest.json";

/// 用户选择的更新渠道保存在配置目录下的这个文件里。
const CHANNEL_FILE: &str = "update-channel";

/// 检查失败时让用户手动打开发布页。
const STABLE_RELEASES_PAGE: &str = "https://github.com/bookshiyi/cam4u/releases";
const NIGHTLY_RELEASE_PAGE: &str = "https://github.com/bookshiyi/cam4u/releases/tag/nightly";

/// 更新渠道。
///
/// `stable` 只跟随正式 Release，`nightly` 跟随 main 的每日构建。
/// 两个渠道的版本号不能直接比较（同为 `0.2.6` 的 nightly 在 semver 上小于
/// 稳定版），所以切换渠道时客户端会强制安装目标渠道的最新版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UpdateChannel {
    Stable,
    Nightly,
}

impl UpdateChannel {
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Stable => t!("update.channel_stable").to_string(),
            Self::Nightly => t!("update.channel_nightly").to_string(),
        }
    }

    pub(crate) const fn release_page_url(self) -> &'static str {
        match self {
            Self::Stable => STABLE_RELEASES_PAGE,
            Self::Nightly => NIGHTLY_RELEASE_PAGE,
        }
    }

    pub(crate) fn from_key(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Self::Stable),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }
}

/// 当前二进制的版本号。
///
/// Nightly 构建在编译期通过 `CAM4U_BUILD_VERSION` 注入
/// `0.2.6-nightly.20261218.42` 这类版本号；普通构建回落到 `Cargo.toml`。
pub(crate) fn app_version() -> &'static str {
    option_env!("CAM4U_BUILD_VERSION")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// 当前构建是否允许检查更新。
///
/// debug 构建默认跳过，避免开发时覆盖本地二进制；设置 `CAM4U_UPDATE_DEV=1`
/// 联调时使用。release 构建始终允许。
pub(crate) fn updates_enabled() -> bool {
    !cfg!(debug_assertions) || crate::util::env_flag("CAM4U_UPDATE_DEV")
}

/// 当前二进制是从哪个渠道构建的。
///
/// 版本号是渠道的单点真源：Nightly 构建注入的版本一定带 `-nightly.`
/// 预发布段。这样版本和渠道不会因为两个构建期变量不同步而错位。
pub(crate) fn build_channel() -> UpdateChannel {
    channel_from_version(app_version())
}

fn channel_from_version(version: &str) -> UpdateChannel {
    let prerelease = version
        .split_once('-')
        .map(|(_, rest)| rest.split('+').next().unwrap_or(rest));
    if prerelease.is_some_and(|pre| pre.starts_with("nightly.")) {
        UpdateChannel::Nightly
    } else {
        UpdateChannel::Stable
    }
}

/// 这次检查结果是否值得提示用户。
///
/// 普通升级只在版本更高时提示；切换渠道时即使版本更低（nightly → stable）
/// 也要提示，否则用户永远回不到 stable。但切换提示只在手动检查/主动切换
/// 渠道时出现，避免“上次选了 nightly 还没安装”每次启动都变成降级提醒。
fn should_prompt_update(
    is_update: bool,
    target: UpdateChannel,
    build: UpdateChannel,
    manual: bool,
) -> bool {
    is_update || (manual && target != build)
}

fn runtime_manifest_override() -> Option<String> {
    if !updates_enabled() {
        return None;
    }
    std::env::var("CAM4U_UPDATE_MANIFEST")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub(crate) struct ResolvedManifest {
    url: String,
    is_dev_override: bool,
}

fn resolve_manifest(channel: UpdateChannel, runtime_override: Option<&str>) -> ResolvedManifest {
    let pick = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    if let Some(url) = pick(runtime_override) {
        return ResolvedManifest {
            url,
            is_dev_override: true,
        };
    }
    let url = match channel {
        UpdateChannel::Stable => pick(option_env!("CAM4U_UPDATE_MANIFEST"))
            .unwrap_or_else(|| DEFAULT_STABLE_MANIFEST.to_string()),
        UpdateChannel::Nightly => DEFAULT_NIGHTLY_MANIFEST.to_string(),
    };
    ResolvedManifest {
        url,
        is_dev_override: false,
    }
}

/// 解析某个渠道的更新清单地址和来源。
///
/// 运行时 `CAM4U_UPDATE_MANIFEST` 只在 debug 构建或显式设置 `CAM4U_UPDATE_DEV`
/// 时生效，避免 release 用户被启动环境悄悄改到任意更新源。否则使用构建期常量，
/// 最后回退到官方地址。
pub(crate) fn manifest_for_channel(channel: UpdateChannel) -> ResolvedManifest {
    resolve_manifest(channel, runtime_manifest_override().as_deref())
}

fn channel_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|directory| directory.join("cam4u").join(CHANNEL_FILE))
}

/// 读取用户保存的渠道；没有保存过或文件损坏时使用 `fallback`。
pub(crate) fn load_channel_from(path: &std::path::Path, fallback: UpdateChannel) -> UpdateChannel {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|value| UpdateChannel::from_key(&value))
        .unwrap_or(fallback)
}

pub(crate) fn load_channel() -> UpdateChannel {
    channel_path()
        .map(|path| load_channel_from(&path, build_channel()))
        .unwrap_or_else(build_channel)
}

/// 保存用户选择的渠道。
///
/// 先写同目录临时文件再 rename：崩溃或断电不会留下半截偏好文件。
pub(crate) fn save_channel_to(
    path: &std::path::Path,
    channel: UpdateChannel,
) -> std::io::Result<()> {
    let result = (|| -> std::io::Result<()> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let temp_path = path.with_extension("tmp");
        if let Err(error) = std::fs::write(&temp_path, format!("{}\n", channel.key())) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&temp_path, path) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(error);
        }
        Ok(())
    })();
    result
        .map_err(|error| std::io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

pub(crate) fn save_channel(channel: UpdateChannel) -> std::io::Result<()> {
    let path = channel_path().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "system config directory is unavailable",
        )
    })?;
    save_channel_to(&path, channel)
}

/// 启动后延迟多久再检查，避免和相机枚举、首帧渲染抢资源。
const STARTUP_DELAY: Duration = Duration::from_secs(3);

/// 清单很小，10 秒足够；超时用于避免启动检查长期挂起。
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// 更新包是几十 MB 的归档，慢网络下 10 秒会必然失败；
/// 下载/替换使用独立的、更宽松的超时。注意这是整个请求的总超时
/// （连接 + 下载），下载期间更新对话框会锁定，用户不能取消。
const INSTALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub(crate) struct AvailableUpdate {
    pub version: String,
    pub date: Option<String>,
    pub notes_url: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum UpdateEvent {
    Available(AvailableUpdate),
    UpToDate,
    CheckFailed(String),
    Progress { downloaded: u64, total: Option<u64> },
    Installed,
    InstallFailed(String),
}

/// 替换完成后重启到新版本。
///
/// 成功时不会返回（Unix 用 `exec`，Windows 启动新进程后退出）；返回 `Err`
/// 表示重启没有启动成功，调用方应把原因展示给用户。
///
/// 这里包一层，让 `self_update` 只出现在更新模块；UI 不再直接依赖它的返回类型。
pub(crate) fn restart() -> Result<(), String> {
    self_update::restart::restart()
        .map_err(|error| error.to_string())
        .map(|never| match never {})
}

fn describe_error(error: &self_update::Error) -> String {
    match error {
        self_update::Error::AppTranslocated { .. } => {
            t!("update_err.macos_translocated").to_string()
        }
        self_update::Error::InstallPathNotWritable { path, .. } => {
            let path = path.display().to_string();
            t!("update_err.not_writable", path = path).to_string()
        }
        self_update::Error::NotFound { url, .. } => {
            t!("update_err.not_found", url = url).to_string()
        }
        self_update::Error::Unauthorized { status, url, .. } => {
            t!("update_err.unauthorized", status = status, url = url).to_string()
        }
        self_update::Error::RateLimited { .. } => t!("update_err.rate_limited").to_string(),
        self_update::Error::HttpStatus { status, url, .. } => {
            t!("update_err.http_status", status = status, url = url).to_string()
        }
        self_update::Error::NoReleaseFound { target, .. } => match target {
            Some(target) => t!("update_err.no_package_for_target", target = target).to_string(),
            None => t!("update_err.no_package").to_string(),
        },
        self_update::Error::ChecksumMismatch { .. } => {
            t!("update_err.checksum_mismatch").to_string()
        }
        self_update::Error::NoAppBundle { .. } => t!("update_err.no_app_bundle").to_string(),
        self_update::Error::Transport(error) => {
            t!("update_err.transport", error = error).to_string()
        }
        self_update::Error::InvalidResponse { source, .. } => {
            t!("update_err.invalid_response", error = source).to_string()
        }
        self_update::Error::Json(error) => t!("update_err.invalid_json", error = error).to_string(),
        self_update::Error::SemVer(error) => {
            t!("update_err.invalid_version", error = error).to_string()
        }
        self_update::Error::Io(error) => {
            let mut message = t!("update_err.io", error = error).to_string();
            if let Some(hint) = crate::domain::error::io_hint(error.kind()) {
                message.push(' ');
                message.push_str(&hint);
            }
            message
        }
        _ => error.to_string(),
    }
}

fn updater_builder(
    manifest_url: &str,
    timeout: Duration,
) -> self_update::backends::manifest::UpdateBuilder {
    let mut builder = self_update::backends::manifest::Update::configure();
    builder
        .manifest_url(manifest_url)
        .bin_name("cam4u")
        .current_version(app_version())
        .timeout(timeout)
        .unattended();

    // macOS 的发布包是 cam4u.app 目录，必须整包替换；
    // 只替换 Contents/MacOS/cam4u 会破坏签名和资源。
    #[cfg(target_os = "macos")]
    builder.bundle_path_in_archive("cam4u.app");

    builder
}

/// 在后台线程执行一次更新动作，并保证 UI 一定能收到终态事件。
///
/// 检查/下载共用同一套线程、panic 和启动失败处理，避免两条路径各自兜底。
fn spawn_worker(
    name: &'static str,
    tx: Sender<UpdateEvent>,
    failure: fn(String) -> UpdateEvent,
    task: impl FnOnce() -> Result<UpdateEvent, String> + Send + 'static,
) {
    let thread_tx = tx.clone();
    let spawned = std::thread::Builder::new()
        .name(name.to_string())
        .spawn(move || {
            let event = match catch_unwind(AssertUnwindSafe(task)) {
                Ok(Ok(event)) => event,
                Ok(Err(message)) => failure(message),
                // 后台线程 panic 时也要给出终态，否则 UI 会永远停在 Checking /
                // Downloading。
                Err(payload) => failure(
                    t!(
                        "update_err.worker_panicked",
                        detail = panic_message(payload.as_ref())
                    )
                    .to_string(),
                ),
            };
            let _ = thread_tx.send_blocking(event);
        });

    if let Err(error) = spawned {
        // 线程都没起来时也必须让 UI 离开进行中状态，而不是把错误抛回 UI 线程。
        let _ = tx.send_blocking(failure(
            t!("update_err.worker_start_failed", error = error).to_string(),
        ));
    }
}

pub(crate) fn spawn_check(tx: Sender<UpdateEvent>, channel: UpdateChannel, manual: bool) {
    spawn_worker("update-check", tx, UpdateEvent::CheckFailed, move || {
        if !manual {
            std::thread::sleep(STARTUP_DELAY);
        }

        let manifest = manifest_for_channel(channel);
        let updater = updater_builder(&manifest.url, CHECK_TIMEOUT)
            .build()
            .map_err(|error| describe_error(&error))?;

        // 先取清单里的最新版本，再判断它是否“比当前版本新”。
        // 只看 is_update_available() 拿不到版本号，也就无法在切换渠道时
        // 展示目标版本（nightly → stable 常常是降级，semver 会判定为“已最新”）。
        let releases = updater
            .get_latest_release()
            .map_err(|error| describe_error(&error))?;
        let release = releases
            .latest()
            .ok_or_else(|| t!("update_err.no_package").to_string())?;
        let version = release.version();

        // 渠道和版本号必须自洽：stable 渠道只应出现正式版，nightly 渠道
        // 只应出现 nightly 预发布。联调地址不校验，方便用同一份 mock
        // 清单测试两个渠道。
        if !manifest.is_dev_override && channel_from_version(version) != channel {
            return Err(t!(
                "update_err.channel_mismatch",
                version = version,
                channel = channel.label()
            )
            .to_string());
        }

        let is_update = releases
            .is_update_available()
            .map_err(|error| describe_error(&error))?;

        // 普通升级只在版本更高时提示；切换渠道只在手动检查/主动切换时提示。
        if !should_prompt_update(is_update, channel, build_channel(), manual) {
            return Ok(UpdateEvent::UpToDate);
        }

        Ok(UpdateEvent::Available(AvailableUpdate {
            version: version.to_string(),
            date: (!release.date().is_empty()).then(|| release.date().to_string()),
            notes_url: release.release_notes_url().map(str::to_string),
        }))
    });
}

pub(crate) fn spawn_install(tx: Sender<UpdateEvent>, channel: UpdateChannel, version: String) {
    let progress_tx = tx.clone();
    spawn_worker(
        "update-install",
        tx,
        UpdateEvent::InstallFailed,
        move || {
            // 精确安装用户确认的版本：跨渠道降级（nightly → stable）时
            // semver 认为目标版本更低，普通“选最新且更高”的逻辑会跳过它；
            // release_tag 直接按版本号从清单里取，不依赖版本比较。
            let manifest = manifest_for_channel(channel);
            let mut builder = updater_builder(&manifest.url, INSTALL_TIMEOUT);
            builder.release_tag(version);
            builder.progress_callback(move |downloaded, total| {
                let _ = progress_tx.try_send(UpdateEvent::Progress { downloaded, total });
            });

            let updater = builder.build().map_err(|error| describe_error(&error))?;
            let status = updater.update().map_err(|error| describe_error(&error))?;
            Ok(if status.is_updated() {
                UpdateEvent::Installed
            } else {
                UpdateEvent::UpToDate
            })
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{
      "schema": 1,
      "releases": [
        {
          "version": "0.2.0",
          "date": "2026-12-11T00:00:00Z",
          "notes_url": "https://github.com/bookshiyi/cam4u/releases/tag/v0.2.0",
          "assets": [
            { "name": "cam4u-x86_64-unknown-linux-gnu.tar.gz", "url": "cam4u-x86_64-unknown-linux-gnu.tar.gz", "digest": "sha256:00" },
            { "name": "cam4u-aarch64-unknown-linux-gnu.tar.gz", "url": "cam4u-aarch64-unknown-linux-gnu.tar.gz", "digest": "sha256:01" },
            { "name": "cam4u-x86_64-apple-darwin.tar.gz", "url": "cam4u-x86_64-apple-darwin.tar.gz", "digest": "sha256:02" },
            { "name": "cam4u-aarch64-apple-darwin.tar.gz", "url": "cam4u-aarch64-apple-darwin.tar.gz", "digest": "sha256:03" },
            { "name": "cam4u-x86_64-pc-windows-msvc.zip", "url": "cam4u-x86_64-pc-windows-msvc.zip", "digest": "sha256:04" },
            { "name": "cam4u-aarch64-pc-windows-msvc.zip", "url": "cam4u-aarch64-pc-windows-msvc.zip", "digest": "sha256:05" }
          ]
        }
      ]
    }"#;

    #[test]
    fn update_channel_keys_round_trip() {
        for channel in [UpdateChannel::Stable, UpdateChannel::Nightly] {
            assert_eq!(UpdateChannel::from_key(channel.key()), Some(channel));
        }
        assert_eq!(
            UpdateChannel::from_key(" NIGHTLY\n"),
            Some(UpdateChannel::Nightly)
        );
        assert_eq!(UpdateChannel::from_key("beta"), None);
    }

    #[test]
    fn each_channel_has_its_own_manifest() {
        assert!(DEFAULT_STABLE_MANIFEST.ends_with("/releases/latest/download/latest.json"));
        let nightly = resolve_manifest(UpdateChannel::Nightly, None);
        assert_eq!(nightly.url, DEFAULT_NIGHTLY_MANIFEST);
        assert!(!nightly.is_dev_override);

        // 运行时覆盖（联调）对两个渠道都生效，优先级最高。
        let mock = resolve_manifest(UpdateChannel::Stable, Some("  http://mock/latest.json  "));
        assert_eq!(mock.url, "http://mock/latest.json");
        assert!(mock.is_dev_override);
    }

    #[test]
    fn channel_is_derived_from_the_binary_version() {
        assert_eq!(channel_from_version("0.2.6"), UpdateChannel::Stable);
        assert_eq!(
            channel_from_version("0.2.6-nightly.20261218.7"),
            UpdateChannel::Nightly
        );
        // 非 nightly 的预发布不应被误判成 nightly。
        assert_eq!(
            channel_from_version("0.2.6-beta-nightly.1"),
            UpdateChannel::Stable
        );
    }

    #[test]
    fn only_prompt_auto_checks_for_upgrades() {
        use UpdateChannel::{Nightly, Stable};

        // 同渠道：只有版本更高才提示，与手动/自动无关。
        for manual in [false, true] {
            assert!(should_prompt_update(true, Stable, Stable, manual));
            assert!(!should_prompt_update(false, Stable, Stable, manual));
            assert!(should_prompt_update(true, Nightly, Nightly, manual));
            assert!(!should_prompt_update(false, Nightly, Nightly, manual));
        }

        // 跨渠道且版本更高：自动检查也提示真实升级。
        assert!(should_prompt_update(true, Nightly, Stable, false));
        assert!(should_prompt_update(true, Stable, Nightly, false));

        // 跨渠道且版本不高（切换/降级）：只在手动检查或主动切换后提示。
        assert!(should_prompt_update(false, Stable, Nightly, true));
        assert!(should_prompt_update(false, Nightly, Stable, true));
        assert!(!should_prompt_update(false, Stable, Nightly, false));
        assert!(!should_prompt_update(false, Nightly, Stable, false));
    }

    #[test]
    fn channel_file_round_trips_and_recovers_from_garbage() {
        let dir =
            std::env::temp_dir().join(format!("cam4u-update-channel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("cam4u").join("update-channel");

        // 文件不存在时使用调用方给出的默认渠道。
        assert_eq!(
            load_channel_from(&path, UpdateChannel::Stable),
            UpdateChannel::Stable
        );
        assert_eq!(
            load_channel_from(&path, UpdateChannel::Nightly),
            UpdateChannel::Nightly
        );

        save_channel_to(&path, UpdateChannel::Nightly).unwrap();
        assert_eq!(
            load_channel_from(&path, UpdateChannel::Stable),
            UpdateChannel::Nightly
        );
        assert!(!path.with_extension("tmp").exists());

        // 覆盖写入走 rename，不残留旧内容。
        save_channel_to(&path, UpdateChannel::Stable).unwrap();
        assert_eq!(
            load_channel_from(&path, UpdateChannel::Nightly),
            UpdateChannel::Stable
        );

        // 损坏文件回落到调用方给出的默认渠道。
        std::fs::write(&path, "not-a-channel").unwrap();
        assert_eq!(
            load_channel_from(&path, UpdateChannel::Nightly),
            UpdateChannel::Nightly
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nightly_versions_sort_below_stable_but_increase_daily() {
        use self_update::version::bump_is_greater;

        // Nightly 是同一 base version 的预发布，semver 认为它比稳定版低。
        assert!(
            !bump_is_greater("0.2.6", "0.2.6-nightly.20261218.7").unwrap(),
            "nightly must not be selected by a normal stable check"
        );
        // 同一渠道内仍然按日期/run id 正常递增。
        assert!(bump_is_greater("0.2.6-nightly.20261217.1", "0.2.6-nightly.20261218.7").unwrap());
    }

    #[test]
    fn worker_panic_becomes_a_terminal_failure_event() {
        let (tx, rx) = async_channel::bounded(1);
        spawn_worker(
            "update-worker-test",
            tx,
            UpdateEvent::CheckFailed,
            || -> Result<UpdateEvent, String> { panic!("boom") },
        );

        let event = rx.recv_blocking().expect("worker sends a terminal event");
        assert!(
            matches!(event, UpdateEvent::CheckFailed(ref message) if message.contains("boom")),
            "unexpected event: {event:?}"
        );
    }

    #[test]
    fn manifest_selects_the_asset_for_each_platform() {
        let releases = self_update::backends::manifest::parse_manifest(
            MANIFEST,
            "https://example.test/latest.json",
        )
        .expect("manifest should parse");
        let release = releases.first().expect("one release");

        assert_eq!(release.version(), "0.2.0");
        assert_eq!(
            release.release_notes_url(),
            Some("https://github.com/bookshiyi/cam4u/releases/tag/v0.2.0")
        );

        for target in [
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
            "x86_64-apple-darwin",
            "aarch64-apple-darwin",
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
        ] {
            let asset = release
                .asset_for(target, None)
                .unwrap_or_else(|| panic!("missing asset for {target}"));
            assert_eq!(
                asset.name(),
                format!(
                    "cam4u-{target}{}",
                    if target.contains("windows") {
                        ".zip"
                    } else {
                        ".tar.gz"
                    }
                )
            );
        }
    }
}
