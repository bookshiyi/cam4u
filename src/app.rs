//! 应用根视图：持有采集会话与相机磁贴，负责布局和生命周期。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::{Context, IntoElement, Render, Window, div, prelude::*, px};

use crate::app_metrics::AppMetrics;
use crate::camera::{
    CameraInfo, CameraSnapshot, CaptureSession, SessionReaper, list_cameras, recording_path,
    snapshot_path,
};
use crate::ui::metrics::MetricsPoint;
use crate::ui::{self, camera_tile::CameraTile, theme};

/// 顶部汇总栏保留的采样点数（1 秒一个点，即最近一分钟）。
const SUMMARY_HISTORY_LEN: usize = 60;

pub struct Cam4uApp {
    cameras: Vec<CameraTile>,
    /// 会话必须由应用持有；Drop 时会等待采集线程退出并关闭设备。
    sessions: BTreeMap<PathBuf, CaptureSession>,
    reaper: SessionReaper,
    /// 当前插着的全部相机（包括被用户关闭的）。
    discovered: BTreeMap<PathBuf, CameraInfo>,
    /// 用户选择要显示的相机。
    enabled: BTreeSet<PathBuf>,
    /// 单相机聚焦视图。
    focused: Option<PathBuf>,
    /// 参数设置视图对应的相机。
    settings: Option<PathBuf>,
    /// 正在等待旧采集线程释放设备的相机。
    pending_retries: BTreeSet<PathBuf>,
    /// 整个应用的资源占用采样。
    app_metrics: AppMetrics,
    /// 整个应用最近一次采样值。
    summary: MetricsPoint,
    /// 整个应用的历史汇总曲线。
    summary_history: VecDeque<MetricsPoint>,
    /// 是否显示 gpui-fps 自带的性能 HUD。
    show_perf: bool,
}

