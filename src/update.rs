//! 更新服务：读取 GitHub Release 的 `latest.json`，下载、校验并替换当前安装。
//!
//! macOS 的发布包是 `cam4u.app` 目录，替换的是整个 app bundle，而不是单个二进制。
//!
//! 这一层不依赖 GPUI，方便单独测试；UI 状态、对话框和应用编排在 `app` 模块。
//!
//! 更新说明不单独维护文件：`latest.json` 的 `notes_url` 指向该版本的
//! Release 页面，由发布流水线生成。

use std::time::Duration;

use async_channel::Sender;
use rust_i18n::t;

/// 发布流水线可以用 `CAM4U_UPDATE_MANIFEST` 覆盖，方便本地联调。
const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/bookshiyi/cam4u/releases/latest/download/latest.json";

/// 启动后延迟多久再检查，避免和相机枚举、首帧渲染抢资源。
const STARTUP_DELAY: Duration = Duration::from_secs(3);

/// 解析更新清单地址。
///
/// 运行时 `CAM4U_UPDATE_MANIFEST` 只在 debug 构建或显式设置 `CAM4U_UPDATE_DEV`
/// 时生效，避免 release 用户被启动环境悄悄改到任意更新源。否则使用构建期常量，
/// 最后回退到官方地址。
pub(crate) fn manifest_url() -> String {
    let allow_runtime_override =
        cfg!(debug_assertions) || crate::util::env_flag("CAM4U_UPDATE_DEV");
    if allow_runtime_override
        && let Some(value) = std::env::var("CAM4U_UPDATE_MANIFEST")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    {
        return value;
    }

    option_env!("CAM4U_UPDATE_MANIFEST")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_MANIFEST_URL)
        .to_string()
}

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

fn updater_builder(manifest_url: &str) -> self_update::backends::manifest::UpdateBuilder {
    let mut builder = self_update::backends::manifest::Update::configure();
    builder
        .manifest_url(manifest_url)
        .bin_name("cam4u")
        .current_version(env!("CARGO_PKG_VERSION"))
        .timeout(Duration::from_secs(10))
        .unattended();

    // macOS 的发布包是 cam4u.app 目录，必须整包替换；
    // 只替换 Contents/MacOS/cam4u 会破坏签名和资源。
    #[cfg(target_os = "macos")]
    builder.bundle_path_in_archive("cam4u.app");

    builder
}

pub(crate) fn spawn_check(tx: Sender<UpdateEvent>, manifest_url: String, delayed: bool) {
    std::thread::spawn(move || {
        if delayed {
            std::thread::sleep(STARTUP_DELAY);
        }

        let result = (|| -> Result<Option<AvailableUpdate>, String> {
            let updater = updater_builder(&manifest_url)
                .build()
                .map_err(|error| describe_error(&error))?;
            let release = updater
                .is_update_available()
                .map_err(|error| describe_error(&error))?;

            Ok(release.map(|release| AvailableUpdate {
                version: release.version().to_string(),
                date: (!release.date().is_empty()).then(|| release.date().to_string()),
                notes_url: release.release_notes_url().map(str::to_string),
            }))
        })();

        let event = match result {
            Ok(Some(info)) => UpdateEvent::Available(info),
            Ok(None) => UpdateEvent::UpToDate,
            Err(error) => UpdateEvent::CheckFailed(error),
        };
        let _ = tx.send_blocking(event);
    });
}

pub(crate) fn spawn_install(tx: Sender<UpdateEvent>, manifest_url: String) {
    std::thread::spawn(move || {
        let result = (|| -> Result<(), String> {
            let progress_tx = tx.clone();
            let mut builder = updater_builder(&manifest_url);
            builder.progress_callback(move |downloaded, total| {
                let _ = progress_tx.try_send(UpdateEvent::Progress { downloaded, total });
            });

            let updater = builder.build().map_err(|error| describe_error(&error))?;
            let status = updater.update().map_err(|error| describe_error(&error))?;

            if status.is_updated() {
                let _ = tx.send_blocking(UpdateEvent::Installed);
            } else {
                let _ = tx.send_blocking(UpdateEvent::UpToDate);
            }
            Ok(())
        })();

        if let Err(error) = result {
            let _ = tx.send_blocking(UpdateEvent::InstallFailed(error));
        }
    });
}

#[cfg(test)]
mod tests {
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
