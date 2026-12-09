//! 视觉检测结果的公共类型。

/// 相对于画面尺寸的归一化点，坐标范围是 `0.0..=1.0`。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

impl NormalizedPoint {
    pub fn new(x: f32, y: f32) -> Self {
        Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        }
    }
}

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

/// 有方向的四角框。顺序为左上、右上、右下、左下。
///
/// 条码/二维码不一定横平竖直，上游检测器返回的角点可以直接用于绘制
/// 跟随物品角度的旋转框。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedQuad {
    pub top_left: NormalizedPoint,
    pub top_right: NormalizedPoint,
    pub bottom_right: NormalizedPoint,
    pub bottom_left: NormalizedPoint,
}

impl NormalizedQuad {
    pub fn new(
        top_left: NormalizedPoint,
        top_right: NormalizedPoint,
        bottom_right: NormalizedPoint,
        bottom_left: NormalizedPoint,
    ) -> Self {
        Self {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    pub fn points(self) -> [NormalizedPoint; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }

    pub fn bounding_rect(self) -> NormalizedRect {
        let points = self.points();
        let min_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::INFINITY, f32::min);
        let max_x = points
            .iter()
            .map(|point| point.x)
            .fold(f32::NEG_INFINITY, f32::max);
        let min_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::INFINITY, f32::min);
        let max_y = points
            .iter()
            .map(|point| point.y)
            .fold(f32::NEG_INFINITY, f32::max);
        NormalizedRect {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
        .clamped()
    }

    /// 面积过小/四点重合时视为无效框，避免给错误结果画一个点。
    pub fn is_valid(self) -> bool {
        let rect = self.bounding_rect();
        rect.width > 0.001 && rect.height > 0.001
    }
}

/// 检测结果的类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectionKind {
    /// 检测到候选区域，但内容未识别。
    Roi,
    /// 一维条形码。
    Barcode,
    /// 二维码。
    QrCode,
}

/// 一帧画面上的一个检测结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    /// 轴对齐外接框，主要用于文字定位和兜底绘制。
    pub rect: NormalizedRect,
    /// 上游检测器返回的四角框；绘制旋转框时优先使用。
    pub quad: Option<NormalizedQuad>,
    pub kind: DetectionKind,
    /// 条码/二维码的识别内容，未识别时为 `None`。
    pub payload: Option<String>,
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

    #[test]
    fn clamped_rect_never_exceeds_frame() {
        let rect = NormalizedRect {
            x: 1.0,
            y: 1.0,
            width: 1.0,
            height: 1.0,
        }
        .clamped();
        assert_eq!(rect.x, 1.0);
        assert_eq!(rect.y, 1.0);
        assert_eq!(rect.width, 0.0);
        assert_eq!(rect.height, 0.0);
    }

    #[test]
    fn quad_bounding_rect_covers_all_corners() {
        let quad = NormalizedQuad::new(
            NormalizedPoint::new(0.2, 0.1),
            NormalizedPoint::new(0.8, 0.2),
            NormalizedPoint::new(0.7, 0.9),
            NormalizedPoint::new(0.1, 0.8),
        );
        let rect = quad.bounding_rect();
        assert!((rect.x - 0.1).abs() < 1e-6);
        assert!((rect.y - 0.1).abs() < 1e-6);
        assert!((rect.width - 0.7).abs() < 1e-6);
        assert!((rect.height - 0.8).abs() < 1e-6);
        assert!(quad.is_valid());
    }

    #[test]
    fn degenerate_quad_is_invalid() {
        let point = NormalizedPoint::new(0.5, 0.5);
        let quad = NormalizedQuad::new(point, point, point, point);
        assert!(!quad.is_valid());
    }
}
