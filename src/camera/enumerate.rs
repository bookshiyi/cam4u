//! 使用 nokhwa 枚举跨平台相机。

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use nokhwa::query;
use nokhwa::utils::{ApiBackend, CameraIndex};

use super::CameraInfo;

pub fn list_cameras() -> Result<Vec<CameraInfo>> {
    let infos = query(ApiBackend::Auto).context("nokhwa camera enumeration failed")?;

    let mut cameras: Vec<CameraInfo> = infos
        .into_iter()
        .enumerate()
        .filter_map(|(position, info)| {
            let nokhwa_index = info.index().clone();
            let index = nokhwa_index.as_index().unwrap_or(position as u32);
            let description = info.description().to_string();
            let misc = info.misc();
            let path = description
                .rsplit('@')
                .next()
                .map(str::trim)
                .filter(|path| !path.is_empty());

            // 优先使用后端提供的稳定设备标识；其次使用设备路径；最后退回 index。
            let key = if !misc.is_empty() {
                misc.clone()
            } else if let Some(path) = path {
                path.to_string()
            } else {
                match &nokhwa_index {
                    CameraIndex::Index(value) => format!("camera-{value}"),
                    CameraIndex::String(value) => format!("camera-{value}"),
                }
            };

            let camera = CameraInfo {
                device: PathBuf::from(key),
                index,
                name: info.human_name(),
                description,
                misc,
                nokhwa_index,
            };

            is_capture_device(&camera).then_some(camera)
        })
        .collect();

    cameras.sort_by_key(|camera| camera.index);
    Ok(cameras)
}

/// 用 V4L2 capabilities 过滤掉 UVC metadata 节点，
/// 同时保留真正的采集节点（包括多采集流设备）。
#[cfg(target_os = "linux")]
fn is_capture_device(camera: &CameraInfo) -> bool {
    let Some(path) = camera
        .description
        .rsplit('@')
        .next()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return true;
    };

    match v4l::Device::with_path(path) {
        Ok(device) => match device.query_caps() {
            Ok(caps) => caps
                .capabilities
                .contains(v4l::capability::Flags::VIDEO_CAPTURE),
            Err(_) => true,
        },
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
fn is_capture_device(_camera: &CameraInfo) -> bool {
    true
}
