//! 相机标识、设备信息和流格式。

use std::fmt;

use crate::domain::control::ControlInfo;
use crate::domain::error::Issue;

/// 应用内部稳定的相机标识。
///
/// 由采集适配器根据设备路径/后端标识生成，UI 和业务层只使用这个 key，
/// 不直接接触 `nokhwa::CameraIndex`。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CameraId(String);

impl CameraId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CameraId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for CameraId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for CameraId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// 一个相机设备。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraInfo {
    /// 应用内部的稳定 key（也作为启用/禁用集合的键）。
    pub id: CameraId,
    /// 用于文件名和排序的数字序号。
    pub index: u32,
    pub name: String,
    pub description: String,
    /// 后端附加信息，Linux 下通常是 `/dev/videoN`；没有时为空。
    pub location: String,
    /// 采集适配器私有的设备句柄（例如 `nokhwa` 的 `CameraIndex` 编码）。
    pub backend_id: String,
}

impl CameraInfo {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<CameraId>,
        index: u32,
        name: impl Into<String>,
        description: impl Into<String>,
        location: impl Into<String>,
        backend_id: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            index,
            name: name.into(),
            description: description.into(),
            location: location.into(),
            backend_id: backend_id.into(),
        }
    }

    pub fn short_name(&self) -> &str {
        self.name.split(':').next().unwrap_or(&self.name).trim()
    }

    pub fn detail(&self) -> &str {
        if self.location.is_empty() {
            &self.description
        } else {
            &self.location
        }
    }
}

/// 相机像素格式。未知格式保留原始名称，避免丢失后端信息。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PixelFormat {
    Mjpeg,
    Yuyv,
    Nv12,
    Gray,
    RawRgb,
    RawBgr,
    Other(String),
}

impl PixelFormat {
    /// 打开相机时的格式优先级：优先压缩率/带宽更好的 MJPEG，再回退到原始格式。
    pub const PREFERRED: [Self; 6] = [
        Self::Mjpeg,
        Self::Yuyv,
        Self::Nv12,
        Self::Gray,
        Self::RawRgb,
        Self::RawBgr,
    ];

    pub fn as_str(&self) -> &str {
        match self {
            Self::Mjpeg => "MJPEG",
            Self::Yuyv => "YUYV",
            Self::Nv12 => "NV12",
            Self::Gray => "GRAY",
            Self::RawRgb => "RAWRGB",
            Self::RawBgr => "RAWBGR",
            Self::Other(value) => value,
        }
    }
}

impl fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for PixelFormat {
    fn from(value: &str) -> Self {
        match value.to_ascii_uppercase().as_str() {
            "MJPEG" => Self::Mjpeg,
            "YUYV" => Self::Yuyv,
            "NV12" => Self::Nv12,
            "GRAY" => Self::Gray,
            "RAWRGB" => Self::RawRgb,
            "RAWBGR" => Self::RawBgr,
            _ => Self::Other(value.to_string()),
        }
    }
}

/// 相机支持/当前使用的一组具体格式。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StreamFormat {
    pub width: u32,
    pub height: u32,
    pub pixel_format: PixelFormat,
    pub frame_rate: u32,
}

impl StreamFormat {
    pub fn new(width: u32, height: u32, pixel_format: PixelFormat, frame_rate: u32) -> Self {
        Self {
            width,
            height,
            pixel_format,
            frame_rate,
        }
    }

    pub fn pixel_count(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }
}

impl fmt::Display for StreamFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}×{} {} @ {} fps",
            self.width, self.height, self.pixel_format, self.frame_rate
        )
    }
}

/// 当前正在出流的实际参数。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
}

impl StreamInfo {
    pub fn from_format(format: &StreamFormat) -> Self {
        Self {
            width: format.width,
            height: format.height,
            format: format.pixel_format.clone(),
        }
    }
}

/// 相机支持的格式和可调参数。
#[derive(Clone, Debug, PartialEq)]
pub struct CameraCapabilities {
    pub current: StreamFormat,
    /// 所有真实支持的 `分辨率 + 像素格式 + 帧率` 组合。
    pub formats: Vec<StreamFormat>,
    pub controls: Vec<ControlInfo>,
}

