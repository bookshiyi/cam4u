//! 单个相机磁贴：状态、工具条、布局外壳与动态预览纹理生命周期。
//!
//! 预览使用持久的 gpui-fast `DynamicTexture`，按显示尺寸/DPI 用快速缩放降采样上传；
//! 画面和检测框的绘制在 [`super::camera_overlay`]。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::tag::Tag;
use gpui_kit::{
    AnyElement, Bounds, ClickEvent, Context, DevicePixels, Div, DynamicTexture, SharedString, Size,
    Window, div, point, prelude::*, px, size,
};

use super::Cam4uApp;
use super::format_select::{FormatField, FormatOptions, dropdown, options_for};
use crate::capture::CameraSnapshot;
use crate::domain::camera::{CameraCapabilities, CameraId, CameraInfo, CameraStatus};
use crate::domain::detection::{Detection, empty_detections};
use crate::domain::error::Issue;
use crate::domain::frame::Frame;
use crate::domain::metrics::{MetricsHistory, MetricsPoint};
use crate::domain::recording::RecordingState;
use crate::platform::CameraMetrics;
use crate::ui::metrics::{format_gpu, metrics_row};
use crate::ui::theme;
use crate::util::{ResizeScratch, resize_bgra};
use rust_i18n::t;

/// 次要画面缩略图的最长边。220×160 的显示区域在 2x DPI 下也够用。
const THUMBNAIL_MAX_DIM: u32 = 480;
/// 缩略图刷新间隔；缩略图不需要跟随采集帧率。
const THUMBNAIL_INTERVAL: Duration = Duration::from_millis(100);
/// 超过这个时间没有新帧，就认为采集已停住，FPS 显示 0 而不是冻结在旧值。
const FRAME_STALE_AFTER: Duration = Duration::from_secs(3);
/// 预览纹理最长边上限：超大窗口/高 DPI 下仍避免上传接近 4K 的中间预览。
const MAX_PREVIEW_LONG_EDGE: u32 = 2560;
/// 显示尺寸接近源尺寸时直接上传源帧，避免为很小的缩小收益做一次重采样。
const NEAR_SOURCE_RATIO: f32 = 0.9;

/// 相机磁贴的显示状态。
///
/// 采集会话由 [`Cam4uApp`] 持有，这里只保存 UI 需要的镜像数据。
pub struct CameraTile {
    pub info: CameraInfo,
    status: CameraStatus,
    /// 最新一帧完整分辨率源帧；截图/Webhook 等使用，预览纹理由它按显示尺寸
    /// 降采样生成。`Frame` 的像素是 `Arc`，这里保留一份句柄不会复制整帧。
    source_frame: Option<Frame>,
    /// 每收到一帧有效画面递增；渲染时只在版本变化时上传预览纹理。
    frame_revision: u64,
    /// 预览纹理与 CPU 缩放缓冲；仅 UI 线程访问。
    preview: PreviewState,
    /// 是否作为焦点布局的次要画面显示；由应用层在焦点变化时同步。
    thumbnail_mode: bool,
    last_thumbnail_at: Option<Instant>,
    /// 用 `Arc` 保存，渲染时克隆指针而不是整个检测结果。
    detections: Arc<Vec<Detection>>,
    recording: RecordingState,
    capabilities: Option<Arc<CameraCapabilities>>,
    /// 与当前 capabilities 对应的下拉选项；只在能力变化时重建。
    format_options: Option<Arc<FormatOptions>>,
    capture_fps: f32,
    /// 最近一帧到达时间；用于判断 `capture_fps` 是否已经过期。
    last_frame_at: Option<Instant>,
    /// 采集线程的 CPU/内存指标；启动失败或占位磁贴为 `None`。
    metrics: Option<Arc<CameraMetrics>>,
    history: MetricsHistory,
    /// 最近一次采样值：FPS 用实时采集帧率，CPU/RAM 来自采集线程，
    /// GPU 来自应用级进程 GPU 的分摊结果。
    sample: MetricsPoint,
    /// 无效帧只提示一次，避免逐帧错误刷爆通知面板。
    invalid_frame_reported: bool,
    /// 识别标签复制会消费本次点击；磁贴据此跳过聚焦切换。
    /// 必须跨帧保留：渲染每帧都会重新注册鼠标监听和 click 回调。
    copy_clicked: Rc<Cell<bool>>,
}

/// 预览纹理与上传缓存（仅 UI 线程）。
///
/// 只使用持久的 [`DynamicTexture`]：同一相机、同一尺寸下原地更新内容，
/// 不每帧新建 GPU 纹理。降采样结果暂存在 `staging` 中，并记录对应的帧版本
/// 与目标尺寸；更新/创建失败时保留旧纹理（若存在，否则保持空白）与待重试
/// 字节，不推进 `uploaded_revision`，后续渲染直接复用暂存字节重试，避免按
/// 渲染帧率重复缩放整帧。成功上传后清空暂存标记，等下一帧版本再缩放。
#[derive(Default)]
struct PreviewState {
    texture: Option<DynamicTexture>,
    texture_size: Option<(u32, u32)>,
    uploaded_revision: Option<u64>,
    /// 降采样输出缓冲，跨帧复用容量。
    staging: Vec<u8>,
    /// `staging` 当前对应的帧版本与目标尺寸。
    staged: Option<(u64, (u32, u32))>,
    /// `resize_bgra` 的中间缓冲；只能在 UI 线程使用。
    scratch: ResizeScratch,
    create_failure_logged: bool,
    update_failure_logged: bool,
}

/// 本次上传字节的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreparedPreviewBytes {
    /// 目标尺寸等于源尺寸，直接上传源帧 BGRA 字节。
    Direct,
    /// 本次重新缩放并写入 `staging`。
    StagedResized,
    /// 复用上次失败后保留的同版本同尺寸 `staging` 字节。
    StagedReused,
}

impl PreviewState {
    /// 准备目标尺寸的上传字节；同一帧版本与目标尺寸失败重试时不重复缩放。
    fn prepare_bytes(
        &mut self,
        frame: &Frame,
        revision: u64,
        target_width: u32,
        target_height: u32,
    ) -> Option<PreparedPreviewBytes> {
        if target_width == frame.width && target_height == frame.height {
            return Some(PreparedPreviewBytes::Direct);
        }
        let key = (revision, (target_width, target_height));
        if self.staged == Some(key) {
            return Some(PreparedPreviewBytes::StagedReused);
        }
        resize_bgra(
            frame.pixels.as_slice(),
            frame.width,
            frame.height,
            target_width,
            target_height,
            &mut self.staging,
            &mut self.scratch,
        )?;
        self.staged = Some(key);
        Some(PreparedPreviewBytes::StagedResized)
    }

