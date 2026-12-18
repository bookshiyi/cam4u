//! 定位 ffmpeg 可执行文件。
//!
//! 从 Finder 启动的 GUI 进程继承 launchd 的 PATH（只有 /usr/bin:/bin:/usr/sbin:/sbin），
//! Homebrew 的 /opt/homebrew/bin 不在里面，所以不能只靠 PATH 查找。
//!
//! 顺序：`CAM4U_FFMPEG` → 固定目录（Unix）→ PATH。

use std::env;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

/// 用户可显式指定：CAM4U_FFMPEG=/path/to/ffmpeg
const OVERRIDE: &str = "CAM4U_FFMPEG";

/// 查找失败的原因。两种情况给出的提示不同，所以不用 `Option` 合并掉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Missing {
    /// `CAM4U_FFMPEG` 已设置但指向的文件不可执行。
    ///
    /// 此时不回退到其它位置：用户显式指定过路径，静默换成别的 ffmpeg
    /// 只会让配置错误更难发现。
    OverrideNotExecutable(PathBuf),
    /// 固定目录和 PATH 里都没有可执行的 ffmpeg。
    NotFound,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OverrideNotExecutable(path) => write!(
                f,
                "CAM4U_FFMPEG 指向的 {} 不可执行：请修正或删除该环境变量",
                path.display()
            ),
            Self::NotFound => write!(
                f,
                "未找到 ffmpeg：已查找 {}；可用 CAM4U_FFMPEG 指定路径，或 macOS 上 `brew install ffmpeg`",
                search_summary()
            ),
        }
    }
}

/// 返回可执行的 ffmpeg 路径；失败原因由调用方转成带提示的错误。
pub(crate) fn resolve() -> Result<PathBuf, Missing> {
    let result = resolve_in(env::var_os(OVERRIDE), env::var_os("PATH"));
    if let Ok(path) = &result {
        log::debug!("using ffmpeg at {}", path.display());
    }
    result
}

/// [`resolve`] 的纯函数版本，便于在不改动进程环境的情况下测试。
fn resolve_in(
    override_var: Option<OsString>,
    path_var: Option<OsString>,
) -> Result<PathBuf, Missing> {
    if let Some(value) = override_var {
        let path = PathBuf::from(value);
        return if is_executable(&path) {
            Ok(path)
        } else {
            Err(Missing::OverrideNotExecutable(path))
        };
    }
    find_in(candidate_dirs(path_var)).ok_or(Missing::NotFound)
}

/// 按顺序返回第一个可执行的 ffmpeg。
///
/// 固定目录排在 PATH 前面：GUI 进程的 PATH 往往是空的或过时的，固定目录更可靠；
/// 需要指定别的版本时用 [`OVERRIDE`]。
fn find_in(dirs: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let name = exe_name();
    dirs.into_iter()
        .map(|dir| dir.join(&name))
        .find(|path| is_executable(path))
}

#[cfg(unix)]
const FIXED_DIRS: [&str; 2] = [
    "/opt/homebrew/bin", // Apple Silicon Homebrew
    "/usr/local/bin",    // Intel Homebrew / 手工安装
];

#[cfg(unix)]
const LAST_FIXED_DIR: &str = "/usr/bin"; // 极少见，兜底

fn candidate_dirs(path_var: Option<OsString>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(unix)]
    {
        dirs.extend(FIXED_DIRS.map(PathBuf::from));
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join(".local/bin")); // cargo/pipx 等
        }
        dirs.push(PathBuf::from(LAST_FIXED_DIR));
    }
    // 最后才退回到 PATH（从终端启动时才有意义）
    if let Some(path) = path_var.as_deref() {
        dirs.extend(env::split_paths(path));
    }
    // 空条目在 POSIX 里表示当前目录；GUI 进程的 cwd 是 `/`，按目录解析没意义。
    dirs.retain(|dir| !dir.as_os_str().is_empty());
    dirs
}

/// 供错误文案使用的查找范围描述，直接从 [`candidate_dirs`] 派生。
fn search_summary() -> String {
    #[cfg(unix)]
    {
        // 根目录（容器里的 HOME=/）缩写成 `~/` 会把 /usr/bin 显示成 ~/usr/bin。
        let home = dirs::home_dir().filter(|home| home.parent().is_some());
        let parts: Vec<String> = candidate_dirs(None)
            .into_iter()
            .map(|dir| {
                home.as_deref()
                    .and_then(|home| dir.strip_prefix(home).ok())
                    .filter(|relative| !relative.as_os_str().is_empty())
                    .map_or_else(
                        || dir.display().to_string(),
                        |relative| format!("~/{}", relative.display()),
                    )
            })
            .collect();
        format!("{} 与 PATH", parts.join("、"))
    }
    #[cfg(not(unix))]
    {
        "PATH".to_string()
    }
}