impl CameraCapabilities {
    /// 去重后的分辨率，按面积从小到大排列。
    pub fn resolutions(&self) -> Vec<(u32, u32)> {
        let mut values: Vec<(u64, u32, u32)> = self
            .formats
            .iter()
            .map(|format| {
                (
                    u64::from(format.width) * u64::from(format.height),
                    format.width,
                    format.height,
                )
            })
            .collect();
        values.sort_unstable();
        values.dedup();
        values
            .into_iter()
            .map(|(_, width, height)| (width, height))
            .collect()
    }

    /// 指定分辨率下可用的像素格式。
    pub fn pixel_formats_for(&self, (width, height): (u32, u32)) -> Vec<PixelFormat> {
        let mut values: Vec<PixelFormat> = self
            .formats
            .iter()
            .filter(|format| format.width == width && format.height == height)
            .map(|format| format.pixel_format.clone())
            .collect();
        values.sort();
        values.dedup();
        values
    }

    /// 指定分辨率 + 像素格式下可用的帧率，按从高到低排列。
    pub fn frame_rates_for(
        &self,
        (width, height): (u32, u32),
        pixel_format: &PixelFormat,
    ) -> Vec<u32> {
        let mut values: Vec<u32> = self
            .formats
            .iter()
            .filter(|format| {
                format.width == width
                    && format.height == height
                    && &format.pixel_format == pixel_format
            })
            .map(|format| format.frame_rate)
            .collect();
        values.sort_unstable_by(|left, right| right.cmp(left));
        values.dedup();
        values
    }

    /// 在指定分辨率下选出一个合法组合。
    ///
    /// 优先保留用户当前的像素格式/帧率；目标组合不存在时回退到该分辨率
    /// 支持的 MJPEG、再回退到第一个格式；帧率取最接近的可用值。
    pub fn pick_format(
        &self,
        width: u32,
        height: u32,
        preferred_pixel_format: &PixelFormat,
        preferred_frame_rate: u32,
    ) -> Option<StreamFormat> {
        let at_resolution: Vec<&StreamFormat> = self
            .formats
            .iter()
            .filter(|format| format.width == width && format.height == height)
            .collect();
        if at_resolution.is_empty() {
            return None;
        }

        let pixel_format = if at_resolution
            .iter()
            .any(|format| &format.pixel_format == preferred_pixel_format)
        {
            preferred_pixel_format.clone()
        } else if at_resolution
            .iter()
            .any(|format| format.pixel_format == PixelFormat::Mjpeg)
        {
            PixelFormat::Mjpeg
        } else {
            at_resolution[0].pixel_format.clone()
        };

        let mut candidates: Vec<&StreamFormat> = at_resolution
            .into_iter()
            .filter(|format| format.pixel_format == pixel_format)
            .collect();
        candidates.sort_by_key(|format| {
            (
                format.frame_rate.abs_diff(preferred_frame_rate),
                std::cmp::Reverse(format.frame_rate),
            )
        });
        candidates.first().map(|format| (*format).clone())
    }
}

/// 相机会话的对外状态。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraStatus {
    Connecting,
    Streaming(StreamInfo),
    /// 致命错误：采集线程已停止，需要重试才能恢复。
    Error(Issue),
}

