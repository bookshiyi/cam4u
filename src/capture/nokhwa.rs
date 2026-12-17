//! nokhwa 采集适配器：设备枚举、格式协商和相机控制转换。
//!
//! 设备枚举与格式/控制的映射集中在这里；采集线程只使用这里的转换函数和
//! nokhwa 的取帧类型，对外仍只返回 [`crate::domain`] 类型。

use nokhwa::query;
use nokhwa::utils::{
    ApiBackend, CameraControl, CameraFormat, CameraIndex, ControlValueDescription,
    ControlValueSetter, FrameFormat, KnownCameraControl, KnownCameraControlFlag, Resolution,
};
use nokhwa::{Camera, utils::RequestedFormat, utils::RequestedFormatType};
use rust_i18n::t;

use crate::capture::capabilities::{
    normalize_formats, prioritize_preferred, rank_formats, settable_formats,
};
use crate::domain::camera::{CameraCapabilities, CameraId, CameraInfo, PixelFormat, StreamFormat};
use crate::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};
use crate::domain::error::{CaptureError, CaptureResult, Issue};

/// 初始化平台相机后端（macOS 首次运行会请求权限）。
pub fn initialize() {
    nokhwa::nokhwa_initialize(|granted| {
        if granted {
            log::info!("camera permission granted");
        } else {
            log::warn!(
                "camera permission denied; enable camera access in system settings and restart cam4u"
            );
        }
    });
}

/// 枚举相机并转换成领域模型。
pub fn list_cameras() -> CaptureResult<Vec<CameraInfo>> {
    let infos =
        query(ApiBackend::Auto).map_err(|error| CaptureError::Enumerate(error.to_string()))?;

    let mut cameras: Vec<CameraInfo> = infos
        .into_iter()
        .enumerate()
        .filter_map(|(position, info)| {
            let nokhwa_index = info.index().clone();
            let index = nokhwa_index.as_index().unwrap_or(position as u32);
            let description = info.description().to_string();
            let location = info.misc();
            let path = device_path(&description);

            // 优先使用后端提供的稳定设备标识；其次使用设备路径；最后退回 index。
            let key = if !location.is_empty() {
                location.clone()
            } else if let Some(path) = path {
                path.to_string()
            } else {
                format!("camera-{index}")
            };

            let camera = CameraInfo::new(
                CameraId::new(key),
                index,
                info.human_name(),
                description,
                location,
                encode_backend_id(&nokhwa_index),
            );

            is_capture_device(&camera).then_some(camera)
        })
        .collect();

    // 诊断/性能采样时只保留匹配的相机，例如 CAM4U_CAMERA=HIK。
    if let Ok(filter) = std::env::var("CAM4U_CAMERA") {
        let filter = filter.trim().to_ascii_lowercase();
        if !filter.is_empty() {
            let before = cameras.len();
            cameras.retain(|camera| matches_filter(camera, &filter));
            if cameras.is_empty() && before > 0 {
                log::warn!("CAM4U_CAMERA filter {filter:?} matched no cameras");
            }
        }
    }

    cameras.sort_by_key(|camera| camera.index);
    Ok(cameras)
}

fn matches_filter(camera: &CameraInfo, filter: &str) -> bool {
    camera.name.to_ascii_lowercase().contains(filter)
        || camera.id.as_str().to_ascii_lowercase().contains(filter)
        || camera.location.to_ascii_lowercase().contains(filter)
        || camera.description.to_ascii_lowercase().contains(filter)
}

/// 从 nokhwa 设备描述中取出 `... @ /dev/videoN` 后面的路径。
fn device_path(description: &str) -> Option<&str> {
    description
        .rsplit('@')
        .next()
        .map(str::trim)
        .filter(|path| !path.is_empty())
}

fn encode_backend_id(index: &CameraIndex) -> String {
    match index {
        CameraIndex::Index(value) => format!("index:{value}"),
        CameraIndex::String(value) => format!("string:{value}"),
    }
}

fn decode_backend_id(value: &str) -> CaptureResult<CameraIndex> {
    if let Some(raw) = value.strip_prefix("index:") {
        raw.parse::<u32>().map(CameraIndex::Index).map_err(|error| {
            CaptureError::camera("unknown", format!("invalid camera index {raw}: {error}"))
        })
    } else if let Some(raw) = value.strip_prefix("string:") {
        Ok(CameraIndex::String(raw.to_string()))
    } else {
        Err(CaptureError::camera(
            "unknown",
            format!("invalid backend camera id: {value}"),
        ))
    }
}

