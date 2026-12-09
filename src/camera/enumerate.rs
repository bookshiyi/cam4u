//! V4L2 设备枚举。

use std::fs;

use v4l::Device;
use v4l::capability::Flags;

use super::CameraInfo;

/// 扫描 `/dev/video*`，只返回真正具备视频采集能力的节点。
///
/// UVC 相机通常会同时暴露采集节点和 metadata 节点（例如 video2/video3），
/// 这里通过 `VIDIOC_QUERYCAP` 返回的 `device_caps` 把 metadata 节点过滤掉。
pub fn list_cameras() -> Vec<CameraInfo> {
    let Ok(entries) = fs::read_dir("/dev") else {
        log::warn!("failed to read /dev; camera discovery is unavailable");
        return Vec::new();
    };

    let mut cameras = Vec::new();

    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(index) = file_name
            .to_str()
            .and_then(|name| name.strip_prefix("video"))
            .and_then(|suffix| suffix.parse::<u32>().ok())
        else {
            continue;
        };

        let device_path = entry.path();
        let Ok(device) = Device::with_path(&device_path) else {
            continue;
        };
        let Ok(caps) = device.query_caps() else {
            continue;
        };

        if !caps.capabilities.contains(Flags::VIDEO_CAPTURE) {
            continue;
        }

        cameras.push(CameraInfo {
            device: device_path,
            index,
            name: caps.card.trim().to_string(),
            driver: caps.driver,
            bus: caps.bus,
        });
    }

    cameras.sort_by_key(|camera| camera.index);
    cameras
}
