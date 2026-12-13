//! 应用根视图与业务编排。
//!
//! `Cam4uApp` 只负责把相机注册表、采集会话、指标和 UI 视图粘合起来；
//! 具体的发现差量逻辑在 [`registry`]，录制/截图等动作在 `actions`，
//! 布局计算和主次切换动画在 `camera_layout`，识别标签的旋转/底色绘制在
//! `detection_label`。这样根视图不会继续膨胀成上帝对象。

mod actions;
mod camera_layout;
mod camera_settings;
mod camera_tile;
mod detection_label;
mod format_select;
mod notices;
pub mod registry;
mod update;
mod view;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use gpui_kit::AppContext;
use gpui_kit::Context;
use gpui_kit::Entity;
use gpui_kit::component::slider::{SliderEvent, SliderState};

use self::camera_tile::CameraTile;
use self::registry::CameraRegistry;
use crate::capture::{CameraSnapshot, CaptureSession, SessionReaper, list_cameras};
use crate::domain::camera::{CameraId, CameraInfo, StreamFormat};
use crate::domain::control::{ControlId, ControlKind, ControlValue};
use crate::domain::detection::{ScanFormat, ScanFormats};
use crate::domain::error::{Issue, Severity};
use crate::platform::MetricsPoint;
use crate::platform::app_metrics;
use crate::ui::metrics::{HISTORY_LEN, format_gpu};
use crate::util::{env_flag, format_bytes};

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
    /// 切换前的聚焦相机；用于计算每个画面动画的起点。
    pub(crate) layout_previous_focus: Option<CameraId>,
    /// 主次布局切换次数；作为动画元素 ID，保证每次切换都重新播放过渡。
    pub(crate) layout_animation: u64,
    /// 参数设置视图对应的相机。
    pub(crate) settings: Option<CameraId>,
    /// 全局扫码检测码制；新建的相机会沿用当前选择。
    pub(crate) scan_formats: ScanFormats,
    /// UI 渲染帧计数；后台采样线程据此计算应用 FPS。
    pub(crate) frames: Arc<AtomicU64>,
    /// 整个应用的历史汇总曲线；最后一个点即当前值。
    pub(crate) summary_history: VecDeque<MetricsPoint>,
    /// 侧栏宽度按最长设备名计算；设备集合或 DPI 变化时失效。
    pub(crate) sidebar_width: Option<f32>,
    /// 计算侧栏宽度时的缩放比例。
    pub(crate) sidebar_scale: Option<f32>,
    /// 每个相机每个数字控制项的滑动条状态。
    control_sliders: BTreeMap<(CameraId, ControlId), ControlSlider>,
    /// 启动检查、下载进度、更新对话框状态。
    pub(crate) update: update::UpdateModel,
    /// 等待在渲染时交给 GPUI Kit 通知系统的后台错误。
    pub(crate) pending_notices: VecDeque<Issue>,
    /// 上一次设备枚举是否失败；只在状态变化时提示，避免每 2 秒重复弹出。
    enumeration_failed: bool,
}