/// 用 V4L2 capabilities 过滤掉 UVC metadata 节点，
/// 同时保留真正的采集节点（包括多采集流设备）。
#[cfg(target_os = "linux")]
fn is_capture_device(camera: &CameraInfo) -> bool {
    let Some(path) = device_path(&camera.description) else {
        return true;
    };

    match v4l::Device::with_path(path) {
        Ok(device) => match device.query_caps() {
            Ok(caps) => {
                let flags = caps.capabilities;
                (flags.contains(v4l::capability::Flags::VIDEO_CAPTURE)
                    || flags.contains(v4l::capability::Flags::VIDEO_CAPTURE_MPLANE))
                    && !flags.contains(v4l::capability::Flags::META_CAPTURE)
            }
            Err(_) => true,
        },
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
fn is_capture_device(_camera: &CameraInfo) -> bool {
    true
}

/// 单次打开最多尝试多少个格式，避免异常驱动上报几十上百个组合时启动过慢。
const MAX_OPEN_ATTEMPTS: usize = 24;

/// 打开相机并启动出流，返回实际使用的格式。
///
/// `preferred` 是用户手动选过的格式；不为空时优先尝试它，失败后仍按默认
/// 排名回退，避免一个过期的选择让相机彻底打不开。
///
/// 不直接依赖 `RequestedFormatType::Closest`：nokhwa 0.10 的 `Closest` 在
/// 相机没有请求的精确分辨率时会返回 “Failed to Fufill”（例如只支持
/// 640x480 YUYV 的 UVC 相机）。这里先枚举设备真实支持的格式，再逐个尝试
/// `Exact`，这样旧版手搓 V4L2 能打开的相机也能打开。
///
/// 注意 macOS 的初格式由 [`open_device`] 决定：nokhwa 的 AVFoundation 后端
/// 在构造时就会应用一个格式，而它会把帧率区间的下限也当成可设置的格式。
pub(super) fn open_camera(
    info: &CameraInfo,
    preferred: Option<StreamFormat>,
) -> CaptureResult<(Camera, StreamFormat)> {
    let index = decode_backend_id(&info.backend_id)?;
    let mut camera = open_device(index.clone()).map_err(|error| {
        CaptureError::camera(info.name.clone(), format!("open camera: {error}"))
    })?;

    // 第一个候选复用枚举用的 Camera；如果打开失败，后续候选重新创建，
    // 避免某些 UVC 驱动在失败的流上残留 “Device or resource busy” 状态。
    let mut errors = Vec::new();
    let (candidates, enumeration_failed) = match camera.compatible_camera_formats() {
        Ok(formats) => (
            prioritize_preferred(
                rank_formats(formats.into_iter().map(from_camera_format)),
                preferred,
            ),
            false,
        ),
        Err(error) => {
            log::debug!("camera {}: format enumeration failed: {error}", info.name);
            errors.push(format!("format enumeration failed: {error}"));
            (preferred.into_iter().collect(), true)
        }
    };
    // 枚举失败时设备状态可能已经异常，fallback 重新创建设备。
    let mut camera = (!enumeration_failed).then_some(camera);
    // 用户指定的格式可能不在排名列表里（例如 HDMI 输入分辨率变化后）；
    // 它占用额外一次尝试，而不是挤掉原本会尝试的最后一个候选。
    let max_attempts = MAX_OPEN_ATTEMPTS + usize::from(preferred.is_some());
    for candidate in candidates.into_iter().take(max_attempts) {
        let requested = exact_request(to_camera_format(&candidate));
        let mut camera = match camera.take() {
            Some(mut current) => match current.set_camera_requset(requested) {
                Ok(_) => current,
                Err(error) => {
                    errors.push(format!("{candidate}: {error}"));
                    continue;
                }
            },
            None => match Camera::new(index.clone(), requested) {
                Ok(camera) => camera,
                Err(error) => {
                    errors.push(format!("{candidate}: {error}"));
                    continue;
                }
            },
        };

        match camera.open_stream() {
            Ok(()) => {
                let actual = from_camera_format(camera.camera_format());
                log::info!(
                    "camera {}: opened {}x{} {} @ {} fps",
                    info.name,
                    actual.width,
                    actual.height,
                    actual.pixel_format,
                    actual.frame_rate
                );
                return Ok((camera, actual));
            }
            Err(error) => {
                errors.push(format!("{candidate}: open stream: {error}"));
                // 失败后复位流状态；下一轮会重新打开设备。
                let _ = camera.stop_stream();
            }
        }
    }

    // 枚举失败或所有候选都失败时，退回最宽松的请求再试一次。
    // 注意不要让 fallback 再走 `set_camera_requset`：某些后端枚举格式失败，
    // 但默认格式仍然可以出流；这里直接 open_stream。
    const MAX_TRIED_ERRORS: usize = 5;
    let describe_failure = |error: String| {
        if errors.is_empty() {
            return error;
        }
        let tried = errors
            .iter()
            .take(MAX_TRIED_ERRORS)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        if errors.len() <= MAX_TRIED_ERRORS {
            format!("{error}; tried: {tried}")
        } else {
            format!(
                "{error}; tried: {tried}; … ({} more)",
                errors.len() - MAX_TRIED_ERRORS
            )
        }
    };
    let mut camera = match camera.take() {
        Some(camera) => camera,
        None => open_device(index).map_err(|error| {
            CaptureError::camera(
                info.name.clone(),
                format!("no supported camera format: {}", describe_failure(error)),
            )
        })?,
    };
    let fallback_result = camera.open_stream();
    match fallback_result {
        Ok(()) => {
            let actual = from_camera_format(camera.camera_format());
            log::warn!(
                "camera {}: fell back to {}x{} {} @ {} fps",
                info.name,
                actual.width,
                actual.height,
                actual.pixel_format,
                actual.frame_rate
            );
            Ok((camera, actual))
        }
        Err(error) => Err(CaptureError::camera(
            info.name.clone(),
            format!(
                "no supported camera format: {}",
                describe_failure(error.to_string())
            ),
        )),
    }
}

/// 不打开视频流，尽量读取设备支持的分辨率 / 帧率 / 控制项。
///
/// 相机因为带宽不足、格式被占用等原因打不开时，采集线程会立刻退出；如果
/// 此时拿不到能力列表，界面上的分辨率 / 帧率下拉框就是空的，用户没有任何
/// 手段改小格式再重试。这里复用正常的枚举路径（`Camera::new` 只应用格式，
/// 不申请等时带宽），把能力交给 UI。
///
/// `preferred` 会写进 `capabilities.current`，保证错误磁贴显示的就是下一次
/// 重试会优先尝试的组合，而不是设备默认格式。
///
/// 设备被独占或后端异常时返回 `None`，调用方保持原来的错误展示。
pub(super) fn probe_capabilities(
    info: &CameraInfo,
    preferred: Option<StreamFormat>,
) -> Option<CameraCapabilities> {
    let index = decode_backend_id(&info.backend_id).ok()?;
    let mut camera = open_device(index).ok()?;
    // 只枚举格式：错误磁贴不需要控制项，而且部分后端的控制项探测很慢。
    let mut capabilities = read_formats(&mut camera, &info.name);
    if capabilities.formats.is_empty() {
        return None;
    }

    align_probed_current(&mut capabilities, preferred);

    log::info!(
        "camera {}: probed {} formats while it could not be opened",
        info.name,
        capabilities.formats.len()
    );
    Some(capabilities)
}

/// 让探测出的 `current` 与下一次打开时实际会优先尝试的格式一致。
///
/// `open_camera` 的顺序是「用户选择 → 默认排名」，这里复用同一套规则；
/// 否则错误磁贴会显示设备默认格式，而重试实际先试用户刚选的低分辨率。
/// 用户选择必须仍在本次枚举结果里，避免下拉框显示一个当前并不存在的组合。
fn align_probed_current(capabilities: &mut CameraCapabilities, preferred: Option<StreamFormat>) {
    let preferred = preferred.filter(|format| capabilities.formats.contains(format));
    let ranked = prioritize_preferred(
        rank_formats(capabilities.formats.iter().copied()),
        preferred,
    );
    if let Some(first) = ranked.first() {
        capabilities.current = *first;
    } else if let Some(first) = capabilities.formats.first() {
        // 所有格式都被排名过滤掉（例如超小分辨率）时，仍要选一个真实存在的组合。
        capabilities.current = *first;
    }
}

/// 创建相机并应用一个初始格式。
///
/// nokhwa 0.10 的 macOS（AVFoundation）后端在构造函数里就会立即应用一个格式；
/// 它的 `RequestedFormatType::None` 取设备格式列表的第一项，而该后端把每个
/// 帧率区间的下限也当成独立格式列出，设置时却只接受区间上限。内置 FaceTime
/// 相机的 1080p 区间是 15–30，第一项就是 1920x1080@15，构造因此失败。
/// 先请求最高帧率（一定落在某个区间的上限）再退回 `None`，同时保留其他
/// 后端原有的行为。
fn open_device(index: CameraIndex) -> Result<Camera, String> {
    if cfg!(target_os = "macos") {
        match Camera::new(index.clone(), highest_frame_rate_request()) {
            Ok(camera) => return Ok(camera),
            Err(error) => {
                log::debug!("camera {index}: highest frame rate request failed: {error}");
            }
        }
    }

    Camera::new(index, any_request()).map_err(|error| error.to_string())
}

pub(super) fn to_camera_format(format: &StreamFormat) -> CameraFormat {
    CameraFormat::new(
        Resolution::new(format.width, format.height),
        to_frame_format(format.pixel_format),
        format.frame_rate,
    )
}

/// 可请求的原始格式；`RequestedFormat::with_formats` 需要一个 `'static` 切片。
static DECODABLE_FORMATS: [FrameFormat; 6] = [
    FrameFormat::MJPEG,
    FrameFormat::YUYV,
    FrameFormat::NV12,
    FrameFormat::GRAY,
    FrameFormat::RAWRGB,
    FrameFormat::RAWBGR,
];

/// 构造精确格式请求；打开相机和切换格式共用，避免两处各自拼装。
pub(super) fn exact_request(format: CameraFormat) -> RequestedFormat<'static> {
    RequestedFormat::with_formats(RequestedFormatType::Exact(format), &DECODABLE_FORMATS)
}

/// 不限制具体格式，只允许能解码的格式；让驱动选择默认组合。
fn any_request() -> RequestedFormat<'static> {
    RequestedFormat::with_formats(RequestedFormatType::None, &DECODABLE_FORMATS)
}

