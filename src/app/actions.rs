//! 应用层动作：截图、录像、重试。
//!
//! 这些方法只处理「用户意图 → 会话命令 / 文件写入 → 通知」，
//! 不参与布局，便于和视图代码分开维护。

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, Window};

use super::Cam4uApp;
use super::camera_tile::CameraTile;
use crate::capture::{recording_path, snapshot_path};
use crate::domain::camera::CameraId;
use crate::domain::frame::swap_red_blue;

impl Cam4uApp {
    /// 把当前画面保存为 PNG，并弹出通知。
    pub(crate) fn save_snapshot(
        &mut self,
        device: &CameraId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tile) = self.cameras.iter().find(|tile| &tile.info.id == device) else {
            return;
        };

        match write_snapshot(tile) {
            Ok(path) => {
                log::info!("snapshot saved to {}", path.display());
                window.push_notification(
                    Notification::success(format!("Saved to {}", path.display()))
                        .title("Snapshot saved"),
                    cx,
                );
            }
            Err(error) => {
                log::error!("failed to save snapshot: {error}");
                window.push_notification(
                    Notification::error(format!("Failed to save snapshot: {error}")),
                    cx,
                );
            }
        }
    }

    /// 开始/停止当前相机的录像。
    pub(crate) fn toggle_recording(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let Some(tile) = self.cameras.iter().find(|tile| &tile.info.id == device) else {
            return;
        };
        let Some(session) = self.sessions.get(device) else {
            return;
        };

        if tile.is_recording() {
            session.stop_recording();
        } else if tile.status().is_live() {
            session.start_recording(recording_path(tile.info.index));
        }

        cx.notify();
    }

    /// 对所有有画面的相机执行截图，只弹出一条汇总通知。
    pub(crate) fn save_all_snapshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut saved = 0usize;
        let mut failed = Vec::new();

        for tile in &self.cameras {
            if !tile.has_image() {
                continue;
            }
            match write_snapshot(tile) {
                Ok(_) => saved += 1,
                Err(error) => failed.push(format!("{}: {error}", tile.info.short_name())),
            }
        }

        if failed.is_empty() {
            if saved == 0 {
                window.push_notification(Notification::info("No frames to save"), cx);
            } else {
                log::info!("saved {saved} snapshots");
                window.push_notification(
                    Notification::success(format!("Saved {saved} snapshot(s)"))
                        .title("Snapshots saved"),
                    cx,
                );
            }
        } else {
            let message = format!(
                "Saved {saved}, failed {}: {}",
                failed.len(),
                failed.join("; ")
            );
            log::error!("{message}");
            window.push_notification(Notification::error(message), cx);
        }
    }

    /// 对全部相机统一开始/停止录像。
    ///
    /// 只要有任意相机在录像，就停止全部；否则对所有正在出流的相机开始录像。
    pub(crate) fn toggle_all_recordings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recording_count = self.recording_count();

        if recording_count > 0 {
            for session in self.sessions.values() {
                session.stop_recording();
            }
            window.push_notification(
                Notification::info(format!("Stopping {recording_count} recording(s)")),
                cx,
            );
        } else {
            let mut started = 0usize;
            for tile in &self.cameras {
                if tile.status().is_live()
                    && let Some(session) = self.sessions.get(&tile.info.id)
                {
                    session.start_recording(recording_path(tile.info.index));
                    started += 1;
                }
            }

            if started == 0 {
                window.push_notification(Notification::warning("No live cameras"), cx);
            } else {
                window.push_notification(
                    Notification::info(format!("Recording {started} camera(s)")),
                    cx,
                );
            }
        }

        cx.notify();
    }

    pub(crate) fn retry_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let Some(info) = self
            .cameras
            .iter()
            .find(|tile| &tile.info.id == device)
            .map(|tile| tile.info.clone())
        else {
            return;
        };

        self.remove_camera(device, cx);
        self.start_camera(info, cx);
        self.sort_cameras();
        cx.notify();
    }

    /// 重启所有处于 Error 状态的已启用相机（例如带宽释放后）。
    pub(crate) fn retry_errored(&mut self, cx: &mut Context<Self>) {
        let errored: Vec<CameraId> = self
            .cameras
            .iter()
            .filter(|tile| tile.status().is_error() && self.registry.is_enabled(&tile.info.id))
            .map(|tile| tile.info.id.clone())
            .collect();

        for device in errored {
            self.retry_camera(&device, cx);
        }
    }
}

fn write_snapshot(tile: &CameraTile) -> Result<std::path::PathBuf, String> {
    let image = tile.image().ok_or("no frame available yet")?;
    let size = image.size(0);
    let width = u32::try_from(size.width.0).map_err(|_| "invalid frame width")?;
    let height = u32::try_from(size.height.0).map_err(|_| "invalid frame height")?;
    let mut pixels = image.as_bytes(0).ok_or("no frame available yet")?.to_vec();
    // RenderImage 内部是 BGRA；PNG 需要 RGBA。
    swap_red_blue(&mut pixels);

    let path = snapshot_path(tile.info.index);
    image::save_buffer_with_format(
        &path,
        &pixels,
        width,
        height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|error| error.to_string())?;

    Ok(path)
}