    /// 上传成功后推进版本并丢弃暂存字节标记。
    fn mark_uploaded(&mut self, revision: u64, target_size: (u32, u32)) {
        self.texture_size = Some(target_size);
        self.uploaded_revision = Some(revision);
        self.staged = None;
        self.staging.clear();
    }

    /// 记录一次纹理更新失败；返回 true 表示应记录一次日志（连续失败只记首次）。
    fn note_update_failure(&mut self) -> bool {
        let first = !self.update_failure_logged;
        self.update_failure_logged = true;
        first
    }

    /// 更新成功后清除失败日志标记，之后再次失败会重新记录。
    fn note_update_success(&mut self) {
        self.update_failure_logged = false;
    }

    /// 记录一次纹理创建失败；返回 true 表示应记录一次日志（连续失败只记首次）。
    fn note_create_failure(&mut self) -> bool {
        let first = !self.create_failure_logged;
        self.create_failure_logged = true;
        first
    }

    /// 重建成功后清除创建/更新失败日志标记。
    fn note_create_success(&mut self) {
        self.create_failure_logged = false;
        self.update_failure_logged = false;
    }
}

/// 一次快照应用后需要应用层处理的结果。
pub struct AppliedSnapshot {
    /// 需要展示的诊断信息。
    pub issue: Option<Issue>,
    /// 相机能力是否变化；用于同步控件滑动条。
    pub capabilities_changed: bool,
}

impl CameraTile {
    pub fn new(info: CameraInfo, metrics: Option<Arc<CameraMetrics>>) -> Self {
        Self {
            info,
            status: CameraStatus::Connecting,
            source_frame: None,
            frame_revision: 0,
            preview: PreviewState::default(),
            thumbnail_mode: false,
            last_thumbnail_at: None,
            detections: empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            format_options: None,
            capture_fps: 0.0,
            last_frame_at: None,
            metrics,
            history: MetricsHistory::new(),
            sample: MetricsPoint::default(),
            invalid_frame_reported: false,
            copy_clicked: Rc::new(Cell::new(false)),
        }
    }

    /// 采集线程启动失败（例如线程创建失败）时使用的占位磁贴。
    pub fn failed(info: CameraInfo, issue: Issue) -> Self {
        Self {
            status: CameraStatus::Error(issue),
            ..Self::new(info, None)
        }
    }

    /// 该相机在 GPU 分摊中的权重：分辨率 × 帧率。
    ///
    /// 进程级 GPU 占用无法直接拆分到相机，UI 按实际预览吞吐量分摊。
    pub fn gpu_weight(&self) -> f64 {
        if !self.status.is_live() {
            return 0.0;
        }
        let Some(capabilities) = self.capabilities.as_ref() else {
            return 0.0;
        };
        let stream = capabilities.current;
        (stream.width as f64) * (stream.height as f64) * (self.live_fps() as f64)
    }

    /// 当前可展示的采集帧率；没有新帧时归零，避免停住的相机一直显示旧值。
    fn live_fps(&self) -> f32 {
        if !self.status.is_live() {
            return 0.0;
        }
        let fresh = self
            .last_frame_at
            .is_some_and(|at| at.elapsed() <= FRAME_STALE_AFTER);
        if fresh { self.capture_fps } else { 0.0 }
    }

    /// 读取采集线程写入的 CPU/内存并追加到历史曲线。
    ///
    /// CPU 由采集线程每秒采样一次；相机停止出流后采集线程不再更新，
    /// 这里直接归零，避免错误磁贴一直显示最后的占用值。
    /// `gpu_share` 是进程 GPU 占用中分摊给这个相机的部分。
    pub fn sample_metrics(&mut self, gpu_share: Option<f32>) {
        let Some(metrics) = self.metrics.as_ref() else {
            return;
        };

        let live = self.status.is_live();
        let sample = MetricsPoint {
            fps: self.live_fps(),
            cpu: if live {
                metrics.cpu_percent_fresh()
            } else {
                0.0
            },
            // 每相机 CPU 目前只在 Linux 采集；其他平台明确显示 N/A，而不是 0%。
            cpu_available: cfg!(target_os = "linux"),
            gpu: gpu_share.unwrap_or(0.0),
            ram_bytes: metrics.memory_bytes(),
            gpu_available: gpu_share.is_some(),
        };
        self.sample = sample;

        if live {
            self.history.push(sample);
        }
    }

    pub fn status(&self) -> &CameraStatus {
        &self.status
    }

    pub fn is_recording(&self) -> bool {
        self.recording.is_recording()
    }

    /// 最新完整分辨率源帧（Arc 轻量克隆），供截图使用。
    pub fn latest_frame(&self) -> Option<Frame> {
        self.source_frame.clone()
    }

    /// 测试辅助：沿生产 `prepare_bytes` 路径暂存一帧较小预览，
    /// 模拟预览纹理已降采样但源帧仍保持全分辨率的场景。
    #[cfg(test)]
    pub(crate) fn stage_preview_for_test(&mut self, target_width: u32, target_height: u32) -> bool {
        let Some(frame) = self.source_frame.as_ref() else {
            return false;
        };
        let revision = self.frame_revision;
        if !matches!(
            self.preview
                .prepare_bytes(frame, revision, target_width, target_height),
            Some(PreparedPreviewBytes::StagedResized)
        ) {
            return false;
        }
        self.preview.staged == Some((revision, (target_width, target_height)))
            && self.preview.staging.len()
                == (target_width as usize)
                    .saturating_mul(target_height as usize)
                    .saturating_mul(4)
    }

    pub fn detections(&self) -> Arc<Vec<Detection>> {
        Arc::clone(&self.detections)
    }

    pub fn has_image(&self) -> bool {
        self.source_frame.is_some()
    }

    /// 切换“次要缩略画面”模式。
    ///
    /// 进入网格/主画面时不再限制缩略图尺寸；进入焦点布局的次要画面时，
    /// 预览纹理按显示尺寸缩小并限制在 [`THUMBNAIL_MAX_DIM`] 内、按
    /// [`THUMBNAIL_INTERVAL`] 刷新。切换时重置节流时间，下一次渲染立即更新。
    pub fn set_thumbnail_mode(&mut self, enabled: bool) {
        if self.thumbnail_mode == enabled {
            return;
        }
        self.thumbnail_mode = enabled;
        self.last_thumbnail_at = None;
    }