/// 请求设备支持的最高帧率；见 [`open_device`]。
fn highest_frame_rate_request() -> RequestedFormat<'static> {
    RequestedFormat::with_formats(
        RequestedFormatType::AbsoluteHighestFrameRate,
        &DECODABLE_FORMATS,
    )
}

pub(super) fn from_camera_format(format: CameraFormat) -> StreamFormat {
    StreamFormat::new(
        format.width(),
        format.height(),
        from_frame_format(format.format()),
        format.frame_rate(),
    )
}

pub(super) fn to_frame_format(format: PixelFormat) -> FrameFormat {
    match format {
        PixelFormat::Mjpeg => FrameFormat::MJPEG,
        PixelFormat::Yuyv => FrameFormat::YUYV,
        PixelFormat::Nv12 => FrameFormat::NV12,
        PixelFormat::Gray => FrameFormat::GRAY,
        PixelFormat::RawRgb => FrameFormat::RAWRGB,
        PixelFormat::RawBgr => FrameFormat::RAWBGR,
    }
}

pub(super) fn from_frame_format(format: FrameFormat) -> PixelFormat {
    match format {
        FrameFormat::MJPEG => PixelFormat::Mjpeg,
        FrameFormat::YUYV => PixelFormat::Yuyv,
        FrameFormat::NV12 => PixelFormat::Nv12,
        FrameFormat::GRAY => PixelFormat::Gray,
        FrameFormat::RAWRGB => PixelFormat::RawRgb,
        FrameFormat::RAWBGR => PixelFormat::RawBgr,
    }
}

