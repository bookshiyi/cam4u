//! 扫码结果的共享模型与物理目标跟踪。
//!
//! JSONL 扫码日志、出站 Webhook 和本机测试服务共用这里的 [`ScanEvent`]；
//! 去重由 [`ScanTracker`] 统一完成：按相机 + 物理目标维护状态，同一目标
//! 持续可见（包括移动、短暂无法解码退化成黄框 ROI）时不会再次产出一条新扫码。

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::domain::camera::CameraId;
use crate::domain::detection::{Detection, DetectionKind, NormalizedRect, ScanFormat};

/// 同一目标离开画面多久后再次出现才视为新的一条。
pub const DEDUP_WINDOW: Duration = Duration::from_secs(2);

/// 重叠面积 / 较小框面积达到该值即认为两个框指向同一目标。
///
/// 一维码的 ROI 候选常是一条细扫描线，被完整条码框包含时这个比值接近 1，
/// 比普通 IoU 更适合“细框套在大框里”的情况。
const MIN_OVERLAP: f32 = 0.1;

/// 没有重叠时允许的最大中心距离（归一化画面单位）。
const MAX_CENTER_DISTANCE: f32 = 0.25;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScanKey {
    camera: CameraId,
    kind: DetectionKind,
    format: Option<ScanFormat>,
    payload: String,
}

impl ScanKey {
    fn new(camera: &CameraId, detection: &Detection, payload: &str) -> Self {
        Self {
            camera: camera.clone(),
            kind: detection.kind,
            format: detection.format,
            payload: payload.to_string(),
        }
    }

    /// 从检测结果构造去重键；未解码、空内容或 ROI 候选返回 `None`。
    pub fn from_detection(camera: &CameraId, detection: &Detection) -> Option<Self> {
        let payload = detection.payload.as_deref()?;
        // 只把 trim 用于过滤空内容；原始内容（可能带对业务有意义的空格/换行）
        // 原样写入并参与去重。
        if payload.trim().is_empty() || detection.kind == DetectionKind::Roi {
            return None;
        }
        Some(Self::new(camera, detection, payload))
    }

    /// 构造对应的 v1 扫码事件；时间由调用方格式化，保持领域层不依赖时区实现。
    pub fn event(&self, camera_name: &str, time: String) -> ScanEvent {
        let format = self.format.map_or_else(
            || {
                if self.kind == DetectionKind::QrCode {
                    "qr"
                } else {
                    "barcode"
                }
            },
            ScanFormat::key,
        );
        ScanEvent {
            v: 1,
            time,
            camera_id: self.camera.as_str().to_string(),
            camera: camera_name.to_string(),
            format: format.to_string(),
            payload: self.payload.clone(),
            image: None,
        }
    }
}

/// 扫码事件 v1：扫码日志、Webhook 请求体与测试服务共用同一 schema。
///
/// 除可选 `image` 外，字段必须完整；解析端不再接受缺字段的“最简事件”。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanEvent {
    pub v: u32,
    pub time: String,
    pub camera_id: String,
    pub camera: String,
    pub format: String,
    pub payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ScanImage>,
}

/// 可选附带的完整相机画面（PNG 的 base64）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanImage {
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub data_base64: String,
}

impl ScanEvent {
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).expect("scan event serializes to JSON")
    }

    pub fn from_json_slice(bytes: &[u8]) -> Result<Self, String> {
        let event: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if event.v != 1 {
            return Err(format!("unsupported scan event version {}", event.v));
        }
        Ok(event)
    }
}

/// 一个持续可见的物理目标。
///
/// 已解码后记住身份和最近一次看到的框；黄框（ROI）只刷新位置和时间，
/// 不改变身份。
struct Target {
    identity: ScanKey,
    rect: NormalizedRect,
    last_seen: Instant,
    /// 最近一次以「已解码」状态被看到的时间；用于同分时优先续命刚解码过的目标。
    last_decoded: Instant,
    /// 本次快照是否已经匹配过已解码结果，保证同一帧内一对一分配。
    touched: bool,
}

fn center(rect: NormalizedRect) -> (f32, f32) {
    (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5)
}

fn overlap_coefficient(left: NormalizedRect, right: NormalizedRect) -> f32 {
    let smaller = left.area().min(right.area());
    if smaller <= f32::EPSILON {
        return 0.0;
    }
    left.intersection_area(right) / smaller
}