impl CameraStatus {
    pub fn is_live(&self) -> bool {
        matches!(self, Self::Streaming(_))
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Error(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str, location: &str) -> CameraInfo {
        CameraInfo::new("camera-0", 0, name, "description", location, "index:0")
    }

    #[test]
    fn camera_id_is_its_stable_key() {
        let id = CameraId::new("/dev/video0");
        assert_eq!(id.as_str(), "/dev/video0");
        assert_eq!(id.to_string(), "/dev/video0");
        assert_eq!(CameraId::from("camera-0"), CameraId::new("camera-0"));
    }

    #[test]
    fn short_name_strips_driver_suffix() {
        let camera = info("USB Camera: USB Camera", "/dev/video0");
        assert_eq!(camera.short_name(), "USB Camera");
    }

    #[test]
    fn detail_prefers_location() {
        assert_eq!(
            info("Camera", "/dev/video0").detail(),
            "/dev/video0",
            "location is the more useful identifier when present"
        );
        assert_eq!(info("Camera", "").detail(), "description");
    }

    #[test]
    fn pixel_format_round_trips_known_names() {
        for format in PixelFormat::PREFERRED {
            assert_eq!(PixelFormat::from(format.as_str()), format);
        }
        assert_eq!(
            PixelFormat::from("custom"),
            PixelFormat::Other("custom".to_string())
        );
    }

    #[test]
    fn stream_format_displays_all_parameters() {
        let format = StreamFormat::new(1280, 720, PixelFormat::Mjpeg, 30);
        assert_eq!(format.to_string(), "1280×720 MJPEG @ 30 fps");
        assert_eq!(format.pixel_count(), 1280 * 720);
    }

    #[test]
    fn status_helpers_match_variant() {
        assert!(!CameraStatus::Connecting.is_live());
        assert!(
            CameraStatus::Streaming(StreamInfo {
                width: 1,
                height: 1,
                format: PixelFormat::Gray,
            })
            .is_live()
        );
        assert!(CameraStatus::Error(Issue::error("camera unavailable", "boom")).is_error());
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    fn capabilities() -> CameraCapabilities {
        CameraCapabilities {
            current: StreamFormat::new(1280, 720, PixelFormat::Mjpeg, 30),
            formats: vec![
                StreamFormat::new(640, 480, PixelFormat::Mjpeg, 15),
                StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30),
                StreamFormat::new(640, 480, PixelFormat::Yuyv, 30),
                StreamFormat::new(1280, 720, PixelFormat::Mjpeg, 30),
                StreamFormat::new(1280, 720, PixelFormat::Yuyv, 10),
            ],
            controls: Vec::new(),
        }
    }

    #[test]
    fn derives_valid_options_for_each_dropdown() {
        let caps = capabilities();
        assert_eq!(caps.resolutions(), vec![(640, 480), (1280, 720)]);
        assert_eq!(
            caps.pixel_formats_for((640, 480)),
            vec![PixelFormat::Mjpeg, PixelFormat::Yuyv]
        );
        assert_eq!(
            caps.frame_rates_for((1280, 720), &PixelFormat::Yuyv),
            vec![10]
        );
    }

    #[test]
    fn picks_exact_combination_when_available() {
        let caps = capabilities();
        let picked = caps
            .pick_format(640, 480, &PixelFormat::Mjpeg, 30)
            .expect("exact format");
        assert_eq!(picked, StreamFormat::new(640, 480, PixelFormat::Mjpeg, 30));
    }

    #[test]
    fn falls_back_to_nearest_fps_and_preferred_format() {
        let caps = capabilities();
        let picked = caps
            .pick_format(1280, 720, &PixelFormat::Yuyv, 30)
            .expect("fallback format");
        assert_eq!(picked, StreamFormat::new(1280, 720, PixelFormat::Yuyv, 10));

        // 新分辨率没有当前格式时，优先回退到 MJPEG。
        let picked = caps
            .pick_format(640, 480, &PixelFormat::Nv12, 30)
            .expect("format fallback");
        assert_eq!(picked.pixel_format, PixelFormat::Mjpeg);
    }

    #[test]
    fn unsupported_resolution_returns_none() {
        assert!(
            capabilities()
                .pick_format(1920, 1080, &PixelFormat::Mjpeg, 30)
                .is_none()
        );
    }

    #[test]
    fn changing_resolution_from_any_current_format_stays_valid() {
        let caps = capabilities();
        for current in &caps.formats {
            for resolution in caps.resolutions() {
                let picked = caps
                    .pick_format(
                        resolution.0,
                        resolution.1,
                        &current.pixel_format,
                        current.frame_rate,
                    )
                    .expect("resolution change");
                assert!(caps.formats.contains(&picked));
                assert_eq!((picked.width, picked.height), resolution);
            }
        }
    }

    #[test]
    fn every_dropdown_option_resolves_to_a_supported_combination() {
        let caps = capabilities();
        for resolution in caps.resolutions() {
            for pixel_format in caps.pixel_formats_for(resolution) {
                for frame_rate in caps.frame_rates_for(resolution, &pixel_format) {
                    let picked = caps
                        .pick_format(resolution.0, resolution.1, &pixel_format, frame_rate)
                        .expect("valid dropdown option");
                    assert!(caps.formats.contains(&picked));
                    assert_eq!((picked.width, picked.height), resolution);
                    assert_eq!(picked.pixel_format, pixel_format);
                    assert_eq!(picked.frame_rate, frame_rate);
                }
            }
        }
    }
}
