//! 应用根视图与业务编排。
//!
//! `Cam4uApp` 只负责把相机注册表、采集会话、指标和 UI 视图粘合起来；
//! 具体的发现差量逻辑在 [`registry`]，录制/截图等动作在 `actions`，
//! 布局计算和主次切换动画在 `camera_layout`，画面与检测框绘制在
//! `camera_overlay`，识别标签的旋转/底色绘制在 `detection_label`，
//! 数字控制项的滑动条状态在 `control_sliders`，扫码事件 fanout / 重放 / 消费者
//! 生命周期在 `scan_pipeline`。这样根视图不会继续膨胀成上帝对象。

mod actions;
mod app_settings;
mod camera_layout;
mod camera_overlay;
mod camera_settings;
mod camera_tile;
mod control_sliders;
mod detection_label;
mod format_select;
mod notices;
mod registry;
pub mod scan_events;
mod scan_log;
mod scan_pipeline;
mod update;
mod view;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use gpui_fps::FpsMonitor;
use gpui_kit::{AnyWindowHandle, Context, Entity};

use self::actions::SnapshotReport;
use self::camera_tile::CameraTile;
use self::control_sliders::ControlSliders;
use self::notices::RecordingSavedTotals;
use self::registry::CameraRegistry;
use self::scan_log::scan_log_path;
use self::scan_pipeline::ScanPipeline;
use crate::capture::{CameraMailbox, CameraSnapshot, CaptureSession, list_cameras, reap};
use crate::domain::camera::{CameraId, CameraInfo, CameraStatus, StreamFormat};
use crate::domain::control::{ControlId, ControlValue};
use crate::domain::detection::{ScanFormat, ScanFormats};
use crate::domain::error::{CaptureError, CaptureResult, Issue, Severity};
use crate::domain::metrics::{MetricsHistory, MetricsPoint};
use crate::domain::recording::RecordingSummary;
use crate::platform::app_metrics;
use crate::settings::{load_settings, settings_path};
use crate::test_service::TestService;
use crate::ui::metrics::format_gpu;
use crate::util::{env_flag, format_bytes};
use rust_i18n::t;

/// 等待采集会话真正关闭的上限；超时后解除 `reaping` 锁定并提示用户。
const REAP_TIMEOUT: Duration = Duration::from_secs(5);

/// 预览/UI 刷新的最小间隔（约 60Hz），用于合并高频快照通知。
const SNAPSHOT_RENDER_INTERVAL: Duration = Duration::from_millis(16);

/// 预览纹理上传/创建失败后的首次重试间隔；与快照刷新节流保持同一量级。
const PREVIEW_RETRY_BASE_INTERVAL: Duration = Duration::from_millis(16);
/// 连续失败时的退避上限，避免后端持续不可用时以 60Hz 无限重试。
const PREVIEW_RETRY_MAX_INTERVAL: Duration = Duration::from_secs(1);

/// 相机采集邮箱的独立句柄。
///
/// 采集会话被移除（例如设备掉线或用户关闭相机）后，后台采集线程仍可能
/// 写入最后的错误/录像收尾结果。唤醒任务持有这个句柄，脏条目也随集合
/// 持有它，因此 UI 取走脏条目时不再依赖 `sessions` 或磁贴仍然存在。
///
/// `generation` 对应创建该会话时分配的单调递增代数；旧会话迟到的唤醒
/// 仍可交付 issues / 录像收尾结果，但不能把旧帧或旧状态写到新会话磁贴上。
#[derive(Clone)]
struct SnapshotMailbox {
    generation: u64,
    take: Arc<dyn Fn() -> CameraSnapshot + Send + Sync>,
}

impl SnapshotMailbox {
    fn new<M>(
        generation: u64,
        mailbox: Arc<M>,
        take: impl Fn(&M) -> CameraSnapshot + Send + Sync + 'static,
    ) -> Self
    where
        M: Send + Sync + 'static,
    {
        Self {
            generation,
            take: Arc::new(move || take(mailbox.as_ref())),
        }
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn take(&self) -> CameraSnapshot {
        (self.take)()
    }
}

/// 多个相机任务共享的脏相机集合与单槽唤醒通道。
///
/// 每个相机采集唤醒把 `(id, 代数, 邮箱句柄)` 记入集合（同一会话重复唤醒
/// 会合并，不同代数分别保留以免旧会话最后的 issues / 录像结果被新会话
/// 的唤醒覆盖），并尝试唤醒 UI 一次；UI 批量取走所有脏条目的最新快照并
/// 统一通知一次，即使相机会话或磁贴已经移除，也不丢失其中的诊断和录像
/// 收尾结果。旧代数条目不会覆盖新代数条目。
struct SnapshotWake {
    dirty: Mutex<BTreeMap<(CameraId, u64), SnapshotMailbox>>,
    wake: async_channel::Sender<()>,
}

impl SnapshotWake {
    fn new(wake: async_channel::Sender<()>) -> Self {
        Self {
            dirty: Mutex::new(BTreeMap::new()),
            wake,
        }
    }

    fn mark(&self, id: CameraId, mailbox: SnapshotMailbox) {
        {
            let mut dirty = self.dirty.lock().unwrap_or_else(|error| error.into_inner());
            // 同一代重复唤醒合并；不同代数以不同 key 并存，旧代不会覆盖新代。
            dirty.insert((id, mailbox.generation()), mailbox);
        }
        // 容量为 1：已有待处理唤醒时直接合并，UI 稍后会读取完整脏集合。
        let _ = self.wake.try_send(());
    }

    fn take_dirty(&self) -> Vec<(CameraId, SnapshotMailbox)> {
        let mut dirty = self.dirty.lock().unwrap_or_else(|error| error.into_inner());
        std::mem::take(&mut *dirty)
            .into_iter()
            .map(|((id, _generation), mailbox)| (id, mailbox))
            .collect()
    }
}

/// 预览上传失败后的延迟重试槽位。
///
/// 同一时刻只安排一个后台定时器，多个相机同时失败或反复渲染时不会叠加
/// 定时任务；连续失败按指数退避到 [`PREVIEW_RETRY_MAX_INTERVAL`]，成功或
/// 不再需要重试时由渲染路径重置退避计数。
#[derive(Default)]
struct PreviewRetry {
    scheduled: bool,
    consecutive_failures: u32,
}

impl PreviewRetry {
    fn claim(&mut self) -> Option<Duration> {
        if self.scheduled {
            return None;
        }
        self.scheduled = true;
        let exponent = self.consecutive_failures.min(6);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        Some(
            PREVIEW_RETRY_BASE_INTERVAL
                .saturating_mul(1u32 << exponent)
                .min(PREVIEW_RETRY_MAX_INTERVAL),
        )
    }