/// 读取能力列表；读取失败时返回一个可直接展示给用户的 warning。
///
/// 后端失败不能让 UI 只看到“下拉框是空的”：调用方负责把 `issues` 交给通知面板。
pub(super) fn read_capabilities(
    camera: &mut Camera,
    camera_name: &str,
) -> (CameraCapabilities, Vec<Issue>) {
    read_capabilities_impl(camera, camera_name, true)
}

/// 只读取格式，不枚举控制项。
///
/// 错误磁贴只需要分辨率 / 帧率 / 格式下拉框；控制项在会话已经退出时无法
/// 写回，而且 Windows Media Foundation 的控制项探测会逐个尝试所有已知
/// 控制，明显拖慢“相机打不开”时的错误界面。
pub(super) fn read_formats(camera: &mut Camera, camera_name: &str) -> CameraCapabilities {
    read_capabilities_impl(camera, camera_name, false).0
}

fn read_capabilities_impl(
    camera: &mut Camera,
    camera_name: &str,
    with_controls: bool,
) -> (CameraCapabilities, Vec<Issue>) {
    let current = from_camera_format(camera.camera_format());
    let mut issues = Vec::new();

    let formats: Vec<StreamFormat> = match camera.compatible_camera_formats() {
        Ok(formats) => formats.into_iter().map(from_camera_format).collect(),
        Err(error) => {
            log::warn!("camera {camera_name}: failed to read supported formats: {error}");
            issues.push(
                Issue::warning(
                    t!("capture.formats_unavailable", camera = camera_name),
                    error.to_string(),
                )
                .with_hint(t!("capture.formats_unavailable_hint")),
            );
            Vec::new()
        }
    };
    // macOS 上剔除帧率区间下限，避免下拉框提供后端必然拒绝的组合。
    let formats = settable_formats(normalize_formats(formats));

    let mut controls = Vec::new();
    if with_controls {
        match camera.supported_camera_controls() {
            Ok(ids) => {
                for id in ids {
                    match camera.camera_control(id) {
                        Ok(control) => {
                            if let Some(info) = from_camera_control(&control) {
                                controls.push(info);
                            }
                        }
                        Err(error) => {
                            log::debug!(
                                "camera {camera_name}: failed to read control {id:?}: {error}"
                            );
                        }
                    }
                }
            }
            Err(error) => {
                log::warn!("camera {camera_name}: failed to read camera controls: {error}");
                issues.push(
                    Issue::warning(
                        t!("capture.controls_unavailable", camera = camera_name),
                        error.to_string(),
                    )
                    .with_hint(t!("capture.controls_unavailable_hint")),
                );
            }
        }
    }

    (
        CameraCapabilities {
            current,
            formats,
            controls,
        },
        issues,
    )
}