    pub fn capabilities(&self) -> Option<&Arc<CameraCapabilities>> {
        self.capabilities.as_ref()
    }

    /// 应用采集线程发来的快照。
    ///
    /// 这里只更新状态并保留完整分辨率源帧（`Arc` 句柄）；预览纹理的创建、
    /// 降采样与上传推迟到渲染阶段，避免为没有被绘制的中间帧创建 GPU 资源。
    /// 帧数据异常或能力变化时通过 [`AppliedSnapshot`] 交给应用层处理。
    pub fn apply(&mut self, snapshot: CameraSnapshot) -> AppliedSnapshot {
        self.status = snapshot.status;
        self.recording = snapshot.recording;
        self.detections = snapshot.detections;

        let capabilities_changed = self.capabilities.as_ref().map(Arc::as_ptr)
            != snapshot.capabilities.as_ref().map(Arc::as_ptr);
        if capabilities_changed && self.formats_differ(snapshot.capabilities.as_ref()) {
            self.format_options = snapshot
                .capabilities
                .as_ref()
                .map(|capabilities| Arc::new(options_for(capabilities, &capabilities.current)));
        }
        self.capabilities = snapshot.capabilities;

        let Some(frame) = snapshot.frame else {
            return AppliedSnapshot {
                issue: None,
                capabilities_changed,
            };
        };

        if !frame.has_valid_pixels() {
            if !self.invalid_frame_reported {
                self.invalid_frame_reported = true;
                let expected = Frame::expected_pixel_len(frame.width, frame.height).map_or_else(
                    || t!("tile.unknown_overflow").to_string(),
                    |len| len.to_string(),
                );
                return AppliedSnapshot {
                    issue: Some(
                        Issue::warning(
                            t!(
                                "tile.invalid_frame_summary",
                                camera = self.info.short_name()
                            ),
                            t!(
                                "tile.invalid_frame_detail",
                                width = frame.width,
                                height = frame.height,
                                actual = frame.pixels.len(),
                                expected = expected
                            ),
                        )
                        .with_hint(t!("tile.invalid_frame_hint")),
                    ),
                    capabilities_changed,
                };
            }
            return AppliedSnapshot {
                issue: None,
                capabilities_changed,
            };
        }
        self.invalid_frame_reported = false;

        self.frame_revision = self.frame_revision.wrapping_add(1).max(1);
        self.capture_fps = frame.capture_fps;
        self.last_frame_at = Some(Instant::now());
        log::trace!(
            "camera {}: applied frame {}x{} ({:.1} fps)",
            self.info.id,
            frame.width,
            frame.height,
            frame.capture_fps
        );
        self.source_frame = Some(frame);
        AppliedSnapshot {
            issue: None,
            capabilities_changed,
        }
    }

    /// 按当前显示区域更新预览纹理（在根视图渲染前调用）。
    ///
    /// `display_width/height` 是磁贴的布局尺寸（CSS 像素），`scale` 是窗口
    /// DPI 缩放。纹理尺寸始终不超过源帧，因此不会上采样；焦点主画面接近源
    /// 尺寸时直接上传原分辨率。只使用 [`DynamicTexture`]：创建/更新失败时
    /// 保留旧纹理（若存在，否则保持空白）与待重试字节，在当前渲染不推进版本，
    /// 返回 `true` 让应用层安排延迟渲染重试。
    pub fn sync_preview(
        &mut self,
        window: &mut Window,
        display_width: f32,
        display_height: f32,
        scale: f32,
    ) -> bool {
        let Some(frame) = self.source_frame.clone() else {
            return false;
        };
        if frame.width == 0 || frame.height == 0 || !frame.has_valid_pixels() {
            return false;
        }

        let mut thumbnail_due = false;
        let mut thumbnail_cap = None;
        if self.thumbnail_mode {
            thumbnail_due = self
                .last_thumbnail_at
                .is_none_or(|at| at.elapsed() >= THUMBNAIL_INTERVAL);
            // 未到内容刷新时间也要计算缩略图几何上限：布局/DPI 变化时可用
            // 当前帧立即重建到正确尺寸，仅同尺寸内容更新受 10Hz 节流限制。
            match thumbnail_refresh(frame.width, frame.height, true) {
                ThumbnailRefresh::Replace((width, height)) => {
                    thumbnail_cap = Some(width.max(height));
                }
                ThumbnailRefresh::Clear | ThumbnailRefresh::Skip => {}
            }
        }

        let target_size = preview_target_size(
            frame.width,
            frame.height,
            display_width,
            display_height,
            scale,
            thumbnail_cap,
        );
        if target_size.0 == 0 || target_size.1 == 0 {
            return false;
        }

        let revision = self.frame_revision;
        let action = preview_upload_action(
            self.preview.texture.is_some(),
            self.preview.texture_size,
            self.preview.uploaded_revision,
            target_size,
            revision,
        );
        if action == PreviewUploadAction::Unchanged {
            self.note_thumbnail_upload(thumbnail_due);
            return false;
        }
        if should_throttle_preview_update(self.thumbnail_mode, thumbnail_due, action) {
            return false;
        }

        // 先准备本次上传字节：目标等于源尺寸时直接使用源帧，或复用 staging
        // 缓冲降采样；准备失败时保留旧纹理（若存在）与暂存缓存，不做部分更新。
        let Some(prepared) =
            self.preview
                .prepare_bytes(&frame, revision, target_size.0, target_size.1)
        else {
            log::warn!(
                "camera {}: failed to downscale preview {}x{} -> {}x{}",
                self.info.id,
                frame.width,
                frame.height,
                target_size.0,
                target_size.1
            );
            return false;
        };
        let Some(row_bytes) = target_size.0.checked_mul(4) else {
            return false;
        };
        let Some(texture_size) = device_size(target_size.0, target_size.1) else {
            return false;
        };

        match action {
            PreviewUploadAction::Unchanged => unreachable!("handled above"),
            PreviewUploadAction::Update => {
                let Some(texture) = self.preview.texture else {
                    return false;
                };
                let bounds = Bounds {
                    origin: point(DevicePixels(0), DevicePixels(0)),
                    size: texture_size,
                };
                let result = match prepared {
                    PreparedPreviewBytes::Direct => window.update_dynamic_texture(
                        texture,
                        bounds,
                        frame.pixels.as_slice(),
                        row_bytes,
                    ),
                    PreparedPreviewBytes::StagedResized | PreparedPreviewBytes::StagedReused => {
                        window.update_dynamic_texture(
                            texture,
                            bounds,
                            self.preview.staging.as_slice(),
                            row_bytes,
                        )
                    }
                };
                match result {
                    Ok(()) => {
                        self.preview.uploaded_revision = Some(revision);
                        self.preview.staged = None;
                        self.preview.staging.clear();
                        self.preview.note_update_success();
                        self.note_thumbnail_upload(thumbnail_due);
                        false
                    }
                    Err(error) => {
                        // staged upload 尚未排空时平台会拒绝本次更新；保留旧纹理内容
                        // 与待重试字节，不推进版本号，由应用层安排延迟重试。
                        if self.preview.note_update_failure() {
                            log::warn!(
                                "camera {}: dynamic texture update failed, keeping previous texture (if any): {error:#}",
                                self.info.id
                            );
                        }
                        true
                    }
                }
            }
            PreviewUploadAction::Recreate => {
                let previous = self.preview.texture;
                let result = match prepared {
                    PreparedPreviewBytes::Direct => window.create_dynamic_texture(
                        texture_size,
                        frame.pixels.as_slice(),
                        row_bytes,
                    ),
                    PreparedPreviewBytes::StagedResized | PreparedPreviewBytes::StagedReused => {
                        window.create_dynamic_texture(
                            texture_size,
                            self.preview.staging.as_slice(),
                            row_bytes,
                        )
                    }
                };
                match result {
                    Ok(texture) => {
                        if let Some(previous) = previous {
                            window.remove_dynamic_texture(previous);
                        }
                        self.preview.texture = Some(texture);
                        self.preview.mark_uploaded(revision, target_size);
                        self.preview.note_create_success();
                        self.note_thumbnail_upload(thumbnail_due);
                        false
                    }
                    Err(error) => {
                        // 动态纹理创建失败时记录一次明确错误，保留旧纹理（若存在，
                        // 否则保持空白），下一次延迟渲染用当前源帧或暂存字节重试。
                        if self.preview.note_create_failure() {
                            log::error!(
                                "camera {}: failed to create dynamic preview texture {}x{}; keeping previous texture if any (blank otherwise) and retrying later: {error:#}",
                                self.info.id,
                                target_size.0,
                                target_size.1
                            );
                        }
                        true
                    }
                }
            }
        }
    }