    fn complete(&mut self) {
        self.scheduled = false;
    }

    fn reset_backoff(&mut self) {
        self.consecutive_failures = 0;
    }

    #[cfg(test)]
    fn is_scheduled(&self) -> bool {
        self.scheduled
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SnapshotNotify {
    Now,
    Schedule(Duration),
}

fn snapshot_notify_action(last: Option<Instant>, now: Instant) -> SnapshotNotify {
    match last {
        None => SnapshotNotify::Now,
        Some(last) => {
            let elapsed = now.saturating_duration_since(last);
            if elapsed >= SNAPSHOT_RENDER_INTERVAL {
                SnapshotNotify::Now
            } else {
                SnapshotNotify::Schedule(SNAPSHOT_RENDER_INTERVAL - elapsed)
            }
        }
    }
}

pub struct Cam4uApp {
    pub(crate) cameras: Vec<CameraTile>,
    /// 会话必须由应用持有；Drop 时会等待采集线程退出并关闭设备。
    pub(crate) sessions: BTreeMap<CameraId, CaptureSession>,
    /// 已交给后台线程回收、但设备还没真正关闭的相机；值是本次回收会话的
    /// 邮箱身份，防止旧的完成/超时回调误清新一轮回收的锁。
    reaping: BTreeMap<CameraId, Arc<CameraMailbox>>,
    /// 用户手动选过的格式。相机打不开（常见原因是带宽不足）时，重试会优先
    /// 使用这里的组合，而不是重新按默认排名拉到最高分辨率。
    preferred_formats: BTreeMap<CameraId, StreamFormat>,
    /// 在相机仍处于 Connecting（`open_camera` 可能要逐个尝试多个格式）时
    /// 用户选了新格式。打开若最终失败，磁贴进入 Error 后要按这个标记重连一次。
    pending_retries: BTreeSet<CameraId>,
    /// 会话启动后需要把 `preferred_formats` 修正为实际打开的格式。
    ///
    /// 只在“会话已经真正出流且拿到能力”时执行一次；用户中途重新选格式会
    /// 移除标记，避免用旧格式覆盖用户的新选择。
    preference_fix_pending: BTreeSet<CameraId>,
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
    /// 扫码事件管线：单生产者 + 本地日志 / Webhook 两个消费者。
    scan: ScanPipeline,
    /// 日志写入失败只提示一次，避免持续刷通知。
    scan_log_error_reported: bool,
    /// 设置页「测试」启动的本机接收器；App 存活期间复用。
    test_service: Option<TestService>,
    /// 独立的应用设置窗口；关闭后句柄失效，下次打开会重新创建。
    app_settings_window: Option<AnyWindowHandle>,
    /// 设置窗口正在异步创建，避免连续点击并发打开多个窗口。
    app_settings_opening: bool,
    /// 主窗口句柄：用于设置窗口切换更新渠道后把主窗口带到前台。
    main_window_handle: Option<AnyWindowHandle>,
    /// UI 渲染帧计数；后台采样线程据此计算应用 FPS。
    pub(crate) frames: Arc<AtomicU64>,
    /// 整个应用的历史汇总曲线；最后一个点即当前值。
    pub(crate) summary_history: MetricsHistory,
    /// gpui-fps HUD；首次渲染时创建并复用。
    pub(crate) fps_monitor: Option<Entity<FpsMonitor>>,
    /// 侧栏宽度按最长设备名计算；设备集合或 DPI 变化时失效。
    pub(crate) sidebar_width: Option<f32>,
    /// 计算侧栏宽度时的缩放比例。
    pub(crate) sidebar_scale: Option<f32>,
    /// 每个相机每个数字控制项的滑动条状态。
    control_sliders: ControlSliders,
    /// 启动检查、下载进度、更新对话框状态。
    pub(crate) update: update::UpdateModel,
    /// 等待在渲染时交给 GPUI Kit 通知系统的后台错误。
    pub(crate) pending_notices: VecDeque<Issue>,
    /// 后台截图线程完成后的汇总结果；渲染时统一转成通知。
    pub(crate) pending_snapshot_reports: VecDeque<SnapshotReport>,
    /// 采集线程收尾完成的录像；渲染时转成带“打开文件夹”按钮的通知。
    pub(crate) pending_recording_reports: VecDeque<RecordingSummary>,
    /// 本次“停止录像”累计保存的数量/帧数/最后一个文件；跨渲染帧累计。
    pub(crate) recording_saved: RecordingSavedTotals,
    /// 截图写入进行中；用于禁用入口，避免重复点击产生多个 writer。
    pub(crate) snapshot_in_flight: bool,
    /// 上一次设备枚举是否失败；只在状态变化时提示，避免每 2 秒重复弹出。
    enumeration_failed: bool,
    /// 相机快照合并唤醒：后台相机任务标记脏相机，UI 单任务批量应用。
    snapshot_wake: Arc<SnapshotWake>,
    /// 各 CameraId 当前活跃会话的相机快照代数。
    session_generations: BTreeMap<CameraId, u64>,
    /// 单调递增的会话代数分配器；每次成功启动新会话都会获得新值。
    next_session_generation: u64,
    /// 上次因快照更新触发通知的时间；用于按显示刷新率节流。
    last_snapshot_notify: Option<Instant>,
    /// 是否已经安排了延迟通知任务，避免节流期间重复 spawn。
    snapshot_notify_scheduled: bool,
    /// 预览纹理上传失败后的延迟重试调度状态。
    preview_retry: PreviewRetry,
}

impl Cam4uApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = load_settings(&settings_path());
        let (scan, webhook_start_error) = ScanPipeline::new(
            scan_log_path(),
            &settings.webhook_url,
            settings.webhook_enabled,
            settings.include_scan_image,
        );
        let (snapshot_wake_tx, snapshot_wake_rx) = async_channel::bounded(1);
        let snapshot_wake = Arc::new(SnapshotWake::new(snapshot_wake_tx));
        let mut app = Self {
            cameras: Vec::new(),
            sessions: BTreeMap::new(),
            reaping: BTreeMap::new(),
            preferred_formats: BTreeMap::new(),
            pending_retries: BTreeSet::new(),
            preference_fix_pending: BTreeSet::new(),
            registry: CameraRegistry::new(),
            focused: None,
            layout_previous_focus: None,
            layout_animation: 0,
            settings: None,
            scan_formats: ScanFormats::default(),
            scan,
            scan_log_error_reported: false,
            test_service: None,
            app_settings_window: None,
            app_settings_opening: false,
            main_window_handle: None,
            frames: Arc::new(AtomicU64::new(0)),
            summary_history: MetricsHistory::new(),
            fps_monitor: None,
            sidebar_width: None,
            sidebar_scale: None,
            control_sliders: ControlSliders::default(),
            update: update::UpdateModel::new(settings.update_channel),
            pending_notices: VecDeque::new(),
            pending_snapshot_reports: VecDeque::new(),
            pending_recording_reports: VecDeque::new(),
            recording_saved: RecordingSavedTotals::default(),
            snapshot_in_flight: false,
            enumeration_failed: false,
            snapshot_wake,
            session_generations: BTreeMap::new(),
            next_session_generation: 0,
            last_snapshot_notify: None,
            snapshot_notify_scheduled: false,
            preview_retry: PreviewRetry::default(),
        };
        if let Some(error) = webhook_start_error {
            app.pending_notices.push_back(Issue::warning(
                t!("app_settings.webhook_start_failed"),
                error,
            ));
        }

        // 设备枚举只保留这一条路径：启动时立即扫描一次，之后每 2 秒检查热插拔。
        //
        // 枚举会打开/查询 V4L2、Media Foundation、AVFoundation 设备，不能放在
        // GPUI 主线程：设备多或驱动慢时，同步枚举会推迟窗口的首帧渲染。
        // 这里和 app_metrics 一样使用独立线程，结果通过容量 1 的通道交给 UI。
        let (scan_tx, scan_rx) = async_channel::bounded(1);
        let thread_tx = scan_tx.clone();
        let scan_thread = std::thread::Builder::new()
            .name("cam4u-scan".to_string())
            .spawn(move || {
                let mut panics = 0u64;
                loop {
                    // 后端枚举在异常驱动上可能 panic；不能让热插拔检测静默停止。
                    match std::panic::catch_unwind(list_cameras) {
                        Ok(result) => {
                            panics = 0;
                            match thread_tx.try_send(result) {
                                Ok(()) => {}
                                // UI 暂时忙：丢掉这一轮扫描，不阻塞后台线程。
                                Err(async_channel::TrySendError::Full(_)) => {}
                                Err(async_channel::TrySendError::Closed(_)) => break,
                            }
                        }
                        Err(payload) => {
                            panics += 1;
                            let message = crate::util::panic_message(payload.as_ref());
                            if panics <= 3 {
                                log::error!("camera scan panicked: {message}");
                            }
                            // 让 UI 也知道枚举已经坏掉，而不是只写日志；
                            // auto_refresh 只在状态变化时提示一次。
                            match thread_tx.try_send(Err(CaptureError::Enumerate(message))) {
                                Ok(()) | Err(async_channel::TrySendError::Full(_)) => {}
                                Err(async_channel::TrySendError::Closed(_)) => break,
                            }
                        }
                    }
                    std::thread::sleep(Duration::from_secs(2));
                }
            });
        match scan_thread {
            Ok(_) => {
                drop(scan_tx);
                cx.spawn(async move |this, cx| {
                    while let Ok(result) = scan_rx.recv().await {
                        if this
                            .update(cx, |app, cx| app.auto_refresh(result, cx))
                            .is_err()
                        {
                            break;
                        }
                    }
                    log::debug!("camera scan task stopped");
                })
                .detach();
            }
            Err(error) => {
                log::error!("camera scan: failed to spawn background thread: {error}");
                app.pending_notices.push_back(
                    Issue::warning(t!("app.scan_start_failed"), error.to_string())
                        .with_hint(t!("app.scan_start_hint")),
                );
            }
        }

        // 后台线程每秒采样一次 CPU / 内存；UI 只负责应用结果，避免在
        // GPUI 主线程读取 /proc、遍历进程树或刷新 sysinfo。
        let (metrics_tx, metrics_rx) = async_channel::bounded(1);
        match app_metrics::spawn(metrics_tx, Arc::clone(&app.frames)) {
            Ok(()) => {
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
            }
            Err(error) => {
                log::error!("app metrics: failed to spawn background sampler: {error}");
                app.pending_notices.push_back(
                    Issue::warning(t!("app.metrics_start_failed"), error.to_string())
                        .with_hint(t!("app.metrics_start_hint")),
                );
            }
        }

        // 所有相机的快照唤醒合并到这一条 UI 任务：每次批量取走脏相机的最新快照，
        // 统一应用并最多触发一次通知/渲染。
        cx.spawn(async move |this, cx| {
            while snapshot_wake_rx.recv().await.is_ok() {
                if this
                    .update(cx, |app, cx| app.drain_camera_snapshots(cx))
                    .is_err()
                {
                    break;
                }
            }
            log::debug!("camera snapshot task stopped");
        })
        .detach();

        // 启动后延迟检查更新；debug 构建默认跳过，避免开发时覆盖本地二进制。
        app.start_update_check(false, cx);

        app
    }