impl Cam4uApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut app = Self {
            cameras: Vec::new(),
            sessions: BTreeMap::new(),
            reaper: SessionReaper::new(),
            registry: CameraRegistry::new(),
            focused: None,
            layout_previous_focus: None,
            layout_animation: 0,
            settings: None,
            scan_formats: ScanFormats::default(),
            frames: Arc::new(AtomicU64::new(0)),
            summary_history: VecDeque::with_capacity(HISTORY_LEN),
            sidebar_width: None,
            sidebar_scale: None,
            control_sliders: BTreeMap::new(),
            update: update::UpdateModel::default(),
            pending_notices: VecDeque::new(),
            enumeration_failed: false,
        };

        let infos = match list_cameras() {
            Ok(infos) => infos,
            Err(error) => {
                let issue = error.issue();
                issue.log_at(Severity::Warning);
                app.enumeration_failed = true;
                app.show_issue(issue);
                Vec::new()
            }
        };
        app.apply_scan(infos, true, cx);

        // 定时检查热插拔/异常相机；设备集合或元信息变化时才重建。
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |app, cx| app.auto_refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        // 后台线程每秒采样一次 CPU / 内存；UI 只负责应用结果，避免在
        // GPUI 主线程读取 /proc、遍历进程树或刷新 sysinfo。
        let (metrics_tx, metrics_rx) = async_channel::bounded(1);
        app_metrics::spawn(metrics_tx, Arc::clone(&app.frames));
        cx.spawn(async move |this, cx| {
            while let Ok(sample) = metrics_rx.recv().await {
                if this
                    .update(cx, |app, cx| app.apply_metrics(sample, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // 启动后延迟检查更新；debug 构建默认跳过，避免开发时覆盖本地二进制。
        app.start_update_check(false, cx);

        app
    }

    fn start_camera(&mut self, info: CameraInfo, cx: &mut Context<Self>) {
        match CaptureSession::start(info.clone(), self.scan_formats) {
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
                let issue = error.issue();
                issue.log();
                // 致命错误只显示在磁贴内，避免和通知面板重复展示同一条错误。
                self.cameras.push(CameraTile::failed(info, issue));
            }
        }
    }

    fn apply_snapshot(
        &mut self,
        id: &CameraId,
        mut snapshot: CameraSnapshot,
        cx: &mut Context<Self>,
    ) {
        if let Some(issue) = snapshot.issue.take() {
            self.show_issue(issue);
        }

        let Some(index) = self.cameras.iter().position(|tile| &tile.info.id == id) else {
            return;
        };

        let applied = self.cameras[index].apply(snapshot, cx);
        if let Some(issue) = applied.issue {
            issue.log();
            self.show_issue(issue);
        }
        // 控制项只在 capabilities 真正更新时同步；逐帧比较会白跑一遍滑动条扫描。
        if applied.capabilities_changed {
            self.sync_control_sliders(id, cx);
        }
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

    /// 整个应用最近一次采样值。
    pub(crate) fn summary(&self) -> MetricsPoint {
        self.summary_history.back().copied().unwrap_or_default()
    }

    /// 后台采样线程每秒推送一次；这里只把结果分摊到相机并更新曲线。
    fn apply_metrics(&mut self, summary: MetricsPoint, cx: &mut Context<Self>) {
        // 每相机的 GPU 仍需把进程 GPU 按「分辨率 × 帧率」分摊。
        let gpu = summary.gpu_available.then_some(summary.gpu);
        let weights: Vec<f64> = self.cameras.iter().map(|tile| tile.gpu_weight()).collect();
        let total_weight: f64 = weights.iter().sum();

        for (tile, weight) in self.cameras.iter_mut().zip(weights) {
            let share = gpu.and_then(|total_gpu| {
                (total_weight > 0.0 && weight > 0.0)
                    .then(|| (total_gpu as f64 * weight / total_weight) as f32)
            });
            tile.sample_metrics(share);
        }

        if self.summary_history.len() >= HISTORY_LEN {
            self.summary_history.pop_front();
        }
        self.summary_history.push_back(summary);

        if env_flag("CAM4U_PROFILE") {
            log::info!(
                "app profile: render {:.1} fps | cpu {:.1}% | gpu {} | rss {}",
                summary.fps,
                summary.cpu,
                format_gpu(summary.gpu, summary.gpu_available, false),
                format_bytes(summary.ram_bytes)
            );
        }

        cx.notify();
    }

    /// 移除相机；返回一个在设备真正关闭后完成的通道（用于重试前等待）。
    fn remove_camera(
        &mut self,
        device: &CameraId,
        cx: &mut Context<Self>,
    ) -> Option<async_channel::Receiver<()>> {
        // 会话的 join 可能等待驱动返回，交给后台 reaper，避免冻结 UI。
        let reaped = self
            .sessions
            .remove(device)
            .map(|session| self.reaper.reap(session));

        self.control_sliders
            .retain(|(camera, _), _| camera != device);

        if let Some(index) = self.cameras.iter().position(|tile| &tile.info.id == device) {
            let mut tile = self.cameras.remove(index);
            tile.release(cx);
        }

        if self.focused.as_ref() == Some(device) {
            self.set_focused(None, cx);
        }
        if self.settings.as_ref() == Some(device) {
            self.settings = None;
        }

        reaped
    }

    /// 画面单击处理：把该相机放大为主画面，其余相机缩到底部边缘；
    /// 再次点击已经居中的主画面则回到等分网格。
    ///
    /// 设置面板只由信息条上的设置按钮打开，画面点击不再打开设置。
    /// 双击仍会触发两次 click 事件，这里忽略第二次，避免刚放大的画面又被还原。
    pub(crate) fn handle_camera_click(
        &mut self,
        device: &CameraId,
        click_count: usize,
        cx: &mut Context<Self>,
    ) {
        if click_count > 1 {
            return;
        }
        self.toggle_focus_camera(device, cx);
    }

    pub(crate) fn toggle_focus_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        let target = if self.focused.as_ref() == Some(device) {
            None
        } else {
            Some(device.clone())
        };
        self.set_focused(target, cx);
    }

    /// 统一更新聚焦相机；任何会改变主次布局的入口都经过这里，保证动画起点和代数同步。
    fn set_focused(&mut self, focused: Option<CameraId>, cx: &mut Context<Self>) {
        if self.focused == focused {
            return;
        }
        self.layout_previous_focus = self.focused.take();
        self.focused = focused;
        self.layout_animation = self.layout_animation.wrapping_add(1);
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
        // `enabled ⊆ discovered` 是注册表不变量，因此 `!is_enabled` 同时覆盖
        // “用户关闭”和“设备已移除”两种情况。
        let stale: Vec<CameraId> = self
            .cameras
            .iter()
            .map(|tile| tile.info.id.clone())
            .filter(|id| !self.registry.is_enabled(id))
            .collect();
        for id in stale {
            let _ = self.remove_camera(&id, cx);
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
        self.set_focused(None, cx);
    }

    pub(crate) fn open_settings(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        self.settings = Some(device.clone());
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
        }
    }

    /// 勾选或取消勾选单个码制。
    pub(crate) fn set_scan_format(
        &mut self,
        format: ScanFormat,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut formats = self.scan_formats;
        formats.set(format, enabled);
        self.set_scan_formats(formats, cx);
    }

    /// 替换全局扫码检测码制，并通知所有正在运行的采集线程。
    ///
    /// 新相机启动时会使用最新的 `scan_formats`，所以这里不需要重启会话。
    pub(crate) fn set_scan_formats(&mut self, formats: ScanFormats, cx: &mut Context<Self>) {
        if self.scan_formats == formats {
            return;
        }
        self.scan_formats = formats;

        for session in self.sessions.values() {
            if let Err(error) = session.set_scan_formats(formats) {
                // 采集线程已经退出时会返回错误；相机的“重试”会以新设置重建会话。
                let issue = error.issue();
                issue.log_at(Severity::Warning);
            }
        }
        cx.notify();
    }

    pub(crate) fn set_camera_format(
        &mut self,
        device: &CameraId,
        format: StreamFormat,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.sessions.get(device)
            && let Err(error) = session.set_format(format)
        {
            let issue = error.issue();
            issue.log();
            self.show_issue(issue);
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
        if let Some(session) = self.sessions.get(device)
            && let Err(error) = session.set_control(id, value)
        {
            let issue = error.issue();
            issue.log_at(Severity::Warning);
            self.show_issue(issue);
        }
        cx.notify();
    }

    pub(crate) fn reset_camera_controls(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(device)
            && let Err(error) = session.reset_controls()
        {
            let issue = error.issue();
            issue.log_at(Severity::Warning);
            self.show_issue(issue);
        }
        cx.notify();
    }

    pub(crate) fn settings_tile(&self) -> Option<&CameraTile> {
        let device = self.settings.as_ref()?;
        self.cameras.iter().find(|tile| &tile.info.id == device)
    }

    /// 定时热插拔检查：设备集合或设备元信息变化时重建。
    ///
    /// 自动扫描不会移除仍在出流的相机，避免一次枚举抖动导致预览被中断；
    /// 相机真正掉线后采集线程会进入 Error，下一轮扫描再清理。
    fn auto_refresh(&mut self, cx: &mut Context<Self>) {
        let infos = match list_cameras() {
            Ok(infos) => {
                self.enumeration_failed = false;
                infos
            }
            Err(error) => {
                let issue = error.issue();
                log::warn!("{}; keeping current state", issue.log_text());
                // 扫描每 2 秒一次；只在“正常 → 失败”时提示一次，避免重复弹窗。
                if !self.enumeration_failed {
                    self.enumeration_failed = true;
                    self.show_issue(issue);
                }
                cx.notify();
                return;
            }
        };
        // 不仅比较 ID 集合：设备名、位置等元信息变化也要走 apply_scan，
        // 否则选择器和磁贴会一直保留旧名称。
        let known = self.registry.discovered();
        let changed = infos.len() != known.len()
            || infos.iter().any(|info| known.get(&info.id) != Some(info));

        if changed {
            log::debug!(
                "camera scan changed: {} -> {} devices",
                known.len(),
                infos.len()
            );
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
        if !(diff.added.is_empty() && diff.updated.is_empty() && diff.removed.is_empty()) {
            log::debug!(
                "camera scan diff: +{:?} ~{:?} -{:?}",
                diff.added,
                diff.updated,
                diff.removed
            );
            self.sidebar_width = None;
        }

        for id in &diff.removed {
            let _ = self.remove_camera(id, cx);
        }

        // 设备名称/位置等元信息变化时同步到已存在的磁贴，避免选择器与画面信息不一致。
        for id in &diff.updated {
            let Some(info) = self.registry.discovered().get(id).cloned() else {
                continue;
            };
            if let Some(tile) = self.cameras.iter_mut().find(|tile| &tile.info.id == id) {
                tile.info = info;
            }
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
        self.focused.is_some()
    }
}