    fn note_thumbnail_upload(&mut self, thumbnail_due: bool) {
        if thumbnail_due && self.thumbnail_mode {
            self.last_thumbnail_at = Some(Instant::now());
        }
    }

    fn preview_surface(&self) -> Option<DynamicTexture> {
        self.preview.texture
    }

    fn source_size(&self) -> Size<DevicePixels> {
        let Some(frame) = self.source_frame.as_ref() else {
            return size(DevicePixels(0), DevicePixels(0));
        };
        let width = i32::try_from(frame.width).unwrap_or(0);
        let height = i32::try_from(frame.height).unwrap_or(0);
        size(DevicePixels(width), DevicePixels(height))
    }

    /// 只比较格式相关字段，控制项变化不需要重建下拉选项。
    fn formats_differ(&self, next: Option<&Arc<CameraCapabilities>>) -> bool {
        match (&self.capabilities, next) {
            (Some(old), Some(next)) => old.current != next.current || old.formats != next.formats,
            (None, Some(_)) | (Some(_), None) => true,
            (None, None) => false,
        }
    }

    /// 释放贴图资源（移除相机或重试相机时调用）。
    pub fn release(&mut self) {
        if let Some(texture) = self.preview.texture.take() {
            texture.remove();
        }
        self.preview.texture_size = None;
        self.preview.uploaded_revision = None;
        self.preview.staged = None;
        self.preview.staging.clear();
        self.preview.create_failure_logged = false;
        self.preview.update_failure_logged = false;
        self.source_frame = None;
        self.frame_revision = 0;
        self.thumbnail_mode = false;
        self.last_thumbnail_at = None;
        self.last_frame_at = None;
        self.detections = empty_detections();
    }

    pub fn render(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        self.render_tile_shell(format!("surface-{}", self.info.id), None, false, cx)
            .child(self.render_footer(cx))
            .into_any_element()
    }

    /// 次要画面的紧凑版本：只保留预览和状态，不显示底部工具条。
    ///
    /// 点击缩略画面会把它切换成主画面；再次点击主画面回到等分网格。
    pub fn render_thumbnail(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        self.render_tile_shell(
            format!("thumb-surface-{}", self.info.id),
            Some(SharedString::from(self.info.short_name().to_string())),
            true,
            cx,
        )
        .into_any_element()
    }