pub(super) fn from_camera_control(control: &CameraControl) -> Option<ControlInfo> {
    if control.flag().iter().any(|flag| {
        matches!(
            flag,
            KnownCameraControlFlag::ReadOnly | KnownCameraControlFlag::Disabled
        )
    }) {
        return None;
    }

    let (kind, default) = match control.description() {
        ControlValueDescription::IntegerRange {
            min,
            max,
            value,
            step,
            default,
            ..
        } => (
            ControlKind::Integer {
                min: *min,
                max: *max,
                step: (*step).max(1),
                value: *value,
            },
            ControlValue::Integer(*default),
        ),
        ControlValueDescription::Boolean { value, default } => (
            ControlKind::Boolean { value: *value },
            ControlValue::Boolean(*default),
        ),
        ControlValueDescription::Enum {
            value,
            possible,
            default,
            ..
        } => (
            ControlKind::Enum {
                value: *value,
                possible: possible.clone(),
            },
            ControlValue::Enum(*default),
        ),
        _ => return None,
    };

    Some(ControlInfo {
        id: from_control_id(control.control()),
        name: control.name().to_string(),
        kind,
        default,
    })
}

pub(super) fn to_control_setter(value: ControlValue) -> ControlValueSetter {
    match value {
        ControlValue::Integer(value) => ControlValueSetter::Integer(value),
        ControlValue::Boolean(value) => ControlValueSetter::Boolean(value),
        ControlValue::Enum(value) => ControlValueSetter::EnumValue(value),
    }
}

fn from_control_id(control: KnownCameraControl) -> ControlId {
    match control {
        KnownCameraControl::Brightness => ControlId::Brightness,
        KnownCameraControl::Contrast => ControlId::Contrast,
        KnownCameraControl::Hue => ControlId::Hue,
        KnownCameraControl::Saturation => ControlId::Saturation,
        KnownCameraControl::Sharpness => ControlId::Sharpness,
        KnownCameraControl::Gamma => ControlId::Gamma,
        KnownCameraControl::WhiteBalance => ControlId::WhiteBalance,
        KnownCameraControl::BacklightComp => ControlId::BacklightComp,
        KnownCameraControl::Gain => ControlId::Gain,
        KnownCameraControl::Pan => ControlId::Pan,
        KnownCameraControl::Tilt => ControlId::Tilt,
        KnownCameraControl::Zoom => ControlId::Zoom,
        KnownCameraControl::Exposure => ControlId::Exposure,
        KnownCameraControl::Iris => ControlId::Iris,
        KnownCameraControl::Focus => ControlId::Focus,
        KnownCameraControl::Other(value) => ControlId::Other(value),
    }
}

