//! 应用根视图与业务编排。
//!
//! `Cam4uApp` 只负责把相机注册表、采集会话、指标和 UI 视图粘合起来；
//! 具体的发现差量逻辑在 [`registry`]，录制/截图等动作在 [`actions`]，
//! 布局在 [`view`]。这样根视图不会继续膨胀成上帝对象。

mod actions;
pub mod camera_settings;
pub mod camera_tile;
mod format_select;
pub mod registry;
mod view;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Duration;

use gpui_kit::AppContext;
use gpui_kit::Entity;
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::{Context, Window};

use self::camera_tile::CameraTile;
use self::registry::CameraRegistry;
use crate::capture::{CameraSnapshot, CaptureSession, SessionReaper, list_cameras};
use crate::domain::camera::{CameraId, CameraInfo, StreamFormat};
use crate::domain::control::{ControlId, ControlKind, ControlValue};
use crate::platform::app_metrics::AppMetrics;
use crate::ui::metrics::MetricsPoint;

/// 顶部汇总栏保留的采样点数（1 秒一个点，即最近一分钟）。
const SUMMARY_HISTORY_LEN: usize = 60;

/// 数字控制项使用的滑动条。
pub(crate) struct ControlSlider {
    pub(crate) entity: Entity<SliderState>,
    /// 上一次同步时驱动报告的值域和当前值。
    signature: SliderSignature,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SliderSignature {
    min: i64,
    max: i64,
    step: i64,
    value: i64,
}

pub struct Cam4uApp {
    pub(crate) cameras: Vec<CameraTile>,
    /// 会话必须由应用持有；Drop 时会等待采集线程退出并关闭设备。
    pub(crate) sessions: BTreeMap<CameraId, CaptureSession>,
    pub(crate) reaper: SessionReaper,
    /// 当前插着的全部相机（包括被用户关闭的）及启用状态。
    pub(crate) registry: CameraRegistry,
    /// 单相机聚焦视图。
    pub(crate) focused: Option<CameraId>,
    /// 参数设置视图对应的相机。
    pub(crate) settings: Option<CameraId>,
    /// 整个应用的资源占用采样。
    pub(crate) app_metrics: AppMetrics,
    /// 整个应用最近一次采样值。
    pub(crate) summary: MetricsPoint,
    /// 整个应用的历史汇总曲线。
    pub(crate) summary_history: VecDeque<MetricsPoint>,
    /// 每个相机每个数字控制项的滑动条状态。
    control_sliders: BTreeMap<(CameraId, ControlId), ControlSlider>,
}

impl Cam4uApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            cameras: Vec::new(),
            sessions: BTreeMap::new(),
            reaper: SessionReaper::new(),
            registry: CameraRegistry::new(),
            focused: None,
            settings: None,
            app_metrics: AppMetrics::new(),
            summary: MetricsPoint::default(),
            summary_history: VecDeque::with_capacity(SUMMARY_HISTORY_LEN),
            control_sliders: BTreeMap::new(),
        };

        app.apply_scan(
            match list_cameras() {
                Ok(infos) => infos,
                Err(error) => {
                    log::warn!("camera enumeration failed: {error}");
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
                let id = info.id.clone();
                self.sessions.insert(id.clone(), session);
                self.cameras.push(CameraTile::new(info, Some(metrics)));

                // 每个相机一个轻量任务：被唤醒后取走邮箱里的最新一帧。
                // 通道在会话 Drop、采集线程退出后自动关闭，任务随之结束。
                cx.spawn(async move |this, cx| {
                    while wake_rx.recv().await.is_ok() {
                        let snapshot = mailbox.take();
                        if this
                            .update(cx, |app, cx| app.apply_snapshot(&id, snapshot, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                log::error!("failed to start capture thread for {}: {error}", info.id);
                self.cameras
                    .push(CameraTile::failed(info, error.to_string()));
            }
        }
    }

    fn apply_snapshot(&mut self, id: &CameraId, snapshot: CameraSnapshot, cx: &mut Context<Self>) {
        let Some(tile) = self.cameras.iter_mut().find(|tile| &tile.info.id == id) else {
            return;
        };

        tile.apply(snapshot, cx);
        self.sync_control_sliders(id, cx);
        cx.notify();
    }

    /// 让每个数字控制项都有一个与当前 capabilities 对齐的滑动条。
    ///
    /// 滑动条在用户拖动时自己维护数值；这里只在驱动报告的值域/当前值变化时
    /// 重建对应实体（例如 Reset、格式切换、或驱动自动改变值）。
    fn sync_control_sliders(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let controls: Vec<(ControlId, i64, i64, i64, i64)> = self
            .cameras
            .iter()
            .find(|tile| &tile.info.id == device)
            .and_then(CameraTile::capabilities)
            .map(|capabilities| {
                capabilities
                    .controls
                    .iter()
                    .filter_map(|control| match control.kind {
                        ControlKind::Integer {
                            min,
                            max,
                            step,
                            value,
                        } => Some((control.id, min, max, step, value)),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let stale: Vec<_> = self
            .control_sliders
            .keys()
            .filter(|(camera, control)| {
                camera == device && !controls.iter().any(|(id, ..)| id == control)
            })
            .cloned()
            .collect();
        for key in stale {
            self.control_sliders.remove(&key);
        }

        for (id, min, max, step, value) in controls {
            if min >= max {
                self.control_sliders.remove(&(device.clone(), id));
                continue;
            }

            let key = (device.clone(), id);
            let signature = SliderSignature {
                min,
                max,
                step,
                value,
            };
            if let Some(existing) = self.control_sliders.get_mut(&key) {
                if existing.signature == signature {
                    continue;
                }
                let limits_unchanged = existing.signature.min == min
                    && existing.signature.max == max
                    && existing.signature.step == step;
                let slider_value = existing.entity.read(cx).value().end().round() as i64;
                if limits_unchanged && slider_value == value {
                    existing.signature = signature;
                    continue;
                }
            }

            let slider = cx.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(step.max(1) as f32)
                    .default_value(value as f32)
            });
            let control_device = device.clone();
            let subscription = cx.subscribe(&slider, move |app, _, event: &SliderEvent, cx| {
                let SliderEvent::Release(value) = event else {
                    return;
                };
                let value = value.end().round() as i64;
                app.set_camera_control(&control_device, id, ControlValue::Integer(value), cx);
            });
            subscription.detach();
            self.control_sliders.insert(
                key,
                ControlSlider {
                    entity: slider,
                    signature,
                },
            );
        }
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

        if crate::capture::profile::env_flag("CAM4U_PROFILE") {
            let gpu = if summary.gpu_available {
                format!("{:.1}%", summary.gpu)
            } else {
                "N/A".to_string()
            };
            log::info!(
                "app profile: render {:.1} fps | cpu {:.1}% | gpu {} | rss {:.1} MB",
                summary.fps,
                summary.cpu,
                gpu,
                summary.ram_bytes as f64 / 1_048_576.0
            );
        }

        cx.notify();
    }

    fn remove_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        // 会话的 join 可能等待驱动返回，交给后台 reaper，避免冻结 UI。
        if let Some(session) = self.sessions.remove(device) {
            self.reaper.reap(session);
        }

        self.control_sliders
            .retain(|(camera, _), _| camera != device);

        if let Some(index) = self.cameras.iter().position(|tile| &tile.info.id == device) {
            let mut tile = self.cameras.remove(index);
            tile.release(cx);
        }

        if self.focused.as_ref() == Some(device) {
            self.focused = None;
        }
        if self.settings.as_ref() == Some(device) {
            self.settings = None;
        }
    }

    /// 画面单击/双击处理：单击延时打开设置，双击切换聚焦视图。
    ///
    /// 单击延时是为了避免双击时的第一次 click 立刻打开设置面板。
    pub(crate) fn handle_camera_click(
        &mut self,
        device: &CameraId,
        click_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(token) = self
            .cameras
            .iter_mut()
            .find(|tile| &tile.info.id == device)
            .map(CameraTile::bump_click_token)
        else {
            return;
        };

        if click_count >= 2 {
            window.toggle_fullscreen();
            self.toggle_focus_camera(device, cx);
            return;
        }

        let device = device.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update(cx, |app, cx| {
                let should_open = app
                    .cameras
                    .iter()
                    .find(|tile| tile.info.id == device)
                    .is_some_and(|tile| tile.click_token() == token);
                if should_open {
                    app.open_settings(&device, cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn toggle_focus_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let already_focused = self.focused.as_ref() == Some(device);
        self.focused = if already_focused {
            None
        } else {
            Some(device.clone())
        };
        if !already_focused {
            self.settings = None;
        }
        cx.notify();
    }

    /// 用户勾选/取消勾选相机。取消勾选会立即停止采集并从网格移除。
    pub(crate) fn set_camera_enabled(
        &mut self,
        device: &CameraId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.registry.set_enabled(device, enabled) {
            return;
        }

        self.sync_sessions(cx);
        self.sort_cameras();
        self.retry_errored(cx);
        cx.notify();
    }

    /// 根据注册表启停会话，保证只有被选中的相机在运行。
    fn sync_sessions(&mut self, cx: &mut Context<Self>) {
        let stale: Vec<CameraId> = self
            .cameras
            .iter()
            .map(|tile| tile.info.id.clone())
            .filter(|id| !self.registry.is_enabled(id) || !self.registry.contains(id))
            .collect();
        for id in stale {
            self.remove_camera(&id, cx);
        }

        let to_start: Vec<CameraInfo> = self
            .registry
            .discovered()
            .values()
            .filter(|info| {
                self.registry.is_enabled(&info.id)
                    && !self.sessions.contains_key(&info.id)
                    && !self.cameras.iter().any(|tile| tile.info.id == info.id)
            })
            .cloned()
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

    pub(crate) fn open_settings(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        self.focused = None;
        self.settings = Some(device.clone());
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
        }
    }

    pub(crate) fn set_camera_format(
        &mut self,
        device: &CameraId,
        format: StreamFormat,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.sessions.get(device) {
            session.set_format(format);
        }
        cx.notify();
    }

    pub(crate) fn set_camera_control(
        &mut self,
        device: &CameraId,
        id: ControlId,
        value: ControlValue,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.sessions.get(device) {
            session.set_control(id, value);
        }
        cx.notify();
    }

    pub(crate) fn reset_camera_controls(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(device) {
            session.reset_controls();
        }
        cx.notify();
    }

    pub(crate) fn settings_tile(&self) -> Option<&CameraTile> {
        let device = self.settings.as_ref()?;
        self.cameras.iter().find(|tile| &tile.info.id == device)
    }

    pub(crate) fn focused_tile(&self) -> Option<&CameraTile> {
        let device = self.focused.as_ref()?;
        self.cameras.iter().find(|tile| &tile.info.id == device)
    }

    /// 定时热插拔检查：只有发现的设备集合变化时才重建。
    ///
    /// 自动扫描不会移除仍在出流的相机，避免一次枚举抖动导致预览被中断；
    /// 相机真正掉线后采集线程会进入 Error，下一轮扫描再清理。
    fn auto_refresh(&mut self, cx: &mut Context<Self>) {
        let infos = match list_cameras() {
            Ok(infos) => infos,
            Err(error) => {
                log::warn!("camera enumeration failed; keeping current state: {error}");
                return;
            }
        };
        let discovered: BTreeSet<CameraId> = infos.iter().map(|info| info.id.clone()).collect();
        let known: BTreeSet<CameraId> = self.registry.discovered().keys().cloned().collect();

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
        let live: BTreeSet<CameraId> = self
            .cameras
            .iter()
            .filter(|tile| tile.status().is_live())
            .map(|tile| tile.info.id.clone())
            .collect();

        let diff = self
            .registry
            .apply_scan(infos, |id| !remove_live_missing && live.contains(id));

        for id in &diff.removed {
            self.remove_camera(id, cx);
        }

        self.sync_sessions(cx);
        self.sort_cameras();
        self.retry_errored(cx);
        cx.notify();
    }

    fn sort_cameras(&mut self) {
        self.cameras.sort_by_key(|tile| tile.info.index);
    }

    pub(crate) fn live_count(&self) -> usize {
        self.cameras
            .iter()
            .filter(|tile| tile.status().is_live())
            .count()
    }

    pub(crate) fn recording_count(&self) -> usize {
        self.cameras
            .iter()
            .filter(|tile| tile.is_recording())
            .count()
    }

    pub(crate) fn has_frames(&self) -> bool {
        self.cameras.iter().any(|tile| tile.has_image())
    }

    pub(crate) fn is_focused(&self) -> bool {
        self.focused.is_some() || self.settings.is_some()
    }
}
