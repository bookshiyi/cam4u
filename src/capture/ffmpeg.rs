//! 定位 ffmpeg 并选择录像用的 H.264 编码器。
//!
//! 查找 ffmpeg：从 Finder 启动的 GUI 进程继承 launchd 的 PATH（只有
//! /usr/bin:/bin:/usr/sbin:/sbin），Homebrew 的 /opt/homebrew/bin 不在里面，
//! 所以不能只靠 PATH 查找。顺序：`CAM4U_FFMPEG` → 固定目录（Unix）→ PATH。
//!
//! 编码器策略（不做自动探测，也不在运行时回退）：
//! - `CAM4U_FFMPEG_ENCODER` 在每次创建录像时都会校验（包括 MJPG 录像），
//!   非 UTF-8 或未知值都直接返回可操作的错误；
//! - MJPG 相机固定 `-c:v copy`，合法编码器值不会生成任何编码参数；
//! - 其他格式默认使用软件编码器 `libx264`；
//! - `CAM4U_FFMPEG_ENCODER` 可显式选择 `libx264` 或硬件编码器
//!   （`nvenc` / `qsv` / `vaapi` / `videotoolbox` / `mf`，也接受完整编码器名）；
//! - 硬件编码器按名称直接交给 ffmpeg，若 ffmpeg 构建、设备或驱动不支持，
//!   录像创建/写入会失败并由现有错误上报展示，不会静默换成 `libx264`。

use std::env::{self, VarError};
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

/// 用户可显式指定：CAM4U_FFMPEG=/path/to/ffmpeg
const OVERRIDE: &str = "CAM4U_FFMPEG";

/// 用户可指定录像使用的 H.264 编码器：`libx264`（默认）或
/// `nvenc` / `qsv` / `vaapi` / `videotoolbox` / `mf` 及其完整编码器名。
/// 每次录像创建（含 MJPEG）都会校验；非 UTF-8 或未知值报错，不做自动探测或静默回退；
/// MJPEG 合法时仍固定 `-c:v copy`，不使用所选编码器参数。
pub(crate) const ENCODER_OVERRIDE: &str = "CAM4U_FFMPEG_ENCODER";

/// VAAPI 默认渲染节点。
///
/// 当前固定为常见的首个渲染节点；机器上的节点不同时用 ffmpeg 的其他输入/设备配置
/// 或保持软件编码。不要为此引入自动设备探测。
const VAAPI_DEVICE: &str = "/dev/dri/renderD128";

/// 支持的非 MJPEG 录像 H.264 编码器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum H264Encoder {
    Libx264,
    Nvenc,
    Qsv,
    Vaapi,
    VideoToolbox,
    MediaFoundation,
}

impl H264Encoder {
    pub(crate) fn codec_name(self) -> &'static str {
        match self {
            Self::Libx264 => "libx264",
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Vaapi => "h264_vaapi",
            Self::VideoToolbox => "h264_videotoolbox",
            Self::MediaFoundation => "h264_mf",
        }
    }

    /// 解析 `CAM4U_FFMPEG_ENCODER` 的值。
    ///
    /// 未设置或空白时为默认 `libx264`；支持短名（`nvenc` 等）和完整编码器名
    /// （`h264_nvenc` 等）。其它值（包括已移除的 `auto`）返回可操作的错误。
    pub(crate) fn from_env_value(value: Option<&str>) -> Result<Self, String> {
        let Some(raw) = value else {
            return Ok(Self::Libx264);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::Libx264);
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "libx264" => Ok(Self::Libx264),
            "nvenc" | "h264_nvenc" => Ok(Self::Nvenc),
            "qsv" | "h264_qsv" => Ok(Self::Qsv),
            "vaapi" | "h264_vaapi" => Ok(Self::Vaapi),
            "videotoolbox" | "h264_videotoolbox" => Ok(Self::VideoToolbox),
            "mf" | "h264_mf" => Ok(Self::MediaFoundation),
            _ => Err(format!(
                "{ENCODER_OVERRIDE}={raw:?} 不受支持；可选值：{}（短名或完整编码器名）",
                Self::supported_names()
            )),
        }
    }

    /// VAAPI 需要先指定渲染节点；其它编码器返回 `None`。
    pub(crate) fn vaapi_device(self) -> Option<&'static str> {
        (self == Self::Vaapi).then_some(VAAPI_DEVICE)
    }

    /// 放在 `-i` 之后、输出容器之前的编码参数。
    pub(crate) fn output_args(self) -> &'static [&'static str] {
        match self {
            Self::Libx264 => &[
                "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p",
            ],
            Self::Nvenc => &["-c:v", "h264_nvenc", "-pix_fmt", "yuv420p"],
            Self::Qsv => &["-c:v", "h264_qsv", "-pix_fmt", "nv12"],
            Self::Vaapi => &["-vf", "format=nv12,hwupload", "-c:v", "h264_vaapi"],
            Self::VideoToolbox => &["-c:v", "h264_videotoolbox", "-pix_fmt", "yuv420p"],
            Self::MediaFoundation => &["-c:v", "h264_mf", "-pix_fmt", "nv12"],
        }
    }

    fn supported_names() -> &'static str {
        "libx264, nvenc/h264_nvenc, qsv/h264_qsv, vaapi/h264_vaapi, videotoolbox/h264_videotoolbox, mf/h264_mf"
    }
}