pub(super) fn to_known_control(control: ControlId) -> KnownCameraControl {
    match control {
        ControlId::Brightness => KnownCameraControl::Brightness,
        ControlId::Contrast => KnownCameraControl::Contrast,
        ControlId::Hue => KnownCameraControl::Hue,
        ControlId::Saturation => KnownCameraControl::Saturation,
        ControlId::Sharpness => KnownCameraControl::Sharpness,
        ControlId::Gamma => KnownCameraControl::Gamma,
        ControlId::WhiteBalance => KnownCameraControl::WhiteBalance,
        ControlId::BacklightComp => KnownCameraControl::BacklightComp,
        ControlId::Gain => KnownCameraControl::Gain,
        ControlId::Pan => KnownCameraControl::Pan,
        ControlId::Tilt => KnownCameraControl::Tilt,
        ControlId::Zoom => KnownCameraControl::Zoom,
        ControlId::Exposure => KnownCameraControl::Exposure,
        ControlId::Iris => KnownCameraControl::Iris,
        ControlId::Focus => KnownCameraControl::Focus,
        ControlId::Other(value) => KnownCameraControl::Other(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_id_round_trips_index_and_string() {
        let index = CameraIndex::Index(7);
        assert_eq!(
            decode_backend_id(&encode_backend_id(&index)).unwrap(),
            index
        );

        let index = CameraIndex::String("/dev/video2".to_string());
        assert_eq!(
            decode_backend_id(&encode_backend_id(&index)).unwrap(),
            index
        );
    }

    #[test]
    fn invalid_backend_id_is_rejected() {
        assert!(decode_backend_id("nope").is_err());
        assert!(decode_backend_id("index:abc").is_err());
    }

    #[test]
    fn frame_formats_round_trip() {
        for format in [
            PixelFormat::Mjpeg,
            PixelFormat::Yuyv,
            PixelFormat::Nv12,
            PixelFormat::Gray,
            PixelFormat::RawRgb,
            PixelFormat::RawBgr,
        ] {
            assert_eq!(from_frame_format(to_frame_format(format)), format);
        }
    }

    #[test]
    fn stream_formats_round_trip_through_camera_format() {
        let format = StreamFormat::new(640, 480, PixelFormat::Yuyv, 15);
        assert_eq!(from_camera_format(to_camera_format(&format)), format);
    }

    #[test]
    fn camera_filter_matches_name_and_device_path() {
        let camera = CameraInfo::new(
            "/dev/video4",
            4,
            "HIK 720P CAMERA",
            "HIK 720P CAMERA @ /dev/video4",
            "",
            "index:4",
        );
        assert!(matches_filter(&camera, "hik"));
        assert!(matches_filter(&camera, "/dev/video4"));
        assert!(!matches_filter(&camera, "integrated"));
    }

    fn probed_capabilities() -> CameraCapabilities {
        CameraCapabilities {
            current: StreamFormat::new(1920, 1080, PixelFormat::Mjpeg, 60),
            formats: vec![
                StreamFormat::new(1920, 1080, PixelFormat::Mjpeg, 60),
                StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            ],
            controls: Vec::new(),
        }
    }

    #[test]
    fn probed_current_follows_the_preferred_format() {
        let mut capabilities = probed_capabilities();
        let preferred = StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30);
        align_probed_current(&mut capabilities, Some(preferred));

        assert_eq!(capabilities.current, preferred);
    }

    #[test]
    fn probed_current_falls_back_to_the_ranked_first_format() {
        let mut capabilities = probed_capabilities();
        align_probed_current(&mut capabilities, None);

        // 1920×1080@60 的默认排名高于 640×480@30。
        assert_eq!(
            capabilities.current,
            StreamFormat::new(1920, 1080, PixelFormat::Mjpeg, 60)
        );
    }

    #[test]
    fn probed_current_ignores_a_preference_not_in_the_enumeration() {
        let mut capabilities = probed_capabilities();
        let unsupported = StreamFormat::new(800, 600, PixelFormat::Mjpeg, 30);
        align_probed_current(&mut capabilities, Some(unsupported));

        assert!(capabilities.formats.contains(&capabilities.current));
        assert_eq!(
            capabilities.current,
            StreamFormat::new(1920, 1080, PixelFormat::Mjpeg, 60)
        );
    }

    #[test]
    fn probed_current_falls_back_when_the_ranking_is_empty() {
        let mut capabilities = CameraCapabilities {
            current: StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
            formats: vec![StreamFormat::new(160, 120, PixelFormat::Mjpeg, 30)],
            controls: Vec::new(),
        };
        align_probed_current(&mut capabilities, None);

        assert!(capabilities.formats.contains(&capabilities.current));
        assert_eq!(
            capabilities.current,
            StreamFormat::new(160, 120, PixelFormat::Mjpeg, 30)
        );
    }
}