impl Cam4uApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            cameras: Vec::new(),
            sessions: BTreeMap::new(),
            reaper: SessionReaper::new(),
            discovered: BTreeMap::new(),
            enabled: BTreeSet::new(),
            focused: None,
            settings: None,
            pending_retries: BTreeSet::new(),
            app_metrics: AppMetrics::new(),
            summary: MetricsPoint::default(),
            summary_history: VecDeque::with_capacity(SUMMARY_HISTORY_LEN),
            show_perf: true,
        };

        app.apply_scan(
            match list_cameras() {
                Ok(infos) => infos,
                Err(error) => {
                    log::warn!("camera enumeration failed: {error:#}");
                    Vec::new()
                }
            },
            true,
            cx,
        );

        // 定时检查热插拔/异常相机；只有设备集合或状态变化时才重建。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |app, cx| app.auto_refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // 每秒采样一次 CPU / 内存，并追加到每个相机的历史曲线。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |app, cx| app.sample_metrics(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        app
    }

    fn start_camera(&mut self, info: CameraInfo, cx: &mut Context<Self>) {
        match CaptureSession::start(info.clone()) {
            Ok((session, wake_rx)) => {
                let mailbox = session.mailbox().clone();
                let metrics = session.metrics().clone();
                self.sessions.insert(info.device.clone(), session);
                self.cameras
                    .push(CameraTile::new(info.clone(), Some(metrics)));

                // 每个相机一个轻量任务：被唤醒后取走邮箱里的最新一帧。
                // 通道在会话 Drop、采集线程退出后自动关闭，任务随之结束。
                let device = info.device.clone();
                cx.spawn(async move |this, cx| {
                    while wake_rx.recv().await.is_ok() {
                        let snapshot = mailbox.take();
                        if this
                            .update(cx, |app, cx| app.apply_snapshot(&device, snapshot, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                log::error!(
                    "failed to start capture thread for {}: {error}",
                    info.device.display()
                );
                self.cameras
                    .push(CameraTile::failed(info, error.to_string()));
            }
        }
    }

    fn apply_snapshot(&mut self, device: &Path, snapshot: CameraSnapshot, cx: &mut Context<Self>) {
        let Some(tile) = self
            .cameras
            .iter_mut()
            .find(|tile| tile.info.device == device)
        else {
            return;
        };

        tile.apply(snapshot, cx);
        cx.notify();
    }

    /// 每秒调用：采样整个应用和各相机的资源，并追加历史点。
    fn sample_metrics(&mut self, cx: &mut Context<Self>) {
        // 顶部展示整个进程的 CPU / GPU / RAM / FPS。
        let app = self.app_metrics.sample();
        let summary = MetricsPoint {
            fps: app.fps,
            cpu: app.cpu,
            gpu: app.gpu,
            ram_bytes: app.memory_bytes,
            gpu_available: app.gpu_available,
        };

        // 每相机的 GPU 仍需把进程 GPU 按「分辨率 × 帧率」分摊。
        let gpu = app.gpu_available.then_some(app.gpu);
        let weights: Vec<f64> = self.cameras.iter().map(|tile| tile.gpu_weight()).collect();
        let total_weight: f64 = weights.iter().sum();

        for (tile, weight) in self.cameras.iter_mut().zip(weights) {
            let share = gpu.and_then(|total_gpu| {
                (total_weight > 0.0 && weight > 0.0)
                    .then(|| (total_gpu as f64 * weight / total_weight) as f32)
            });
            tile.sample_metrics(share);
        }

        if self.summary_history.len() >= SUMMARY_HISTORY_LEN {
            self.summary_history.pop_front();
        }
        self.summary_history.push_back(summary);
        self.summary = summary;

        cx.notify();
    }

    /// 展开/收起某个相机的资源曲线。
    pub(crate) fn toggle_metrics(&mut self, device: &Path, cx: &mut Context<Self>) {
        let auto_show = self.focused.as_deref() == Some(device) || self.cameras.len() <= 2;
        if let Some(tile) = self
            .cameras
            .iter_mut()
            .find(|tile| tile.info.device == device)
        {
            tile.toggle_metrics(auto_show);
            cx.notify();
        }
    }

    /// 显示/隐藏 gpui-fps 的性能 HUD。
    pub(crate) fn toggle_perf(&mut self, cx: &mut Context<Self>) {
        self.show_perf = !self.show_perf;
        cx.notify();
    }

    fn remove_camera(&mut self, device: &Path, cx: &mut Context<Self>) {
        // 会话的 join 可能等待驱动返回，交给后台 reaper，避免冻结 UI。
        if let Some(session) = self.sessions.remove(device) {
            self.reaper.reap(session);
        }

        self.pending_retries.remove(device);
        self.remove_camera_tile(device, cx);
    }

    /// 移除相机磁贴并清理相关的聚焦/设置视图，不处理采集会话。
    fn remove_camera_tile(&mut self, device: &Path, cx: &mut Context<Self>) {
        if let Some(index) = self
            .cameras
            .iter()
            .position(|tile| tile.info.device == device)
        {
            let mut tile = self.cameras.remove(index);
            tile.release(cx);
        }

        if self.focused.as_deref() == Some(device) {
            self.focused = None;
        }
        if self.settings.as_deref() == Some(device) {
            self.settings = None;
        }
    }

    pub(crate) fn toggle_focus_camera(&mut self, device: &Path, cx: &mut Context<Self>) {
        let already_focused = self.focused.as_deref() == Some(device);
        self.focused = if already_focused {
            None
        } else {
            Some(device.to_path_buf())
        };
        if !already_focused {
            self.settings = None;
        }
        cx.notify();
    }

    /// 用户勾选/取消勾选相机。取消勾选会立即停止采集并从网格移除。
    pub(crate) fn set_camera_enabled(
        &mut self,
        device: &Path,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if enabled {
            if !self.discovered.contains_key(device) {
                return;
            }
            self.enabled.insert(device.to_path_buf());
        } else {
            self.enabled.remove(device);
        }

        self.sync_sessions(cx);
        self.sort_cameras();
        self.retry_errored(cx);
        cx.notify();
    }

    /// 根据 `enabled` 与 `discovered` 启停会话，保证只有被选中的相机在运行。
    fn sync_sessions(&mut self, cx: &mut Context<Self>) {
        let stale: Vec<PathBuf> = self
            .cameras
            .iter()
            .map(|tile| tile.info.device.clone())
            .filter(|device| {
                !self.enabled.contains(device) || !self.discovered.contains_key(device)
            })
            .collect();
        for device in stale {
            self.remove_camera(&device, cx);
        }

        let to_start: Vec<CameraInfo> = self
            .discovered
            .iter()
            .filter(|(device, _)| {
                self.enabled.contains(*device)
                    && !self.sessions.contains_key(*device)
                    && !self.cameras.iter().any(|tile| tile.info.device == **device)
                    && !self.pending_retries.contains(*device)
            })
            .map(|(_, info)| info.clone())
            .collect();
        for info in to_start {
            self.start_camera(info, cx);
        }
    }

    pub(crate) fn show_grid(&mut self, cx: &mut Context<Self>) {
        let had_focus = self.focused.take().is_some();
        let had_settings = self.settings.take().is_some();
        if had_focus || had_settings {
            cx.notify();
        }
    }

    pub(crate) fn open_settings(&mut self, device: &Path, cx: &mut Context<Self>) {
        self.focused = None;
        self.settings = Some(device.to_path_buf());
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn set_camera_format(
        &mut self,
        device: &Path,
        format: nokhwa::utils::CameraFormat,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.sessions.get(device) {
            session.set_format(format);
        }
        cx.notify();
    }

    pub(crate) fn set_camera_control(
        &mut self,
        device: &Path,
        id: nokhwa::utils::KnownCameraControl,
        value: nokhwa::utils::ControlValueSetter,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.sessions.get(device) {
            session.set_control(id, value);
        }
        cx.notify();
    }

    fn settings_tile(&self) -> Option<&CameraTile> {
        let device = self.settings.as_deref()?;
        self.cameras.iter().find(|tile| tile.info.device == device)
    }

    fn focused_tile(&self) -> Option<&CameraTile> {
        let device = self.focused.as_deref()?;
        self.cameras.iter().find(|tile| tile.info.device == device)
    }

    /// 把当前画面保存为 PNG，并弹出通知。
    pub(crate) fn save_snapshot(
        &mut self,
        device: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tile) = self.cameras.iter().find(|tile| tile.info.device == device) else {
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
    pub(crate) fn toggle_recording(&mut self, device: &Path, cx: &mut Context<Self>) {
        let Some(tile) = self.cameras.iter().find(|tile| tile.info.device == device) else {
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
        let recording_count = self
            .cameras
            .iter()
            .filter(|tile| tile.is_recording())
            .count();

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
                    && let Some(session) = self.sessions.get(&tile.info.device)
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

    pub(crate) fn retry_camera(&mut self, device: &Path, cx: &mut Context<Self>) {
        let Some(info) = self
            .cameras
            .iter()
            .find(|tile| tile.info.device == device)
            .map(|tile| tile.info.clone())
        else {
            return;
        };

        // 先移除磁贴，但不要立刻重开设备：旧采集线程可能仍持有句柄，
        // 必须等 reaper 完成 Drop（关闭设备）后再启动新会话，否则会 EBUSY。
        let session = self.sessions.remove(device);
        self.remove_camera_tile(device, cx);
        self.pending_retries.insert(device.to_path_buf());

        let done = session.map(|session| self.reaper.reap_and_signal(session));
        let retry_device = device.to_path_buf();
        cx.spawn(async move |this, cx| {
            if let Some(done) = done {
                let _ = done.recv().await;
            }

            let _ = this.update(cx, |app, cx| {
                app.pending_retries.remove(&retry_device);
                let can_start = app.enabled.contains(&retry_device)
                    && app.discovered.contains_key(&retry_device)
                    && !app.sessions.contains_key(&retry_device)
                    && !app
                        .cameras
                        .iter()
                        .any(|tile| tile.info.device == retry_device);
                if can_start {
                    app.start_camera(info, cx);
                    app.sort_cameras();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 重启所有处于 Error 状态的已启用相机（例如带宽释放后）。
    fn retry_errored(&mut self, cx: &mut Context<Self>) {
        let errored: Vec<PathBuf> = self
            .cameras
            .iter()
            .filter(|tile| tile.status().is_error() && self.enabled.contains(&tile.info.device))
            .map(|tile| tile.info.device.clone())
            .collect();

        for device in errored {
            self.retry_camera(&device, cx);
        }
    }

    /// 定时热插拔检查：只有发现的设备集合变化时才重建。
    ///
    /// 自动扫描不会移除仍在出流的相机，避免一次枚举抖动导致预览被中断；
    /// 相机真正掉线后采集线程会进入 Error，下一轮扫描再清理。
    fn auto_refresh(&mut self, cx: &mut Context<Self>) {
        let infos = match list_cameras() {
            Ok(infos) => infos,
            Err(error) => {
                log::warn!("camera enumeration failed; keeping current state: {error:#}");
                return;
            }
        };
        let discovered: BTreeSet<PathBuf> = infos.iter().map(|info| info.device.clone()).collect();
        let known: BTreeSet<PathBuf> = self.discovered.keys().cloned().collect();

        if discovered != known {
            log::debug!("camera set changed: {known:?} -> {discovered:?}");
            self.apply_scan(infos, false, cx);
        }
    }

    fn apply_scan(
        &mut self,
        infos: Vec<CameraInfo>,
        remove_live_missing: bool,
        cx: &mut Context<Self>,
    ) {
        let infos: BTreeMap<PathBuf, CameraInfo> = infos
            .into_iter()
            .map(|info| (info.device.clone(), info))
            .collect();

        let missing: Vec<PathBuf> = self
            .discovered
            .keys()
            .filter(|device| !infos.contains_key(*device))
            .cloned()
            .collect();
        for device in missing {
            let is_live = self
                .cameras
                .iter()
                .any(|tile| tile.info.device == device && tile.status().is_live());
            if remove_live_missing || !is_live {
                self.discovered.remove(&device);
                self.enabled.remove(&device);
                self.remove_camera(&device, cx);
            }
        }

        for (device, info) in infos {
            if !self.discovered.contains_key(&device) {
                // 新插入的设备默认开启；用户之后可以随时取消勾选。
                self.enabled.insert(device.clone());
            }
            self.discovered.insert(device, info);
        }

        self.sync_sessions(cx);
        self.sort_cameras();
        self.retry_errored(cx);
        cx.notify();
    }

    fn sort_cameras(&mut self) {
        self.cameras.sort_by_key(|tile| tile.info.index);
    }

    fn live_count(&self) -> usize {
        self.cameras
            .iter()
            .filter(|tile| tile.status().is_live())
            .count()
    }
}

fn write_snapshot(tile: &CameraTile) -> Result<std::path::PathBuf, String> {
    let image = tile.image().ok_or("no frame available yet")?;
    let size = image.size(0);
    let width = u32::try_from(size.width.0).map_err(|_| "invalid frame width")?;
    let height = u32::try_from(size.height.0).map_err(|_| "invalid frame height")?;
    let pixels = image.as_bytes(0).ok_or("no frame available yet")?;

    let path = snapshot_path(tile.info.index);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("create snapshot directory: {error}"))?;
    }

    image::save_buffer_with_format(
        &path,
        pixels,
        width,
        height,
        image::ColorType::Rgba8,
        image::ImageFormat::Png,
    )
    .map_err(|error| error.to_string())?;

    Ok(path)
}

impl Render for Cam4uApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app_metrics.record_frame();

        let focused = self.focused.is_some();
        let body = if let Some(tile) = self.settings_tile() {
            ui::settings_view(tile, cx)
        } else if let Some(tile) = self.focused_tile() {
            div()
                .size_full()
                .child(tile.render(cx, true))
                .into_any_element()
        } else if self.cameras.is_empty() {
            ui::empty_state(!self.discovered.is_empty())
        } else {
            ui::camera_grid(&self.cameras, self.cameras.len() <= 2, cx)
        };
        let selector = (!self.discovered.is_empty())
            .then(|| ui::camera_selector(&self.discovered, &self.enabled, cx));

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::window_bg())
            .text_color(theme::text())
            .child(ui::header(
                ui::HeaderStats {
                    live_count: self.live_count(),
                    recording_count: self
                        .cameras
                        .iter()
                        .filter(|tile| tile.is_recording())
                        .count(),
                    has_frames: self.cameras.iter().any(|tile| tile.has_image()),
                    focused: focused || self.settings.is_some(),
                    perf_visible: self.show_perf,
                },
                cx,
            ))
            .child(ui::metrics::metrics_bar(
                self.summary,
                &self.summary_history,
            ))
            .when_some(selector, |element, selector| element.child(selector))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .p(px(theme::GAP))
                    .child(body)
                    .when(self.show_perf, |element| {
                        element.child(gpui_fps::fps_monitor(window, cx))
                    }),
            )
    }
}
