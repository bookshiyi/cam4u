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
use crate::domain::error::{Issue, io_hint};
use crate::domain::frame::swap_red_blue;

impl Cam4uApp {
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
                Err(issue) => failed.push(issue),
            }
        }

        if failed.is_empty() {
            if saved == 0 {
                window.push_notification(Notification::info("没有可保存的画面"), cx);
            } else {
                log::info!("saved {saved} snapshots");
                window.push_notification(
                    Notification::success(format!("已保存 {saved} 张截图")).title("截图已保存"),
                    cx,
                );
            }
        } else {
            let detail = failed
                .iter()
                .map(|issue| issue.log_text())
                .collect::<Vec<_>>()
                .join("; ");
            let summary = if saved > 0 {
                format!("截图保存：{saved} 张成功，{} 张失败", failed.len())
            } else {
                format!("有 {} 张截图保存失败", failed.len())
            };
            let issue = Issue::error(summary, detail).with_hint(
                "请检查系统图片目录下的 cam4u 文件夹是否存在且可写，并确认磁盘空间充足。",
            );
            // 失败统一走 GPUI Kit 通知；toast 只承载成功/信息类反馈。
            self.report_issue(issue);
            cx.notify();
        }
    }

    /// 对全部相机统一开始/停止录像。
    ///
    /// 只要有任意相机在录像，就停止全部；否则对所有正在出流的相机开始录像。
    pub(crate) fn toggle_all_recordings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let recording_count = self.recording_count();

        if recording_count > 0 {
            let mut failures = Vec::new();
            for session in self.sessions.values() {
                if let Err(error) = session.stop_recording() {
                    failures.push(error.issue());
                }
            }
            if failures.is_empty() {
                window.push_notification(
                    Notification::info(format!("正在停止 {recording_count} 路录像")),
                    cx,
                );
            } else {
                self.report_command_failures("停止录像", None, failures);
            }
        } else {
            let mut started = 0usize;
            let mut failures = Vec::new();
            for tile in &self.cameras {
                if tile.status().is_live()
                    && let Some(session) = self.sessions.get(&tile.info.id)
                {
                    match session.start_recording(recording_path(tile.info.index)) {
                        Ok(()) => started += 1,
                        Err(error) => failures.push(error.issue()),
                    }
                }
            }

            if !failures.is_empty() {
                self.report_command_failures("开始录像", Some(started), failures);
            } else if started == 0 {
                window.push_notification(Notification::warning("没有正在出流的相机"), cx);
            } else {
                window.push_notification(
                    Notification::info(format!("正在录制 {started} 路相机")),
                    cx,
                );
            }
        }

        cx.notify();
    }

    /// 命令没有送到采集线程时统一记录日志并显示通知。
    fn report_command_failures(
        &mut self,
        action: &str,
        completed: Option<usize>,
        failures: Vec<Issue>,
    ) {
        let detail = failures
            .iter()
            .map(Issue::log_text)
            .collect::<Vec<_>>()
            .join("; ");
        let summary = match completed {
            Some(completed) if completed > 0 => {
                format!("{action}：{completed} 个成功，{} 个失败", failures.len())
            }
            _ => format!("{action}失败（{} 个相机）", failures.len()),
        };
        let issue = Issue::error(summary, detail)
            .with_hint("相机采集线程可能已退出；请点击画面上的“重试”重新连接后再试。");
        self.report_issue(issue);
    }

    pub(crate) fn retry_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let Some(id) = self.tile(device).map(|tile| tile.info.id.clone()) else {
            return;
        };

        // 等待旧会话真正关闭后再重新打开，避免同一个设备节点仍被占用。
        let reaped = self.remove_camera(device, cx);
        cx.spawn(async move |this, cx| {
            if let Some(reaped) = reaped {
                let _ = reaped.recv().await;
            }
            let _ = this.update(cx, |app, cx| {
                // 等待期间用户可能取消勾选或拔掉设备；不要重新打开已禁用的相机。
                if !app.registry.is_enabled(&id) {
                    return;
                }
                let Some(info) = app.registry.discovered().get(&id).cloned() else {
                    return;
                };
                app.start_camera(info, cx);
                app.sort_cameras();
                cx.notify();
            });
        })
        .detach();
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

fn write_snapshot(tile: &CameraTile) -> Result<std::path::PathBuf, Issue> {
    let camera = tile.info.short_name();
    let no_frame = || {
        Issue::warning(
            format!("相机 {camera} 当前没有可保存的画面"),
            "尚未收到完整帧。".to_string(),
        )
        .with_hint("请等待画面出现后再截图。")
    };

    let image = tile.image().ok_or_else(no_frame)?;
    let size = image.size(0);
    let width = u32::try_from(size.width.0).map_err(|_| {
        Issue::error(
            format!("相机 {camera} 的截图尺寸无效"),
            format!("宽度 {}", size.width.0),
        )
    })?;
    let height = u32::try_from(size.height.0).map_err(|_| {
        Issue::error(
            format!("相机 {camera} 的截图尺寸无效"),
            format!("高度 {}", size.height.0),
        )
    })?;
    let mut pixels = image.as_bytes(0).ok_or_else(no_frame)?.to_vec();
    // RenderImage 内部是 BGRA；PNG 需要 RGBA。
    swap_red_blue(&mut pixels);

    let path = snapshot_path(tile.info.index);
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        let mut issue = Issue::error(
            format!("无法创建截图目录 {}", parent.display()),
            error.to_string(),
        );
        if let Some(hint) = io_hint(error.kind()) {
            issue = issue.with_hint(hint);
        }
        return Err(issue);
    }

    image::save_buffer_with_format(
        &path,
        &pixels,
        width,
        height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|error| {
        let mut issue = Issue::error(
            format!("相机 {camera} 的截图写入失败"),
            format!("{}：{error}", path.display()),
        );
        if let image::ImageError::IoError(error) = &error
            && let Some(hint) = io_hint(error.kind())
        {
            issue = issue.with_hint(hint);
        }
        issue
    })?;

    Ok(path)
}