/// 两个框属于同一目标的空间得分；越相关得分越高，明显不相关返回 `None`。
fn match_score(left: NormalizedRect, right: NormalizedRect) -> Option<f32> {
    let overlap = overlap_coefficient(left, right);
    if overlap >= MIN_OVERLAP {
        return Some(1.0 + overlap);
    }
    let (left_x, left_y) = center(left);
    let (right_x, right_y) = center(right);
    let distance = ((left_x - right_x).powi(2) + (left_y - right_y).powi(2)).sqrt();
    (distance <= MAX_CENTER_DISTANCE).then(|| 1.0 - distance / MAX_CENTER_DISTANCE)
}

/// 按「相机 + 物理目标」跟踪扫码状态，作为扫码事件的唯一生产者。
///
/// 每个目标记住已解码身份、最近一次框和最近观察时间：
/// - 已解码结果按 identity + 空间匹配刷新已有目标，不会重复产出事件；
/// - 黄框（ROI）按空间一对一匹配刷新已有目标，让目标在无法解码时保持存活；
/// - 超过窗口没有检测到的目标自动清理。
pub struct ScanTracker {
    window: Duration,
    targets: Vec<Target>,
}

impl ScanTracker {
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            targets: Vec::new(),
        }
    }

    pub fn clear(&mut self) {
        self.targets.clear();
    }

    fn begin_snapshot(&mut self, now: Instant) {
        let window = self.window;
        self.targets
            .retain(|target| now.saturating_duration_since(target.last_seen) < window);
        for target in &mut self.targets {
            target.touched = false;
        }
    }

    /// 已解码检测命中已有目标时刷新位置/时间并返回 `true`。
    ///
    /// 同一帧内优先匹配还没被本帧解码结果占用过的目标；如果只匹配到本帧已经
    /// 刷新过的目标，说明是同一目标的重复检测（例如同帧重复结果），直接去重。
    fn refresh_decoded(&mut self, key: &ScanKey, rect: NormalizedRect, now: Instant) -> bool {
        let mut best: Option<(usize, f32)> = None;
        let mut matched_touched = false;
        for (index, target) in self.targets.iter().enumerate() {
            if &target.identity != key {
                continue;
            }
            let Some(score) = match_score(target.rect, rect) else {
                continue;
            };
            if target.touched {
                matched_touched = true;
                continue;
            }
            if best.is_none_or(|(_, best_score)| score > best_score) {
                best = Some((index, score));
            }
        }
        let Some((index, _)) = best else {
            return matched_touched;
        };
        let target = &mut self.targets[index];
        target.rect = rect;
        target.last_seen = now;
        target.last_decoded = now;
        target.touched = true;
        true
    }

    /// 新解码出一个目标时，清掉与它**实际重叠**、但当前帧里并没有同时出现的旧身份目标。
    ///
    /// 例如 A 离开后 B 在同一位置只以黄框存在：黄框能暂时续命 A（无法区分），
    /// 但 B 一旦解码成功，就必须把 A 替换掉，否则两个重叠目标会一直争抢黄框。
    /// 只按重叠判断，避免误删旁边仅距离较近、本帧恰好短暂丢框的独立目标。
    fn retire_conflicting(
        &mut self,
        key: &ScanKey,
        rect: NormalizedRect,
        detections: &[Detection],
    ) {
        self.targets.retain(|target| {
            if &target.identity == key
                || target.identity.camera != key.camera
                || overlap_coefficient(target.rect, rect) < MIN_OVERLAP
            {
                return true;
            }
            // 该身份也在当前快照里且仍在旧位置附近解码出来，或者旧目标位置
            // 当前仍有独立黄框，说明它可能仍是独立可见的目标，保留。
            detections.iter().any(|detection| {
                if detection.kind == DetectionKind::Roi {
                    // 与新目标实际重叠的 ROI 更可能是新目标自己的候选框，不算旧目标独立可见。
                    if overlap_coefficient(rect, detection.rect) >= MIN_OVERLAP {
                        return false;
                    }
                    return match_score(target.rect, detection.rect).is_some();
                }
                match_score(target.rect, detection.rect).is_some()
                    && detection.kind == target.identity.kind
                    && detection.format == target.identity.format
                    && detection.payload.as_deref() == Some(target.identity.payload.as_str())
            })
        });
    }

    fn add(&mut self, identity: ScanKey, rect: NormalizedRect, now: Instant) {
        self.targets.push(Target {
            identity,
            rect,
            last_seen: now,
            last_decoded: now,
            // 本帧刚被解码结果创建，同帧的 ROI 不应再覆盖它的框。
            touched: true,
        });
    }

    /// 用未解码候选（黄框）续命已有目标；按得分从高到低一对一分配。
    fn refresh_with_rois(&mut self, camera: &CameraId, detections: &[Detection], now: Instant) {
        if !self
            .targets
            .iter()
            .any(|target| &target.identity.camera == camera)
        {
            return;
        }
        let rois: Vec<NormalizedRect> = detections
            .iter()
            .filter(|detection| detection.kind == DetectionKind::Roi)
            .map(|detection| detection.rect)
            .collect();
        if rois.is_empty() {
            return;
        }

        // 收集所有候选并全局按得分降序分配，避免检测顺序导致 ROI 抢走别的目标。
        let mut candidates: Vec<(f32, Instant, usize, usize)> = Vec::new();
        for (roi_index, roi) in rois.iter().enumerate() {
            for (target_index, target) in self.targets.iter().enumerate() {
                if &target.identity.camera != camera || target.touched {
                    continue;
                }
                if let Some(score) = match_score(target.rect, *roi) {
                    candidates.push((score, target.last_decoded, roi_index, target_index));
                }
            }
        }
        candidates.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| right.1.cmp(&left.1))
        });

        let mut used_rois = vec![false; rois.len()];
        let mut used_targets = vec![false; self.targets.len()];
        for (_, _, roi_index, target_index) in candidates {
            if used_rois[roi_index] || used_targets[target_index] {
                continue;
            }
            used_rois[roi_index] = true;
            used_targets[target_index] = true;
            let target = &mut self.targets[target_index];
            target.rect = rois[roi_index];
            target.last_seen = now;
        }
    }

    /// 观察一帧里的全部检测（含黄框 ROI），返回本帧新出现的已解码目标。
    ///
    /// 必须先处理已解码结果再处理黄框：已解码结果负责新建/刷新目标并产出
    /// 新事件，黄框只续命已有目标。空切片只做过期清理。
    pub fn observe(
        &mut self,
        camera: &CameraId,
        detections: &[Detection],
        now: Instant,
    ) -> Vec<ScanKey> {
        self.begin_snapshot(now);

        let mut new_targets = Vec::new();
        for detection in detections {
            let Some(key) = ScanKey::from_detection(camera, detection) else {
                continue;
            };
            // 同一物理目标（相同身份 + 空间匹配）持续可见：只刷新位置/时间。
            if self.refresh_decoded(&key, detection.rect, now) {
                // 已跟踪目标移动到旧身份目标位置时，也要退役被覆盖的旧目标。
                self.retire_conflicting(&key, detection.rect, detections);
                continue;
            }
            // 新身份解码成功：替换同位置未被本帧同时看到的旧目标。
            self.retire_conflicting(&key, detection.rect, detections);
            self.add(key.clone(), detection.rect, now);
            new_targets.push(key);
        }

        // 黄框不产生事件，只按空间一对一刷新已有目标，避免黄框期间目标超时。
        self.refresh_with_rois(camera, detections, now);
        new_targets
    }

    /// 当前仍活跃、属于指定相机的已解码目标；用于消费者重新启用时重放。
    ///
    /// 会按传入的 `now` 清理过期目标，因此调用前不必强制先 `observe`。
    pub fn active_decoded(&mut self, camera: &CameraId, now: Instant) -> Vec<ScanKey> {
        let window = self.window;
        self.targets
            .retain(|target| now.saturating_duration_since(target.last_seen) < window);
        self.targets
            .iter()
            .filter(|target| &target.identity.camera == camera)
            .map(|target| target.identity.clone())
            .collect()
    }

    /// 相机被移除时清掉它的目标，避免同一 `CameraId` 重新出现时误用旧状态。
    pub fn remove_camera(&mut self, camera: &CameraId) {
        self.targets
            .retain(|target| &target.identity.camera != camera);
    }

    /// 当前仍可能持续可见的目标数量；用于验证过期清理与身份替换。
    #[cfg(test)]
    fn len(&self) -> usize {
        self.targets.len()
    }
}

#[cfg(test)]
mod tests;
