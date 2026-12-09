//! 视觉分析相关的公共类型。
//!
//! 当前阶段只做预览，采集线程会把 `detections` 留空。
//! 后续接入 ROI / 条形码 / 二维码时，在这一层增加检测器，
//! 把检测结果填进 [`crate::camera::Frame::detections`]，UI 会自动绘制叠加框。

/// 相对于画面尺寸的归一化矩形，所有字段范围都是 `0.0..=1.0`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl NormalizedRect {
    /// 裁剪到画面范围内。
    pub fn clamped(self) -> Self {
        let x = self.x.clamp(0.0, 1.0);
        let y = self.y.clamp(0.0, 1.0);
        let width = self.width.clamp(0.0, 1.0 - x);
        let height = self.height.clamp(0.0, 1.0 - y);
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// 检测结果的类型，决定叠加框的配色。
///
/// 当前阶段只做预览，还没有检测器构造这些值；保留给后续 ROI/条码管线。
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectionKind {
    /// 用户配置的感兴趣区域。
    Roi,
    /// 一维条形码。
    Barcode,
    /// 二维码。
    QrCode,
}

/// 一帧画面上的一个检测结果。
#[derive(Clone, Debug)]
pub struct Detection {
    /// 在画面中的位置（归一化坐标）。
    pub rect: NormalizedRect,
    pub kind: DetectionKind,
    /// 条码/二维码的识别内容，其他类型为 `None`。
    pub payload: Option<String>,
}

/// 帧分析入口。
///
/// 当前阶段只做预览，直接返回空结果。后续接入 ROI / 条形码 / 二维码时，
/// 在这里完成灰度化、ROI 裁剪和识别，并把结果返回给采集线程；
/// 结果会随 `Frame::detections` 自动进入 UI 叠加层。
pub fn analyze(_frame: &crate::camera::Frame) -> Vec<Detection> {
    // TODO(roi): 按 ROI 裁剪 → 灰度化 → 条码/二维码识别。
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_rect_is_clamped_to_frame() {
        let rect = NormalizedRect {
            x: 0.8,
            y: -0.2,
            width: 0.5,
            height: 0.4,
        }
        .clamped();

        assert!((rect.x - 0.8).abs() < 1e-6);
        assert_eq!(rect.y, 0.0);
        assert!((rect.width - 0.2).abs() < 1e-6);
        assert_eq!(rect.height, 0.4);
    }
}