    fn allocate_session_generation(&mut self) -> u64 {
        self.next_session_generation = self.next_session_generation.wrapping_add(1).max(1);
        self.next_session_generation
    }

    fn start_camera(&mut self, info: CameraInfo, cx: &mut Context<Self>) {
        if self.reaping.contains_key(&info.id) {
            log::debug!(
                "camera {}: start skipped; previous session is still being reaped",
                info.id
            );
            return;
        }

        // 重试/重新启用可能并发触发；已有会话或磁贴时不要覆盖，
        // 否则会在这个线程上 Drop 旧会话并等待采集线程退出。
        if self.sessions.contains_key(&info.id) || self.tile(&info.id).is_some() {
            log::debug!(
                "camera {}: start skipped; session or tile already exists",
                info.id
            );
            return;
        }

        match CaptureSession::start_with_format(
            info.clone(),
            self.scan_formats,
            self.preferred_formats.get(&info.id).copied(),
        ) {
            Ok((session, wake_rx)) => {
                let metrics = session.metrics().clone();
                let id = info.id.clone();
                if self.preferred_formats.contains_key(&id) {
                    // 启动时先不做修正；等会话真正出流并发布能力后再对齐一次。
                    self.preference_fix_pending.insert(id.clone());
                }
                let generation = self.allocate_session_generation();
                self.session_generations.insert(id.clone(), generation);
                let snapshot_mailbox =
                    SnapshotMailbox::new(generation, Arc::clone(session.mailbox()), |mailbox| {
                        mailbox.take()
                    });
                self.sessions.insert(id.clone(), session);
                self.cameras.push(CameraTile::new(info, Some(metrics)));

                // 每个相机一个轻量任务：持有邮箱句柄，只标记脏相机并合并唤醒 UI；
                // 真正读取邮箱、应用快照与观察扫码事件由 UI 单任务统一批量完成。
                // 通道在会话 Drop、采集线程退出后自动关闭，任务随之结束。
                let snapshot_wake = Arc::clone(&self.snapshot_wake);
                cx.spawn(async move |_this, _cx| {
                    while wake_rx.recv().await.is_ok() {
                        snapshot_wake.mark(id.clone(), snapshot_mailbox.clone());
                    }
                })
                .detach();
            }
            Err(error) => {
                let issue = error.issue();
                issue.log();
                // 失败会话没有可接收快照的活跃代数，确保旧代数不会被误用。
                self.session_generations.remove(&info.id);
                // 致命错误只显示在磁贴内，避免和通知面板重复展示同一条错误。
                self.cameras.push(CameraTile::failed(info, issue));
            }
        }
        // 新相机可能作为焦点布局的次要画面加入。
        self.sync_thumbnail_modes();
    }