    /// 主画面和次要画面共用的磁贴外壳与预览区域。
    fn render_tile_shell(
        &self,
        surface_id: String,
        name_overlay: Option<SharedString>,
        thumbnail: bool,
        cx: &mut Context<Cam4uApp>,
    ) -> Div {
        // 出流后即可点击聚焦；首帧到达前只是额外显示等待遮罩。
        let status_live = self.status.is_live();
        let show_overlay = !self.has_image() || self.status.is_error();
        let labels_interactive = labels_interactive(&self.status, self.has_image());
        // 标签复制会写剪贴板并消费这次点击，磁贴不再进入/退出主画面。
        let copy_clicked = Rc::clone(&self.copy_clicked);
        let click_consumed = Rc::clone(&self.copy_clicked);
        let device = self.info.id.clone();

        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .rounded(px(theme::RADIUS))
            .overflow_hidden()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .id(SharedString::from(surface_id))
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(gpui_kit::black())
                    .when(status_live, |element| {
                        element.on_click(cx.listener(move |app, event: &ClickEvent, _, cx| {
                            // 识别标签上的点击已经用于复制，不再切换主画面。
                            if click_consumed.replace(false) {
                                return;
                            }
                            app.handle_camera_click(&device, event.click_count(), cx);
                        }))
                    })
                    .child(if thumbnail {
                        self.render_thumbnail_surface(labels_interactive, Rc::clone(&copy_clicked))
                    } else {
                        self.render_surface(labels_interactive, Rc::clone(&copy_clicked))
                    })
                    .child(self.render_badges())
                    .when(show_overlay, |element| {
                        element.child(self.render_overlay(cx))
                    })
                    .when_some(name_overlay, |element, name| {
                        element.child(
                            div()
                                .occlude()
                                .absolute()
                                .left_2()
                                .bottom_2()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(4.0))
                                .bg(gpui_kit::rgba(0x0b0f14cc))
                                .text_xs()
                                .text_color(theme::text())
                                .truncate()
                                .child(name),
                        )
                    }),
            )
    }

    /// FPS / CPU / GPU / RAM 最近一分钟的曲线。
    fn render_metrics_panel(&self) -> AnyElement {
        let gpu_label = format_gpu(self.sample.gpu, self.sample.gpu_available, true);
        // 出流时用实时采集帧率，避免等待下一次 1 秒采样；停流后回到 0。
        let current = MetricsPoint {
            fps: self.live_fps(),
            ..self.sample
        };
        metrics_row(
            self.info.id.as_str(),
            current,
            &self.history,
            20.0,
            gpu_label,
        )
    }

    /// `interactive` 为 false（错误遮罩/等待遮罩覆盖画面）时不注册标签命中框，
    /// 避免复制逻辑抢走 Retry 按钮之类的点击。
    fn render_surface(&self, interactive: bool, copy_clicked: Rc<Cell<bool>>) -> AnyElement {
        super::camera_overlay::render_surface(
            self.preview_surface(),
            self.source_size(),
            self.detections.clone(),
            interactive,
            copy_clicked,
        )
    }

    /// 次要画面同样绘制当前动态预览纹理（缩略图刷新时纹理已按
    /// [`THUMBNAIL_MAX_DIM`] 下调）。
    ///
    /// 缩略图上的识别标签同样支持点击复制：点击标签优先复制，点击缩略图
    /// 其他区域仍然切换主画面。
    fn render_thumbnail_surface(
        &self,
        interactive: bool,
        copy_clicked: Rc<Cell<bool>>,
    ) -> AnyElement {
        self.render_surface(interactive, copy_clicked)
    }

    fn render_badges(&self) -> AnyElement {
        let status_tag = match &self.status {
            CameraStatus::Connecting => Some(
                Tag::warning()
                    .rounded_full()
                    .child(t!("tile.connecting").to_string())
                    .into_any_element(),
            ),
            CameraStatus::Streaming => None,
            CameraStatus::Error(_) => Some(
                Tag::danger()
                    .rounded_full()
                    .child(t!("tile.error").to_string())
                    .into_any_element(),
            ),
        };

        let recording = match &self.recording {
            RecordingState::Recording { started_at } => {
                let elapsed = started_at.elapsed().as_secs();
                Some(Tag::danger().rounded_full().child(format!(
                    "REC {:02}:{:02}",
                    elapsed / 60,
                    elapsed % 60
                )))
            }
            RecordingState::Error => Some(
                Tag::danger()
                    .rounded_full()
                    .child(t!("tile.recording_error").to_string()),
            ),
            RecordingState::Idle => None,
        };

        div()
            .occlude()
            .absolute()
            .top_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .when_some(status_tag, |element, tag| element.child(tag))
            .when_some(recording, |element, recording| element.child(recording))
            .into_any_element()
    }

    fn render_overlay(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let is_error = self.status.is_error();
        let (title, detail, hint) = match &self.status {
            CameraStatus::Connecting => (
                t!("tile.connecting_camera").to_string(),
                t!("tile.waiting_first_frame").to_string(),
                None,
            ),
            CameraStatus::Streaming => (
                t!("tile.waiting_frame").to_string(),
                t!("tile.waiting_first_frame").to_string(),
                None,
            ),
            CameraStatus::Error(issue) => (
                issue.summary.clone(),
                issue.detail.clone(),
                issue.hint.clone(),
            ),
        };

        let device = self.info.id.clone();

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .px_6()
            .when(is_error, |element| element.bg(gpui_kit::rgba(0x0b0f14d9)))
            .child(
                div()
                    .max_w(px(460.0))
                    .text_sm()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(if is_error {
                        theme::danger()
                    } else {
                        theme::muted()
                    })
                    .child(SharedString::from(title)),
            )
            .when(!detail.is_empty(), |element| {
                element.child(
                    div()
                        .max_w(px(460.0))
                        .text_xs()
                        .text_color(theme::muted())
                        .child(SharedString::from(detail)),
                )
            })
            .when_some(hint, |element, hint| {
                element.child(
                    div()
                        .max_w(px(460.0))
                        .text_xs()
                        .text_color(theme::text())
                        .child(SharedString::from(hint)),
                )
            })
            .when(is_error, |element| {
                element.child(
                    Button::new(format!("retry-{}", self.info.id))
                        .primary()
                        .small()
                        .label(t!("tile.retry"))
                        .accessibility_label(t!("tile.retry_tooltip"))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.retry_camera(&device, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Cam4uApp>) -> AnyElement {
        let selectors = self
            .capabilities
            .as_ref()
            .zip(self.format_options.as_ref())
            .map(|(capabilities, options)| {
                let current = capabilities.current;
                let app = cx.entity();
                let id = &self.info.id;
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(dropdown(
                        format!("tile-resolution-{id}"),
                        format!("{}×{}", current.width, current.height),
                        Arc::clone(options),
                        FormatField::Resolution,
                        id,
                        &app,
                    ))
                    .child(dropdown(
                        format!("tile-fps-{id}"),
                        format!("{} fps", current.frame_rate),
                        Arc::clone(options),
                        FormatField::FrameRate,
                        id,
                        &app,
                    ))
                    .child(dropdown(
                        format!("tile-format-{id}"),
                        current.pixel_format.to_string(),
                        Arc::clone(options),
                        FormatField::PixelFormat,
                        id,
                        &app,
                    ))
                    .child(settings_button(id, cx))
                    .into_any_element()
            });

        let metrics = self.metrics.is_some().then(|| self.render_metrics_panel());

        div()
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(self.info.short_name().to_string())),
                    )
                    .child(selectors.unwrap_or_else(|| {
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .truncate()
                                    .child(SharedString::from(self.info.detail().to_string()))
                                    .into_any_element(),
                            )
                            .child(settings_button(&self.info.id, cx))
                            .into_any_element()
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .justify_end()
                    .when_some(metrics, |element, metrics| element.child(metrics)),
            )
            .into_any_element()
    }
}

impl Drop for PreviewState {
    fn drop(&mut self) {
        // 窗口关闭/相机磁贴直接丢弃时也要释放 GPU 动态纹理。
        if let Some(texture) = self.texture.take() {
            texture.remove();
        }
    }
}

/// 只有正在出流且有画面时，识别标签才可悬停/点击复制。
///
/// 错误遮罩或重连期间即使还留着上一帧，也隐藏标签，避免复制过期结果，
/// 同时避免标签命中框抢走 Retry 等按钮的点击。
fn labels_interactive(status: &CameraStatus, has_image: bool) -> bool {
    status.is_live() && has_image
}

/// 一次缩略图刷新决策。
enum ThumbnailRefresh {
    /// 本次不刷新。
    Skip,
    /// 按最长边 [`THUMBNAIL_MAX_DIM`] 计算目标尺寸并刷新缩略预览。
    Replace((u32, u32)),
    /// 源画面已经足够小，不再施加缩略图上限，按当前显示区域计算目标尺寸。
    Clear,
}

fn thumbnail_refresh(width: u32, height: u32, due: bool) -> ThumbnailRefresh {
    if !due {
        return ThumbnailRefresh::Skip;
    }
    if width == 0 || height == 0 || width.max(height) <= THUMBNAIL_MAX_DIM {
        return ThumbnailRefresh::Clear;
    }
    ThumbnailRefresh::Replace(crate::util::fit_within(width, height, THUMBNAIL_MAX_DIM))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewUploadAction {
    /// 尺寸与帧版本都没变，直接复用现有纹理。
    Unchanged,
    /// 尺寸相同但帧版本更新，原地更新纹理内容。
    Update,
    /// 纹理不存在或尺寸变化（显示尺寸/源分辨率变化），释放后重建。
    Recreate,
}

fn preview_upload_action(
    has_texture: bool,
    texture_size: Option<(u32, u32)>,
    uploaded_revision: Option<u64>,
    target_size: (u32, u32),
    frame_revision: u64,
) -> PreviewUploadAction {
    if !has_texture || texture_size != Some(target_size) {
        return PreviewUploadAction::Recreate;
    }
    if uploaded_revision == Some(frame_revision) {
        PreviewUploadAction::Unchanged
    } else {
        PreviewUploadAction::Update
    }
}

/// 缩略图内容更新是否应跳过本次渲染。
///
/// 只节流同尺寸的内容更新（`Update`）；纹理缺失或目标尺寸变化（`Recreate`）
/// 仍必须用当前帧立刻重建，确保布局/DPI 变化不受 10Hz 内容节流影响。
fn should_throttle_preview_update(
    thumbnail_mode: bool,
    thumbnail_due: bool,
    action: PreviewUploadAction,
) -> bool {
    thumbnail_mode && !thumbnail_due && action == PreviewUploadAction::Update
}

/// 计算预览纹理的目标尺寸。
///
/// - 依据磁贴显示尺寸（CSS 像素）与 DPI 缩放，按比例 fit 到显示区域；
/// - 始终不超过源帧尺寸（不上采样）；显示尺寸接近/大于源尺寸时直接上传源帧；
/// - `max_long_edge` 用于缩略图模式限制最长边；`MAX_PREVIEW_LONG_EDGE` 是
///   所有预览（包括“接近源尺寸”捷径、缩略图上限和非法显示区域回退）都
///   不可突破的硬上限；
/// - 源尺寸非法时返回源尺寸，由调用方安全跳过上传；显示区域未就绪时
///   仍按硬上限/缩略图上限等比缩小，不放大，保留宽高比。
fn preview_target_size(
    source_width: u32,
    source_height: u32,
    display_width: f32,
    display_height: f32,
    scale: f32,
    max_long_edge: Option<u32>,
) -> (u32, u32) {
    if source_width == 0 || source_height == 0 {
        return (source_width, source_height);
    }

    let source_max = source_width.max(source_height);
    let cap = max_long_edge.map_or(MAX_PREVIEW_LONG_EDGE, |limit| {
        limit.min(MAX_PREVIEW_LONG_EDGE)
    });
    let cap_ratio = if source_max > cap {
        cap as f32 / source_max as f32
    } else {
        1.0
    };

    let display_ready = display_width.is_finite()
        && display_height.is_finite()
        && display_width > 0.0
        && display_height > 0.0
        && scale.is_finite()
        && scale > 0.0;
    let requested_ratio = if !display_ready {
        // 显示尺寸/DPI 未就绪时退回源尺寸，但仍必须遵守最长边上限。
        1.0
    } else {
        let device_width = (display_width * scale).ceil().max(1.0);
        let device_height = (display_height * scale).ceil().max(1.0);
        let display_ratio = (device_width / source_width as f32)
            .min(device_height / source_height as f32)
            .min(1.0);
        if display_ratio >= 1.0 || display_ratio >= NEAR_SOURCE_RATIO {
            1.0
        } else {
            display_ratio
        }
    };
    let ratio = requested_ratio.min(cap_ratio);

    let target_width = ((source_width as f32 * ratio).round() as u32).clamp(1, source_width);
    let target_height = ((source_height as f32 * ratio).round() as u32).clamp(1, source_height);
    (target_width, target_height)
}

fn device_size(width: u32, height: u32) -> Option<Size<DevicePixels>> {
    let width = i32::try_from(width).ok()?;
    let height = i32::try_from(height).ok()?;
    Some(size(DevicePixels(width), DevicePixels(height)))
}

fn settings_button(device: &CameraId, cx: &mut Context<Cam4uApp>) -> Button {
    let device = device.clone();
    Button::new(format!("tile-settings-{device}"))
        .xsmall()
        .icon(IconName::Settings)
        .accessibility_label(t!("settings.title"))
        .tooltip(t!("settings.title"))
        .on_click(cx.listener(move |app, _, _, cx| {
            app.toggle_settings(&device, cx);
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_refresh_downsamples_through_the_production_resize_path() {
        let (width, height) = (960u32, 540u32);
        let pixels = vec![9u8; width as usize * height as usize * 4];
        let ThumbnailRefresh::Replace((thumb_width, thumb_height)) =
            thumbnail_refresh(width, height, true)
        else {
            panic!("large frame should produce a thumbnail target");
        };
        assert_eq!((thumb_width, thumb_height), (480, 270));

        let mut output = Vec::new();
        let mut scratch = ResizeScratch::default();
        resize_bgra(
            &pixels,
            width,
            height,
            thumb_width,
            thumb_height,
            &mut output,
            &mut scratch,
        )
        .expect("resize production thumbnail");
        assert_eq!(output.len(), 480 * 270 * 4);
        assert!(output.iter().all(|&byte| byte == 9));

        assert!(matches!(
            thumbnail_refresh(320, 240, true),
            ThumbnailRefresh::Clear
        ));
    }

    #[test]
    fn stale_frames_report_zero_fps() {
        let info = CameraInfo::new("test", 0, "Test", "description", "", "index:0");
        let mut tile = CameraTile::new(info, None);
        tile.status = CameraStatus::Streaming;
        tile.capture_fps = 30.0;

        tile.last_frame_at = Some(Instant::now() - Duration::from_secs(4));
        assert_eq!(tile.live_fps(), 0.0);

        tile.last_frame_at = Some(Instant::now());
        assert_eq!(tile.live_fps(), 30.0);

        tile.status = CameraStatus::Connecting;
        assert_eq!(tile.live_fps(), 0.0);
    }

    #[test]
    fn thumbnail_refresh_clears_after_the_frame_shrinks() {
        assert!(matches!(
            thumbnail_refresh(960, 540, true),
            ThumbnailRefresh::Replace((480, 270))
        ));
        // 已有缩略图上限后切到小分辨率：清除上限，按当前显示区域重新计算。
        assert!(matches!(
            thumbnail_refresh(320, 240, true),
            ThumbnailRefresh::Clear
        ));
        // 未到刷新时间时不做任何事。
        assert!(matches!(
            thumbnail_refresh(960, 540, false),
            ThumbnailRefresh::Skip
        ));
    }

    #[test]
    fn preview_target_size_tracks_layout_dpi_and_display_cap() {
        // 网格：4K 源按 640×360 的显示区域在 1x/2x DPI 下分别降采样。
        assert_eq!(
            preview_target_size(3840, 2160, 640.0, 360.0, 1.0, None),
            (640, 360)
        );
        assert_eq!(
            preview_target_size(3840, 2160, 640.0, 360.0, 2.0, None),
            (1280, 720)
        );

        // 聚焦主画面：按 contain 比例适配显示区域。
        assert_eq!(
            preview_target_size(1920, 1080, 1000.0, 540.0, 1.0, None),
            (960, 540)
        );

        // 显示尺寸接近或大于源尺寸时直接使用源分辨率，不缩小也不上采样。
        assert_eq!(
            preview_target_size(1920, 1080, 2000.0, 1200.0, 1.0, None),
            (1920, 1080)
        );
        assert_eq!(
            preview_target_size(640, 480, 1920.0, 1080.0, 2.0, None),
            (640, 480)
        );

        // 小源帧在任意大显示区域保持不变。
        assert_eq!(
            preview_target_size(320, 240, 1000.0, 800.0, 2.0, None),
            (320, 240)
        );

        // 次要缩略画面：受 THUMBNAIL_MAX_DIM 限制。
        assert_eq!(
            preview_target_size(1920, 1080, 1000.0, 1000.0, 2.0, Some(480)),
            (480, 270)
        );
        // 显示区域本身比缩略图上限更小时取更小的显示尺寸。
        assert_eq!(
            preview_target_size(1920, 1080, 220.0, 160.0, 2.0, Some(480)),
            (440, 248)
        );

        // 超大显示尺寸降采样时仍有最长边上限，但不会上采样。
        assert_eq!(
            preview_target_size(3840, 2160, 3000.0, 2000.0, 1.0, None),
            (2560, 1440)
        );
        // 接近/超过源尺寸的捷径不能绕过 MAX_PREVIEW_LONG_EDGE。
        assert_eq!(
            preview_target_size(3840, 2160, 3800.0, 2200.0, 1.0, None),
            (2560, 1440)
        );
        // 高 DPI 下设备像素超过源尺寸，同样受最长边硬上限约束。
        assert_eq!(
            preview_target_size(3840, 2160, 1000.0, 1000.0, 4.0, None),
            (2560, 1440)
        );
        assert_eq!(
            preview_target_size(3000, 2000, 1600.0, 1000.0, 2.0, None),
            (2560, 1707)
        );
        // 缩略图上限比硬上限更小时仍按缩略图上限；反之不能超过硬上限。
        assert_eq!(
            preview_target_size(3840, 2160, 3800.0, 2200.0, 1.0, Some(4000)),
            (2560, 1440)
        );
    }

    #[test]
    fn preview_target_size_handles_invalid_inputs() {
        assert_eq!(preview_target_size(0, 0, 100.0, 100.0, 1.0, None), (0, 0));
        assert_eq!(
            preview_target_size(640, 480, 0.0, 100.0, 1.0, None),
            (640, 480)
        );
        assert_eq!(
            preview_target_size(640, 480, 100.0, 100.0, 0.0, None),
            (640, 480)
        );
        // 显示区域/DPI 未就绪时也不能绕过最长边上限；保持宽高比且不上采样。
        assert_eq!(
            preview_target_size(3840, 2160, 0.0, 100.0, 1.0, None),
            (2560, 1440)
        );
        assert_eq!(
            preview_target_size(3840, 2160, 100.0, 100.0, -1.0, Some(480)),
            (480, 270)
        );
        assert_eq!(
            preview_target_size(3840, 2160, f32::NAN, 100.0, 2.0, Some(4000)),
            (2560, 1440)
        );
        assert_eq!(
            preview_target_size(320, 240, 0.0, 0.0, 2.0, Some(480)),
            (320, 240)
        );
    }

    #[test]
    fn thumbnail_throttle_skips_same_size_content_but_allows_geometry_recreate() {
        assert!(should_throttle_preview_update(
            true,
            false,
            PreviewUploadAction::Update
        ));
        assert!(!should_throttle_preview_update(
            true,
            false,
            PreviewUploadAction::Recreate
        ));
        assert!(!should_throttle_preview_update(
            true,
            true,
            PreviewUploadAction::Update
        ));
        assert!(!should_throttle_preview_update(
            false,
            false,
            PreviewUploadAction::Update
        ));
        assert!(!should_throttle_preview_update(
            true,
            false,
            PreviewUploadAction::Unchanged
        ));
    }

    #[test]
    fn preview_upload_action_reuses_updates_and_recreates_on_resize() {
        // 首次创建纹理。
        assert_eq!(
            preview_upload_action(false, None, None, (640, 360), 1),
            PreviewUploadAction::Recreate
        );
        // 同尺寸同版本复用，不重复上传。
        assert_eq!(
            preview_upload_action(true, Some((640, 360)), Some(1), (640, 360), 1),
            PreviewUploadAction::Unchanged
        );
        // 新帧版本原地更新。
        assert_eq!(
            preview_upload_action(true, Some((640, 360)), Some(1), (640, 360), 2),
            PreviewUploadAction::Update
        );
        // 显示尺寸/分辨率变化时释放并重建纹理。
        assert_eq!(
            preview_upload_action(true, Some((640, 360)), Some(2), (1280, 720), 2),
            PreviewUploadAction::Recreate
        );
        assert_eq!(
            preview_upload_action(true, Some((640, 360)), Some(2), (640, 360), 2),
            PreviewUploadAction::Unchanged
        );
    }

    #[test]
    fn staged_upload_bytes_are_reused_until_revision_or_size_changes() {
        let frame = Frame::from_bgra(960, 540, vec![9u8; 960 * 540 * 4], 30.0);
        let mut preview = PreviewState::default();

        assert_eq!(
            preview.prepare_bytes(&frame, 1, 480, 270),
            Some(PreparedPreviewBytes::StagedResized)
        );
        assert_eq!(preview.staging.len(), 480 * 270 * 4);
        assert_eq!(preview.staged, Some((1, (480, 270))));

        // 模拟一次上传失败后修改暂存内容；同版本同尺寸重试必须复用，不重新缩放。
        preview.staging[0] = 0xAB;
        assert_eq!(
            preview.prepare_bytes(&frame, 1, 480, 270),
            Some(PreparedPreviewBytes::StagedReused)
        );
        assert_eq!(preview.staging[0], 0xAB);

        // 帧版本或目标尺寸变化时才重新缩放，并覆盖旧的暂存内容。
        assert_eq!(
            preview.prepare_bytes(&frame, 2, 480, 270),
            Some(PreparedPreviewBytes::StagedResized)
        );
        assert_eq!(preview.staging[0], 9);
        assert_eq!(preview.staged, Some((2, (480, 270))));

        preview.staging[0] = 0xCD;
        assert_eq!(
            preview.prepare_bytes(&frame, 2, 320, 180),
            Some(PreparedPreviewBytes::StagedResized)
        );
        assert_eq!(preview.staged, Some((2, (320, 180))));
        assert_eq!(preview.staging[0], 9);

        // 上传成功后清空暂存标记，下次同版本也不应再被当作待重试缓存。
        preview.mark_uploaded(2, (320, 180));
        assert_eq!(preview.uploaded_revision, Some(2));
        assert_eq!(preview.texture_size, Some((320, 180)));
        assert_eq!(preview.staged, None);
        assert!(preview.staging.is_empty());

        // 目标尺寸等于源尺寸时直接上传源帧，不复制到 staging；失败重试仍直接
        // 复用源帧，不产生暂存字节也不重新缩放。
        let mut direct = PreviewState::default();
        assert_eq!(
            direct.prepare_bytes(&frame, 3, 960, 540),
            Some(PreparedPreviewBytes::Direct)
        );
        assert!(direct.staging.is_empty());
        assert_eq!(
            direct.prepare_bytes(&frame, 3, 960, 540),
            Some(PreparedPreviewBytes::Direct)
        );
        assert!(direct.staging.is_empty());
        assert_eq!(direct.staged, None);
    }

    #[test]
    fn preview_upload_failures_log_once_and_retain_retry_state() {
        let frame = Frame::from_bgra(960, 540, vec![9u8; 960 * 540 * 4], 30.0);
        let mut preview = PreviewState::default();
        assert_eq!(
            preview.prepare_bytes(&frame, 1, 480, 270),
            Some(PreparedPreviewBytes::StagedResized)
        );

        // 连续更新失败只记录一次日志，不推进上传版本也不清空待重试暂存。
        assert!(preview.note_update_failure());
        assert!(!preview.note_update_failure());
        assert_eq!(preview.uploaded_revision, None);
        assert_eq!(preview.staged, Some((1, (480, 270))));
        assert_eq!(
            preview.prepare_bytes(&frame, 1, 480, 270),
            Some(PreparedPreviewBytes::StagedReused)
        );

        // 成功更新后清除失败标记，下一次失败会重新记录日志。
        preview.note_update_success();
        assert!(preview.note_update_failure());

        // 创建失败使用独立标记；重建成功会同时清除创建与更新失败标记。
        assert!(preview.note_create_failure());
        assert!(!preview.note_create_failure());
        preview.note_create_success();
        assert!(preview.note_create_failure());
        preview.note_update_failure();
        preview.note_create_success();
        assert!(preview.note_update_failure());
    }

    #[test]
    fn staging_a_downscaled_preview_keeps_full_resolution_source_for_snapshots() {
        let info = CameraInfo::new("test", 0, "Test", "description", "", "index:0");
        let mut tile = CameraTile::new(info, None);
        let (width, height) = (640u32, 360u32);
        tile.apply(CameraSnapshot {
            status: CameraStatus::Streaming,
            frame: Some(Frame::from_bgra(
                width,
                height,
                vec![7u8; width as usize * height as usize * 4],
                30.0,
            )),
            detections: empty_detections(),
            recording: RecordingState::Idle,
            capabilities: None,
            issues: Vec::new(),
            recording_reports: Vec::new(),
        });
        let frame = tile.source_frame.clone().expect("source frame");
        assert_eq!(
            tile.preview
                .prepare_bytes(&frame, tile.frame_revision, 320, 180),
            Some(PreparedPreviewBytes::StagedResized)
        );
        let source = tile.latest_frame().expect("latest frame");
        assert_eq!((source.width, source.height), (width, height));
        assert_eq!(tile.preview.uploaded_revision, None);
    }

    #[test]
    fn labels_need_a_live_stream_and_an_image() {
        assert!(!labels_interactive(&CameraStatus::Connecting, false));
        assert!(!labels_interactive(&CameraStatus::Connecting, true));
        assert!(!labels_interactive(&CameraStatus::Streaming, false));
        assert!(labels_interactive(&CameraStatus::Streaming, true));
        assert!(!labels_interactive(
            &CameraStatus::Error(Issue::error("camera failed", "detail")),
            true
        ));
    }
}