/// 从 `CAM4U_FFMPEG_ENCODER` 的读取结果解析编码器。
///
/// 未设置（`VarError::NotPresent`）时使用默认 `libx264`；非 UTF-8 值
/// （`VarError::NotUnicode`）和未知字符串一样返回可操作的错误，绝不静默回退。
pub(crate) fn encoder_from_env_result(
    requested: Result<String, VarError>,
) -> Result<H264Encoder, String> {
    match requested {
        Ok(value) => H264Encoder::from_env_value(Some(&value)),
        Err(VarError::NotPresent) => H264Encoder::from_env_value(None),
        Err(VarError::NotUnicode(raw)) => Err(format!(
            "{ENCODER_OVERRIDE} 的值不是有效的 UTF-8：{raw:?}；可选值：{}（短名或完整编码器名）",
            H264Encoder::supported_names()
        )),
    }
}

/// 读取并校验 `CAM4U_FFMPEG_ENCODER`。
///
/// 只做名称映射，不探测 ffmpeg 是否真的支持某个硬件编码器，也不回退到
/// `libx264`；不可用时由 ffmpeg 在录制创建/写入阶段报错。录像创建时即使
/// 是 MJPEG 输入也会调用本函数，确保非法配置始终报错。
pub(crate) fn selected_encoder() -> Result<H264Encoder, String> {
    encoder_from_env_result(env::var(ENCODER_OVERRIDE))
}

/// 记录实际用于非 MJPEG 录像的编码器选择。
pub(crate) fn log_selected_encoder(encoder: H264Encoder) {
    if encoder == H264Encoder::Libx264 {
        log::debug!("recording encoder: libx264");
    } else {
        log::info!(
            "recording encoder: {} (from {ENCODER_OVERRIDE})",
            encoder.codec_name()
        );
    }
}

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

    #[test]
    fn encoder_defaults_to_libx264_when_unset_or_blank() {
        assert_eq!(H264Encoder::from_env_value(None), Ok(H264Encoder::Libx264));
        assert_eq!(
            H264Encoder::from_env_value(Some("")),
            Ok(H264Encoder::Libx264)
        );
        assert_eq!(
            H264Encoder::from_env_value(Some("   ")),
            Ok(H264Encoder::Libx264)
        );
    }

    #[test]
    fn encoder_maps_short_and_full_names() {
        for (value, expected) in [
            ("libx264", H264Encoder::Libx264),
            (" LIBX264 ", H264Encoder::Libx264),
            ("nvenc", H264Encoder::Nvenc),
            ("h264_nvenc", H264Encoder::Nvenc),
            ("qsv", H264Encoder::Qsv),
            ("H264_QSV", H264Encoder::Qsv),
            ("vaapi", H264Encoder::Vaapi),
            ("h264_vaapi", H264Encoder::Vaapi),
            ("videotoolbox", H264Encoder::VideoToolbox),
            ("h264_videotoolbox", H264Encoder::VideoToolbox),
            ("mf", H264Encoder::MediaFoundation),
            ("h264_mf", H264Encoder::MediaFoundation),
        ] {
            assert_eq!(
                H264Encoder::from_env_value(Some(value)),
                Ok(expected),
                "value {value:?}"
            );
        }
    }

    #[test]
    fn encoder_rejects_unknown_values_with_actionable_error() {
        for value in ["auto", "software", "x264", "h264_bogus", "none"] {
            let error = H264Encoder::from_env_value(Some(value))
                .expect_err("unknown encoder must not silently fall back");
            assert!(error.contains(ENCODER_OVERRIDE), "{error}");
            assert!(error.contains(value), "{error}");
            assert!(error.contains("libx264"), "{error}");
            assert!(error.contains("nvenc/h264_nvenc"), "{error}");
            assert!(error.contains("vaapi/h264_vaapi"), "{error}");
        }
    }

    #[test]
    fn encoder_env_result_defaults_only_when_absent() {
        assert_eq!(
            encoder_from_env_result(Err(VarError::NotPresent)),
            Ok(H264Encoder::Libx264)
        );
        assert_eq!(
            encoder_from_env_result(Ok(" nvenc ".to_string())),
            Ok(H264Encoder::Nvenc)
        );
        let error =
            encoder_from_env_result(Ok("bogus".to_string())).expect_err("unknown env value");
        assert!(error.contains("bogus"), "{error}");
        assert!(error.contains("nvenc/h264_nvenc"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn encoder_rejects_non_utf8_env_value() {
        use std::os::unix::ffi::OsStringExt;

        let raw = OsString::from_vec(vec![b'n', b'v', 0xFF]);
        let error = encoder_from_env_result(Err(VarError::NotUnicode(raw)))
            .expect_err("non-UTF-8 encoder env value must not default to libx264");
        assert!(error.contains(ENCODER_OVERRIDE), "{error}");
        assert!(error.contains("UTF-8"), "{error}");
        assert!(error.contains("nvenc/h264_nvenc"), "{error}");
        assert!(error.contains("vaapi/h264_vaapi"), "{error}");
    }
}