    /// 批量取走当前所有脏相机的最新快照并统一应用。
    ///
    /// 每个脏条目自带邮箱句柄：即使对应的会话/磁贴已被移除，也会先取出
    /// 快照并消费其中的 issues 和录像收尾结果，避免后台最后的通知丢失。
    /// 所有条目的结果合并成一次渲染通知请求（仍按约 60Hz 节流）。
    fn drain_camera_snapshots(&mut self, cx: &mut Context<Self>) {
        let dirty = self.snapshot_wake.take_dirty();
        if dirty.is_empty() {
            return;
        }
        let needs_render = self.drain_snapshot_batch(dirty, |app, id, snapshot| {
            app.apply_snapshot(id, snapshot, cx)
        });
        if needs_render {
            self.request_snapshot_render(cx);
        }
    }

    /// 消费一批脏快照：任何代数都先交付 issues / 录像收尾结果，只有代数与
    /// 当前活跃会话一致且磁贴仍存在的快照才交给 `apply` 更新磁贴。
    ///
    /// 返回值表示本批是否产生了需要重新渲染的状态变化；抽成不依赖 GPUI
    /// `Context` 的辅助函数，便于测试完整走一遍生产 drain 路径。
    fn drain_snapshot_batch<F>(
        &mut self,
        dirty: Vec<(CameraId, SnapshotMailbox)>,
        mut apply: F,
    ) -> bool
    where
        F: FnMut(&mut Self, &CameraId, CameraSnapshot) -> bool,
    {
        let mut needs_render = false;
        for (id, mailbox) in dirty {
            let mut snapshot = mailbox.take();
            needs_render |= self.apply_snapshot_pending(&mut snapshot);
            let active_generation = self.session_generations.get(&id).copied();
            if active_generation == Some(mailbox.generation()) && self.tile_index(&id).is_some() {
                needs_render |= apply(self, &id, snapshot);
            }
        }
        needs_render
    }