fn exe_name() -> String {
    format!("ffmpeg{}", env::consts::EXE_SUFFIX)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn fake_ffmpeg(label: &str, mode: u32) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("cam4u-ffmpeg-{label}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("ffmpeg");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(mode)).unwrap();
        (dir, fake)
    }

    #[cfg(unix)]
    #[test]
    fn error_text_lists_the_same_search_directories() {
        let dirs = candidate_dirs(None);
        assert!(
            dirs.starts_with(&FIXED_DIRS.map(PathBuf::from)),
            "fixed dirs must be searched first: {dirs:?}"
        );
        assert!(dirs.contains(&PathBuf::from(LAST_FIXED_DIR)));

        let summary = search_summary();
        let home = dirs::home_dir().filter(|home| home.parent().is_some());
        for dir in candidate_dirs(None) {
            let display = home
                .as_deref()
                .and_then(|home| dir.strip_prefix(home).ok())
                .filter(|relative| !relative.as_os_str().is_empty())
                .map_or_else(
                    || dir.display().to_string(),
                    |relative| format!("~/{}", relative.display()),
                );
            assert!(
                summary.contains(&display),
                "{display} missing from {summary}"
            );
        }
        assert!(summary.contains("PATH"));
    }

    #[cfg(unix)]
    #[test]
    fn finds_executable_in_candidate_dirs() {
        let (dir, fake) = fake_ffmpeg("found", 0o755);
        assert_eq!(find_in([dir.clone()]), Some(fake));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn skips_non_executable_and_continues() {
        let (first, _) = fake_ffmpeg("noexec", 0o644);
        let (second, fake) = fake_ffmpeg("exec", 0o755);
        assert_eq!(find_in([first.clone(), second.clone()]), Some(fake));
        std::fs::remove_dir_all(&first).ok();
        std::fs::remove_dir_all(&second).ok();
    }

    #[cfg(unix)]
    #[test]
    fn override_wins_over_path() {
        let (dir, fake) = fake_ffmpeg("override", 0o755);
        let (other, _) = fake_ffmpeg("override-other", 0o755);
        let result = resolve_in(
            Some(fake.clone().into_os_string()),
            Some(other.clone().into_os_string()),
        );
        assert_eq!(result, Ok(fake));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&other).ok();
    }

    #[cfg(unix)]
    #[test]
    fn broken_override_does_not_fall_back_to_path() {
        let (bad_dir, bad) = fake_ffmpeg("override-bad", 0o644);
        let (good_dir, _) = fake_ffmpeg("override-good", 0o755);
        let result = resolve_in(
            Some(bad.clone().into_os_string()),
            Some(good_dir.clone().into_os_string()),
        );
        assert_eq!(result, Err(Missing::OverrideNotExecutable(bad)));
        std::fs::remove_dir_all(&bad_dir).ok();
        std::fs::remove_dir_all(&good_dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn path_entries_come_after_fixed_dirs() {
        // PATH 只是兜底：固定目录必须排在它前面，否则 GUI 场景下
        // 终端继承来的 PATH 会先命中。
        let (dir, _) = fake_ffmpeg("path-order", 0o755);
        let dirs = candidate_dirs(Some(dir.clone().into_os_string()));
        assert_eq!(dirs.last(), Some(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn empty_path_entries_are_ignored() {
        let (dir, _) = fake_ffmpeg("empty-path", 0o755);
        let path = OsString::from(format!("::{}", dir.display()));
        let dirs = candidate_dirs(Some(path));
        assert!(dirs.iter().all(|dir| !dir.as_os_str().is_empty()));
        assert!(dirs.contains(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn not_found_message_lists_every_fixed_dir() {
        let dirs = candidate_dirs(None);
        // Windows 上只查 PATH；这里验证 Unix 分支的文案不落后于候选目录。
        let message = Missing::NotFound.to_string();
        for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
            assert!(dirs.contains(&PathBuf::from(dir)));
            assert!(message.contains(dir), "{message}");
        }
        if dirs::home_dir().is_some() {
            assert!(message.contains("~/.local/bin"), "{message}");
        }
        assert!(message.contains("PATH"));
    }

    #[cfg(unix)]
    #[test]
    fn ignores_non_executable() {
        let (dir, fake) = fake_ffmpeg("noexec-only", 0o644);
        assert!(!is_executable(&fake));
        assert_eq!(find_in([dir.clone()]), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