    /// 预览纹理上传/创建失败后安排一次延迟重渲染，保证没有新快照到达时也能
    /// 重试暂存字节或源帧；同一槽位已占用时合并，连续失败逐步退避。
    pub(crate) fn schedule_preview_retry(&mut self, cx: &mut Context<Self>) {
        let Some(delay) = self.preview_retry.claim() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |app, cx| {
                app.preview_retry.complete();
                cx.notify();
            });
        })
        .detach();
    }

    /// 先消费快照里的诊断与录像收尾结果；与磁贴是否存在无关。
    fn apply_snapshot_pending(&mut self, snapshot: &mut CameraSnapshot) -> bool {
        let mut needs_render = false;
        // 采集线程已经记录过这些日志，这里只负责交给 UI。
        for issue in std::mem::take(&mut snapshot.issues) {
            self.show_issue(issue);
            needs_render = true;
        }
        if !snapshot.recording_reports.is_empty() {
            self.pending_recording_reports
                .extend(std::mem::take(&mut snapshot.recording_reports));
            // 磁贴可能刚好被移除；仍要触发一次渲染来展示已经保存的录像。
            needs_render = true;
        }
        needs_render
    }

    /// 按约 60Hz 节流快照驱动的渲染通知；节流期间安排一次延迟通知，
    /// 保证最后一帧状态与通知不会丢失。
    fn request_snapshot_render(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        match snapshot_notify_action(self.last_snapshot_notify, now) {
            SnapshotNotify::Now => {
                self.last_snapshot_notify = Some(now);
                cx.notify();
            }
            SnapshotNotify::Schedule(delay) => {
                if self.snapshot_notify_scheduled {
                    return;
                }
                self.snapshot_notify_scheduled = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    let _ = this.update(cx, |app, cx| {
                        app.snapshot_notify_scheduled = false;
                        app.last_snapshot_notify = Some(Instant::now());
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    /// 把快照应用到仍存在的磁贴并观察扫码事件；issues/录像收尾结果已由
    /// [`Self::apply_snapshot_pending`] 在磁贴存在性检查之前消费。
    fn apply_snapshot(
        &mut self,
        id: &CameraId,
        snapshot: CameraSnapshot,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.tile_index(id) else {
            return false;
        };

        // 预览采集的识别结果由 ScanPipeline 内单一生产者跟踪（含黄框 ROI），
        // 再把本帧新事件分发给本地日志与 Webhook 两个消费者。
        // 只有携带新帧的快照才代表一次新的画面观察：错误/提示唤醒时 `frame` 为
        // `None`，但邮箱仍保留上一次 `detections`，重放会让已过期目标重复上报。
        if observes_snapshot(&snapshot, self.scan.observing()) {
            let camera_name = self.cameras[index].info.short_name().to_string();
            let outcome = self.scan.observe_snapshot(
                id,
                &camera_name,
                &snapshot.detections,
                snapshot.frame.as_ref(),
                Instant::now(),
                Local::now(),
            );
            if let Some(result) = outcome.log {
                match result {
                    // 每次连续失败只提示一次；一次成功写入说明目录/磁盘已恢复，
                    // 之后再次失败会重新提示。退避在 ScanLog 内完成，避免每帧
                    // 重复 syscall / 重复通知。
                    Ok(written) => {
                        if written > 0 {
                            self.scan_log_error_reported = false;
                        }
                    }
                    Err(error) => {
                        if self.scan_log_error_reported {
                            log::debug!("scan log write failed: {error}");
                        } else {
                            log::warn!("scan log write failed: {error}");
                            self.scan_log_error_reported = true;
                            let path = self.scan.log_path().display().to_string();
                            self.report_issue(
                                Issue::warning(
                                    t!("scan.log_write_failed"),
                                    t!("scan.log_write_failed_detail", path = path, error = error),
                                )
                                .with_hint(t!("scan.log_write_failed_hint")),
                            );
                        }
                    }
                }
            }
        }

        let applied = self.cameras[index].apply(snapshot);
        if let Some(issue) = applied.issue {
            self.report_issue(issue);
        }

        // 用户在相机还在打开（Connecting）时选了格式，但打开最终失败：
        // 现在拿到 Error 状态，按新格式重连一次。若打开成功则丢弃标记，
        // 排队的 SetFormat 命令会正常切换；仍在 Connecting 时保留标记，
        // 因为打开失败会先发布 capabilities、再发布 Error 两次独立的唤醒。
        if let Some(status) = self.tile(id).map(|tile| tile.status().clone())
            && actions::consume_pending_retry(&status, &mut self.pending_retries, id)
        {
            self.retry_camera(id, cx);
            return true;
        }

        // 会话真正出流并拿到能力后，用实际打开的格式修正用户偏好，避免下次
        // 重试还先尝试一个已经失败的组合（例如带宽不足后的回退格式）。
        // `preference_fix_pending` 保证只执行一次；用户中途选格式会移除它。
        let current = self
            .tile(id)
            .filter(|tile| tile.status().is_live())
            .and_then(CameraTile::capabilities)
            .map(|capabilities| capabilities.current);
        if let Some(current) = current
            && self.preference_fix_pending.remove(id)
            && self.preferred_formats.contains_key(id)
        {
            self.preferred_formats.insert(id.clone(), current);
        }

        // 控制项只在 capabilities 真正更新时同步；逐帧比较会白跑一遍滑动条扫描。
        if applied.capabilities_changed {
            let capabilities = self.tile(id).and_then(CameraTile::capabilities).cloned();
            self.control_sliders.sync(id, capabilities.as_deref(), cx);
        }
        true
    }

    pub(crate) fn tile(&self, device: &CameraId) -> Option<&CameraTile> {
        self.cameras.iter().find(|tile| &tile.info.id == device)
    }

    fn tile_index(&self, device: &CameraId) -> Option<usize> {
        self.cameras.iter().position(|tile| &tile.info.id == device)
    }

    fn tile_mut(&mut self, device: &CameraId) -> Option<&mut CameraTile> {
        self.cameras.iter_mut().find(|tile| &tile.info.id == device)
    }

    /// 整个应用最近一次采样值。
    pub(crate) fn summary(&self) -> MetricsPoint {
        self.summary_history.current()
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
                    .then_some((total_gpu as f64 * weight / total_weight) as f32)
            });
            tile.sample_metrics(share);
        }

        self.summary_history.push(summary);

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

    /// 完成一次后台会话回收；只有匹配当前回收令牌的回调才生效，
    /// 旧会话的延迟完成/超时回调不会影响新一轮回收。
    fn finish_reap(
        &mut self,
        device: &CameraId,
        mailbox: &Arc<CameraMailbox>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !take_reap_token(&mut self.reaping, device, mailbox) {
            return false;
        }
        // 回收期间可能错过了 enable / 热插拔变化；完成后再对齐一次。
        self.sync_sessions(cx);
        self.sort_cameras();
        cx.notify();
        true
    }

    /// 移除相机，并把会话交给后台回收。
    fn remove_camera(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        // 录像由采集线程持有，移除会话会触发 ffmpeg 收尾；这里明确告知用户，
        // 而不是让录像在后台静默结束。
        let recording_camera = self
            .tile(device)
            .filter(|tile| tile.is_recording())
            .map(|tile| tile.info.short_name().to_string());
        if let Some(camera) = recording_camera {
            self.report_issue(
                Issue::warning(
                    t!("app.recording_stopped_removed", camera = camera),
                    t!("app.recording_stopped_removed_detail"),
                )
                .with_hint(t!("app.recording_stopped_removed_hint")),
            );
        }

        // 会话的 join 可能等待驱动返回，交给后台 reaper，避免冻结 UI。
        if let Some(session) = self.sessions.remove(device) {
            let token = Arc::clone(session.mailbox());
            let reaped = reap(session);
            self.reaping.insert(device.clone(), Arc::clone(&token));
            let id = device.clone();
            let done_token = Arc::clone(&token);
            cx.spawn(async move |this, cx| {
                let _ = reaped.recv().await;
                let _ = this.update(cx, |app, cx| {
                    app.finish_reap(&id, &done_token, cx);
                });
            })
            .detach();
            // 驱动/设备关闭卡住时，不能让 `reaping` 永久锁死重试入口：
            // 超时解除锁定并明确提示，稍后的 reaper 完成回调会自动成为 no-op。
            let timeout_id = device.clone();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(REAP_TIMEOUT).await;
                let _ = this.update(cx, |app, cx| {
                    if app.finish_reap(&timeout_id, &token, cx) {
                        log::warn!("camera {timeout_id}: session reaper timed out");
                        app.report_issue(
                            Issue::warning(
                                t!("app.reap_timeout", camera = timeout_id.to_string()),
                                t!("app.reap_timeout_detail", seconds = REAP_TIMEOUT.as_secs()),
                            )
                            .with_hint(t!("app.reap_timeout_hint")),
                        );
                    }
                });
            })
            .detach();
        }

        self.control_sliders.remove_camera(device);
        self.pending_retries.remove(device);
        self.preference_fix_pending.remove(device);
        self.session_generations.remove(device);
        self.scan.remove_camera(device);

        if let Some(index) = self.tile_index(device) {
            self.cameras.remove(index);
        }

        if self.focused.as_ref() == Some(device) {
            self.set_focused(None, cx);
        }
        if self.settings.as_ref() == Some(device) {
            self.settings = None;
        }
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
        self.sync_thumbnail_modes();
        cx.notify();
    }

    /// 把“当前哪些相机是次要缩略画面”同步给磁贴。
    ///
    /// 缩略图只在焦点布局下生成；回到网格时恢复按网格显示尺寸上传。
    fn sync_thumbnail_modes(&mut self) {
        let focused = self.focused.clone();
        for tile in &mut self.cameras {
            let secondary = focused.as_ref().is_some_and(|id| id != &tile.info.id);
            tile.set_thumbnail_mode(secondary);
        }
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
            self.remove_camera(&id, cx);
        }

        let to_start: Vec<CameraInfo> = self
            .registry
            .discovered()
            .values()
            .filter(|info| {
                self.registry.is_enabled(&info.id)
                    && !self.sessions.contains_key(&info.id)
                    && self.tile(&info.id).is_none()
                    && !self.reaping.contains_key(&info.id)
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

    /// 点击预览区空白处：优先关闭右侧设置面板；面板未打开时从聚焦视图回到网格。
    pub(crate) fn handle_preview_blank_click(&mut self, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
        } else {
            self.show_grid(cx);
        }
    }

    pub(crate) fn open_settings(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        // 打开设置面板时同时把该相机提升为主画面，复用单击预览的聚焦逻辑；
        // 面板关闭后仍保持这个主次布局，直到用户点击主画面或预览空白处回到网格。
        self.set_focused(Some(device.clone()), cx);
        self.settings = Some(device.clone());
        cx.notify();
    }

    pub(crate) fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
        }
    }

    /// 再次点击同一台相机的设置按钮时收起面板；其他相机则切换过去。
    pub(crate) fn toggle_settings(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        if self.settings.as_ref() == Some(device) {
            self.close_settings(cx);
        } else {
            self.open_settings(device, cx);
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

        let failures: Vec<_> = self
            .sessions
            .iter()
            .filter(|(id, _)| {
                // 线程已退出（Error 磁贴）的会话无法接收命令；重试会用新的
                // scan_formats 重建会话，不必在这里按错误提示一次。
                self.tile(id).is_none_or(|tile| !tile.status().is_error())
            })
            .filter_map(|(_, session)| session.set_scan_formats(formats).err())
            .map(|error| error.issue())
            .collect();
        if !failures.is_empty() {
            // 采集线程已经退出时会返回错误；相机的“重试”会以新设置重建会话。
            // 聚合成一条，避免每次切换码制为每台失效相机各弹一条通知。
            let detail = failures
                .iter()
                .map(Issue::log_text)
                .collect::<Vec<_>>()
                .join("; ");
            let issue = Issue::warning(t!("app.scan_sync_failed", count = failures.len()), detail)
                .with_hint(t!("app.scan_sync_hint"));
            self.report_issue_at(issue, Severity::Warning);
        }
        cx.notify();
    }

    /// 开关扫码日志。
    ///
    /// 打开时只登记日志消费者的重放集合，让当前画面仍可见的已解码目标在下次
    /// 快照写入日志；关闭时释放句柄并丢弃日志 pending，不影响 Webhook；两个
    /// 消费者都关闭时才清空共享生产者状态。
    pub(crate) fn set_scan_logging(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.scan.logging() == enabled {
            return;
        }
        let cameras = self.active_camera_ids();
        if enabled {
            self.scan_log_error_reported = false;
        }
        self.scan.set_logging(enabled, &cameras, Local::now());
        if enabled {
            log::info!("scan log enabled: {}", self.scan.log_path().display());
        }
        cx.notify();
    }

    pub(crate) fn set_camera_format(
        &mut self,
        device: &CameraId,
        format: StreamFormat,
        cx: &mut Context<Self>,
    ) {
        // 记录用户意图：即使当前相机已经打不开，也会在下一次启动时优先用它。
        // 设备已从注册表移除时不记录，避免失效的磁贴回调留下孤儿条目。
        if self.registry.contains(device) || self.tile(device).is_some() {
            self.preferred_formats.insert(device.clone(), format);
        }
        // 用户刚做的选择是权威的：不要再被“启动时修正偏好”覆盖。
        self.preference_fix_pending.remove(device);

        // 相机状态决定“选格式”应该怎样生效：
        // - Error：采集线程已退出，直接按新格式重建会话并重连；
        // - Connecting：可能还在逐个尝试格式，先记下标记，等真正失败时再重连；
        // - Streaming：把切换命令交给采集线程即可。
        match self.tile(device).map(|tile| tile.status().clone()) {
            Some(CameraStatus::Error(_)) => {
                self.retry_camera(device, cx);
                cx.notify();
                return;
            }
            Some(CameraStatus::Connecting) => {
                self.pending_retries.insert(device.clone());
            }
            Some(CameraStatus::Streaming) | None => {}
        }

        if let Some(session) = self.sessions.get(device)
            && let Err(error) = session.set_format(format)
        {
            self.report_issue(error.issue());
            self.retry_camera(device, cx);
            cx.notify();
            return;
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
            self.report_issue_at(error.issue(), Severity::Warning);
        }
        cx.notify();
    }

    pub(crate) fn reset_camera_controls(&mut self, device: &CameraId, cx: &mut Context<Self>) {
        if let Some(session) = self.sessions.get(device)
            && let Err(error) = session.reset_controls()
        {
            self.report_issue_at(error.issue(), Severity::Warning);
        }
        cx.notify();
    }

    pub(crate) fn settings_tile(&self) -> Option<&CameraTile> {
        self.settings.as_ref().and_then(|device| self.tile(device))
    }

    /// 定时热插拔检查：设备集合或设备元信息变化时重建。
    ///
    /// 自动扫描不会移除仍在出流的相机，避免一次枚举抖动导致预览被中断；
    /// 相机真正掉线后采集线程会进入 Error，下一轮扫描再清理。
    fn auto_refresh(&mut self, result: CaptureResult<Vec<CameraInfo>>, cx: &mut Context<Self>) {
        let infos = match result {
            Ok(infos) => {
                self.enumeration_failed = false;
                infos
            }
            Err(error) => {
                let issue = error.issue();
                // 扫描每 2 秒一次；只在“正常 → 失败”时提示一次，后续降为 debug，
                // 避免重复弹窗和周期性 warning 刷日志。
                if self.enumeration_failed {
                    log::debug!("{}; keeping current state", issue.log_text());
                } else {
                    self.enumeration_failed = true;
                    self.report_issue_at(issue, Severity::Warning);
                    cx.notify();
                }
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
            self.apply_scan(infos, cx);
        }
    }

    fn apply_scan(&mut self, infos: Vec<CameraInfo>, cx: &mut Context<Self>) {
        // 仍在出流的相机不会因为一次枚举抖动被移除；真正掉线后采集线程会进入
        // Error，下一轮扫描再清理。
        let live: BTreeSet<CameraId> = self
            .cameras
            .iter()
            .filter(|tile| tile.status().is_live())
            .map(|tile| tile.info.id.clone())
            .collect();

        let diff = self.registry.apply_scan(infos, |id| live.contains(id));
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
            self.remove_camera(id, cx);
        }

        // 设备名称/位置等元信息变化时同步到已存在的磁贴，避免选择器与画面信息不一致。
        for id in &diff.updated {
            let Some(info) = self.registry.discovered().get(id).cloned() else {
                continue;
            };
            if let Some(tile) = self.tile_mut(id) {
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

    fn active_camera_ids(&self) -> BTreeSet<CameraId> {
        self.cameras
            .iter()
            .map(|tile| tile.info.id.clone())
            .collect()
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
}

/// 只有扫码链路开启且快照真的带来了新帧时才观测检测结果。
fn observes_snapshot(snapshot: &CameraSnapshot, observing: bool) -> bool {
    observing && snapshot.frame.is_some()
}

/// 仅当设备当前登记的回收令牌与回调携带的令牌一致时才消费它。
fn take_reap_token(
    reaping: &mut BTreeMap<CameraId, Arc<CameraMailbox>>,
    device: &CameraId,
    mailbox: &Arc<CameraMailbox>,
) -> bool {
    let matches = reaping
        .get(device)
        .is_some_and(|current| Arc::ptr_eq(current, mailbox));
    if matches {
        reaping.remove(device);
    }
    matches
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::frame::Frame;
    use crate::domain::recording::RecordingState;

    fn snapshot_mailbox_with(generation: u64, snapshot: CameraSnapshot) -> SnapshotMailbox {
        let slot = Arc::new(Mutex::new(Some(snapshot)));
        SnapshotMailbox::new(generation, slot, |slot| {
            slot.lock()
                .unwrap()
                .take()
                .expect("snapshot mailbox drained once")
        })
    }

    fn empty_snapshot() -> CameraSnapshot {
        CameraSnapshot {
            status: CameraStatus::Connecting,
            frame: None,
            detections: crate::domain::detection::empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            issues: Vec::new(),
            recording_reports: Vec::new(),
        }
    }

    fn test_app() -> Cam4uApp {
        let (scan, webhook_error) = ScanPipeline::new(
            std::env::temp_dir().join(format!("cam4u-app-test-{}.log", std::process::id())),
            "",
            false,
            false,
        );
        assert!(webhook_error.is_none());
        let (wake_tx, _wake_rx) = async_channel::bounded(1);
        Cam4uApp {
            cameras: Vec::new(),
            sessions: BTreeMap::new(),
            reaping: BTreeMap::new(),
            preferred_formats: BTreeMap::new(),
            pending_retries: BTreeSet::new(),
            preference_fix_pending: BTreeSet::new(),
            registry: CameraRegistry::new(),
            focused: None,
            layout_previous_focus: None,
            layout_animation: 0,
            settings: None,
            scan_formats: ScanFormats::default(),
            scan,
            scan_log_error_reported: false,
            test_service: None,
            app_settings_window: None,
            app_settings_opening: false,
            main_window_handle: None,
            frames: Arc::new(AtomicU64::new(0)),
            summary_history: MetricsHistory::new(),
            fps_monitor: None,
            sidebar_width: None,
            sidebar_scale: None,
            control_sliders: ControlSliders::default(),
            update: update::UpdateModel::new(None),
            pending_notices: VecDeque::new(),
            pending_snapshot_reports: VecDeque::new(),
            pending_recording_reports: VecDeque::new(),
            recording_saved: RecordingSavedTotals::default(),
            snapshot_in_flight: false,
            enumeration_failed: false,
            snapshot_wake: Arc::new(SnapshotWake::new(wake_tx)),
            session_generations: BTreeMap::new(),
            next_session_generation: 0,
            last_snapshot_notify: None,
            snapshot_notify_scheduled: false,
            preview_retry: PreviewRetry::default(),
        }
    }

    #[test]
    fn snapshot_wake_coalesces_duplicate_cameras_and_drains_all_dirty_ids() {
        let (tx, rx) = async_channel::bounded(1);
        let wake = SnapshotWake::new(tx);
        let first = CameraId::from("cam0");
        let second = CameraId::from("cam1");

        wake.mark(first.clone(), snapshot_mailbox_with(1, empty_snapshot()));
        wake.mark(first.clone(), snapshot_mailbox_with(1, empty_snapshot()));
        wake.mark(second.clone(), snapshot_mailbox_with(1, empty_snapshot()));

        // 容量 1 的唤醒通道只保留一个待处理信号，但脏映射保留所有相机。
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        let drained = wake.take_dirty();
        assert_eq!(
            drained.iter().map(|(id, _)| id).collect::<Vec<_>>(),
            vec![&first, &second]
        );
        assert!(wake.take_dirty().is_empty());

        // 清空后可以再次唤醒。
        wake.mark(first, snapshot_mailbox_with(1, empty_snapshot()));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn snapshot_wake_keeps_old_generation_pending_without_overwriting_newer() {
        let (tx, _rx) = async_channel::bounded(1);
        let wake = SnapshotWake::new(tx);
        let id = CameraId::from("cam0");

        let mut newer = empty_snapshot();
        newer.status = CameraStatus::Streaming;
        let mut older = empty_snapshot();
        older.status = CameraStatus::Error(Issue::error("old session", "stopped"));

        // 新会话先唤醒，随后旧会话迟到唤醒：两者都保留，以便消费旧会话的
        // issues / 录像结果，但旧代数不能覆盖新代数的脏条目。
        wake.mark(id.clone(), snapshot_mailbox_with(2, newer));
        wake.mark(id.clone(), snapshot_mailbox_with(1, older));

        let drained = wake.take_dirty();
        assert_eq!(drained.len(), 2);
        let snapshots: BTreeMap<u64, CameraStatus> = drained
            .into_iter()
            .map(|(drained_id, mailbox)| {
                assert_eq!(drained_id, id);
                (mailbox.generation(), mailbox.take().status)
            })
            .collect();
        assert_eq!(
            snapshots.get(&1),
            Some(&CameraStatus::Error(Issue::error("old session", "stopped")))
        );
        assert_eq!(snapshots.get(&2), Some(&CameraStatus::Streaming));
    }

    #[test]
    fn removed_camera_still_delivers_pending_issues_and_recording_reports() {
        let mut app = test_app();
        let id = CameraId::from("cam0");
        let mut snapshot = empty_snapshot();
        snapshot.issues.push(Issue::warning(
            "camera removed while reporting",
            "late issue detail",
        ));
        snapshot.recording_reports.push(RecordingSummary {
            path: std::env::temp_dir().join("cam4u-late-recording.mkv"),
            frames: 42,
            dropped: 0,
            duration: Duration::from_secs(2),
            bytes: 4096,
        });

        // 只有唤醒任务/脏条目持有邮箱：会话与磁贴都已移除。
        app.snapshot_wake
            .mark(id.clone(), snapshot_mailbox_with(7, snapshot));
        assert!(app.sessions.is_empty());
        assert!(app.tile(&id).is_none());

        let dirty = app.snapshot_wake.take_dirty();
        assert_eq!(dirty.len(), 1);
        let needs_render = app.drain_snapshot_batch(dirty, |_, _, _| {
            panic!("missing tile must not receive a snapshot")
        });
        assert!(needs_render);
        assert_eq!(app.pending_notices.len(), 1);
        assert_eq!(app.pending_recording_reports.len(), 1);
        assert_eq!(app.pending_recording_reports[0].frames, 42);
    }

    #[test]
    fn stale_generation_delivers_pending_but_never_applies_to_a_new_tile() {
        let mut app = test_app();
        let id = CameraId::from("cam0");
        let info = CameraInfo::new(id.clone(), 0, "Test", "description", "", "index:0");
        app.cameras.push(CameraTile::new(info, None));
        app.session_generations.insert(id.clone(), 2);

        let mut stale = empty_snapshot();
        stale.status = CameraStatus::Error(Issue::error("old session", "stale"));
        stale.frame = Some(Frame::from_bgra(2, 2, vec![1u8; 2 * 2 * 4], 30.0));
        stale
            .issues
            .push(Issue::warning("stale session issue", "must still be shown"));
        stale.recording_reports.push(RecordingSummary {
            path: std::env::temp_dir().join("cam4u-stale-recording.mkv"),
            frames: 9,
            dropped: 0,
            duration: Duration::from_secs(1),
            bytes: 1024,
        });

        // 旧会话迟到唤醒：当前磁贴已属于新会话代数。
        app.snapshot_wake
            .mark(id.clone(), snapshot_mailbox_with(1, stale));
        let dirty = app.snapshot_wake.take_dirty();
        let needs_render = app.drain_snapshot_batch(dirty, |app, id, snapshot| {
            let index = app.tile_index(id).expect("active tile exists");
            app.cameras[index].apply(snapshot);
            true
        });
        assert!(
            needs_render,
            "pending issues and reports still need a render"
        );
        assert_eq!(app.pending_notices.len(), 1);
        assert_eq!(app.pending_recording_reports.len(), 1);
        assert_eq!(app.pending_recording_reports[0].frames, 9);
        let tile = app.tile(&id).expect("new session tile");
        assert_eq!(tile.status(), &CameraStatus::Connecting);
        assert!(!tile.has_image(), "old frame must not be applied");

        // 新会话代数的快照正常应用到磁贴。
        let mut fresh = empty_snapshot();
        fresh.status = CameraStatus::Streaming;
        fresh.frame = Some(Frame::from_bgra(3, 2, vec![2u8; 3 * 2 * 4], 30.0));
        app.snapshot_wake
            .mark(id.clone(), snapshot_mailbox_with(2, fresh));
        let dirty = app.snapshot_wake.take_dirty();
        let needs_render = app.drain_snapshot_batch(dirty, |app, id, snapshot| {
            let index = app.tile_index(id).expect("active tile exists");
            app.cameras[index].apply(snapshot);
            true
        });
        assert!(needs_render);
        let tile = app.tile(&id).expect("new session tile");
        assert_eq!(tile.status(), &CameraStatus::Streaming);
        let frame = tile.latest_frame().expect("new frame applied");
        assert_eq!((frame.width, frame.height), (3, 2));
    }

    #[test]
    fn preview_retry_coalesces_and_backs_off_to_the_cap() {
        let mut retry = PreviewRetry::default();
        let delays: Vec<Duration> = (0..8)
            .map(|index| {
                let delay = retry.claim().expect("slot is free");
                assert!(retry.is_scheduled());
                assert_eq!(retry.claim(), None, "a pending timer must coalesce retries");
                retry.complete();
                if index == 0 {
                    assert_eq!(delay, PREVIEW_RETRY_BASE_INTERVAL);
                }
                delay
            })
            .collect();
        assert_eq!(
            delays,
            [
                Duration::from_millis(16),
                Duration::from_millis(32),
                Duration::from_millis(64),
                Duration::from_millis(128),
                Duration::from_millis(256),
                Duration::from_millis(512),
                PREVIEW_RETRY_MAX_INTERVAL,
                PREVIEW_RETRY_MAX_INTERVAL,
            ]
        );

        retry.reset_backoff();
        assert_eq!(
            retry.claim(),
            Some(PREVIEW_RETRY_BASE_INTERVAL),
            "recovery resets the retry delay"
        );
    }

    #[test]
    fn snapshot_notify_is_throttled_to_display_interval() {
        let base = Instant::now();
        assert_eq!(snapshot_notify_action(None, base), SnapshotNotify::Now);
        assert_eq!(
            snapshot_notify_action(Some(base), base + Duration::from_millis(4)),
            SnapshotNotify::Schedule(Duration::from_millis(12))
        );
        assert_eq!(
            snapshot_notify_action(Some(base), base + SNAPSHOT_RENDER_INTERVAL),
            SnapshotNotify::Now
        );
        assert_eq!(
            snapshot_notify_action(Some(base), base + Duration::from_millis(100)),
            SnapshotNotify::Now
        );
    }

    #[test]
    fn stale_detections_without_a_new_frame_are_not_observed() {
        let with_frame = {
            let mut snapshot = empty_snapshot();
            snapshot.frame = Some(Frame::from_bgra(1, 1, vec![0; 4], 30.0));
            snapshot
        };
        assert!(!observes_snapshot(&empty_snapshot(), true));
        assert!(observes_snapshot(&with_frame, true));
        assert!(!observes_snapshot(&with_frame, false));
    }

    #[test]
    fn stale_reap_callbacks_do_not_clear_a_newer_reap() {
        let id = CameraId::from("cam0");
        let first = Arc::new(CameraMailbox::new());
        let second = Arc::new(CameraMailbox::new());
        let mut reaping = BTreeMap::from([(id.clone(), Arc::clone(&second))]);

        assert!(!take_reap_token(&mut reaping, &id, &first));
        assert_eq!(reaping.len(), 1, "old callback must keep the newer lock");
        assert!(take_reap_token(&mut reaping, &id, &second));
        assert!(reaping.is_empty());
        assert!(!take_reap_token(&mut reaping, &id, &second));
    }
}
