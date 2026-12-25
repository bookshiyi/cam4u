//! 视觉检测结果的公共类型。

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};

use rust_i18n::t;

/// 归一化坐标点。
///
/// `new` 会裁剪到画面内；内部拟合旋转框时使用 `unclamped` 保留画面外坐标，
/// 由 Canvas 统一裁剪，避免逐点裁剪破坏矩形。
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

    /// 保留画面外的坐标。用于绘制靠近边缘的旋转框，由 Canvas 统一裁剪；
    /// 需要画面内矩形时使用 [`NormalizedRect::clamped`]。
    pub(crate) fn unclamped(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// 相对于画面尺寸的归一化矩形。
///
/// 字段是公开的，约定落在 `0.0..=1.0`；需要保证时调用 [`NormalizedRect::clamped`]。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl NormalizedRect {
    /// 面积（负尺寸按 0 处理）。
    pub fn area(self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// 与另一个矩形的交集面积。
    pub fn intersection_area(self, other: Self) -> f32 {
        let width = (self.x + self.width).min(other.x + other.width) - self.x.max(other.x);
        let height = (self.y + self.height).min(other.y + other.height) - self.y.max(other.y);
        (width.max(0.0)) * (height.max(0.0))
    }

    /// 交集面积 / 较小框面积。
    ///
    /// 用较小框做分母，可以识别“大框里套一条细扫描线”的包含关系；
    /// 两个并排的独立目标交集很小，不会被误合并。
    pub fn overlap_coefficient(self, other: Self) -> f32 {
        let smaller = self.area().min(other.area());
        if smaller <= f32::EPSILON {
            0.0
        } else {
            self.intersection_area(other) / smaller
        }
    }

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
    /// 从上游返回的四角拟合一个真正的旋转矩形。
    ///
    /// 上游给的是四个角点，可能因为透视/扫描线的原因变成平行四边形。
    /// 这里以左右两边（短边）的平均方向作为高度方向，再取垂直方向作为
    /// 宽度方向，保证四条边两两垂直，画出来始终是矩形，而不是平行四边形。
    pub fn from_corners(
        top_left: NormalizedPoint,
        top_right: NormalizedPoint,
        bottom_right: NormalizedPoint,
        bottom_left: NormalizedPoint,
    ) -> Option<Self> {
        let top = sub(top_right, top_left);
        let bottom = sub(bottom_right, bottom_left);
        let left = sub(bottom_left, top_left);
        let right = sub(bottom_right, top_right);

        let width_length = (length(top) + length(bottom)) * 0.5;
        let height_length = (length(left) + length(right)) * 0.5;

        // 左右边方向作为高度方向；退化时用上下边方向补一个垂直方向。
        let (width_dir, height_dir) = if let Some(height_dir) = normalize(add(left, right)) {
            let mut width_dir = (-height_dir.1, height_dir.0);
            if dot(width_dir, add(top, bottom)) < 0.0 {
                width_dir = (-width_dir.0, -width_dir.1);
            }
            (width_dir, height_dir)
        } else {
            let width_dir = normalize(add(top, bottom))?;
            (width_dir, (-width_dir.1, width_dir.0))
        };

        let center = NormalizedPoint::unclamped(
            (top_left.x + top_right.x + bottom_right.x + bottom_left.x) * 0.25,
            (top_left.y + top_right.y + bottom_right.y + bottom_left.y) * 0.25,
        );
        // 1D 条码常常只返回一条扫描线，保留一个最小可见高度，
        // 后续由 vision::refine 根据条纹能量扩展到完整高度。
        let half_width = width_length.max(0.01) * 0.5;
        let half_height = height_length.max(0.01) * 0.5;

        let corner = |x_sign: f32, y_sign: f32| {
            NormalizedPoint::unclamped(
                center.x + width_dir.0 * half_width * x_sign + height_dir.0 * half_height * y_sign,
                center.y + width_dir.1 * half_width * x_sign + height_dir.1 * half_height * y_sign,
            )
        };

        Some(Self {
            top_left: corner(-1.0, -1.0),
            top_right: corner(1.0, -1.0),
            bottom_right: corner(1.0, 1.0),
            bottom_left: corner(-1.0, 1.0),
        })
    }

    pub fn points(self) -> [NormalizedPoint; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }

    /// 四角框中心。
    pub fn center(self) -> NormalizedPoint {
        let points = self.points();
        NormalizedPoint::unclamped(
            (points[0].x + points[1].x + points[2].x + points[3].x) / 4.0,
            (points[0].y + points[1].y + points[2].y + points[3].y) / 4.0,
        )
    }

    /// 点是否落在凸四角框内（含边界）。
    pub fn contains(self, point: NormalizedPoint) -> bool {
        let points = self.points().map(|point| (point.x, point.y));
        convex_quad_contains(&points, point.x, point.y)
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
}

/// 点是否落在同一坐标系下的凸四边形内（含边界）。
///
/// 只做叉积符号判断，因此同样适用于把归一化坐标换成屏幕像素后的标签四角。
pub(crate) fn convex_quad_contains(points: &[(f32, f32); 4], x: f32, y: f32) -> bool {
    let mut positive = false;
    let mut negative = false;
    for index in 0..4 {
        let (ax, ay) = points[index];
        let (bx, by) = points[(index + 1) % 4];
        let cross = (bx - ax) * (y - ay) - (by - ay) * (x - ax);
        if cross > 1e-5 {
            positive = true;
        } else if cross < -1e-5 {
            negative = true;
        }
        if positive && negative {
            return false;
        }
    }
    true
}

pub(crate) fn sub(to: NormalizedPoint, from: NormalizedPoint) -> (f32, f32) {
    (to.x - from.x, to.y - from.y)
}

pub(crate) fn add(left: (f32, f32), right: (f32, f32)) -> (f32, f32) {
    (left.0 + right.0, left.1 + right.1)
}

pub(crate) fn dot(left: (f32, f32), right: (f32, f32)) -> f32 {
    left.0 * right.0 + left.1 * right.1
}

pub(crate) fn length(vector: (f32, f32)) -> f32 {
    (vector.0 * vector.0 + vector.1 * vector.1).sqrt()
}

pub(crate) fn normalize(vector: (f32, f32)) -> Option<(f32, f32)> {
    let length = length(vector);
    (length > 1e-6).then_some((vector.0 / length, vector.1 / length))
}

/// 一个可以单独开关的码制。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ScanFormat {
    Code128 = 0,
    Code39 = 1,
    Code93 = 2,
    Ean13 = 3,
    Ean8 = 4,
    UpcA = 5,
    UpcE = 6,
    Itf = 7,
    Codabar = 8,
    QrCode = 9,
}

impl ScanFormat {
    /// 全部码制，顺序即设置面板里的展示顺序。
    pub const ALL: [ScanFormat; 10] = [
        Self::Code128,
        Self::Code39,
        Self::Code93,
        Self::Ean13,
        Self::Ean8,
        Self::UpcA,
        Self::UpcE,
        Self::Itf,
        Self::Codabar,
        Self::QrCode,
    ];

    /// 一维码；设置面板按这个顺序排成一组。
    pub const BARCODES: [ScanFormat; 9] = [
        Self::Code128,
        Self::Code39,
        Self::Code93,
        Self::Ean13,
        Self::Ean8,
        Self::UpcA,
        Self::UpcE,
        Self::Itf,
        Self::Codabar,
    ];

    /// 条码/二维码的展示名。
    ///
    /// `Code 128` / `EAN` / `UPC` / `ITF` / `Codabar` 是码制专有名称，保持原样，
    /// 不做翻译；只有 QR 使用本地化名称。
    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Code128 => Cow::Borrowed("Code 128"),
            Self::Code39 => Cow::Borrowed("Code 39"),
            Self::Code93 => Cow::Borrowed("Code 93"),
            Self::Ean13 => Cow::Borrowed("EAN-13"),
            Self::Ean8 => Cow::Borrowed("EAN-8"),
            Self::UpcA => Cow::Borrowed("UPC-A"),
            Self::UpcE => Cow::Borrowed("UPC-E"),
            Self::Itf => Cow::Borrowed("ITF"),
            Self::Codabar => Cow::Borrowed("Codabar"),
            Self::QrCode => t!("scan.qr"),
        }
    }

    /// 用作 UI 元素 ID 的稳定短名。
    pub fn key(self) -> &'static str {
        match self {
            Self::Code128 => "code128",
            Self::Code39 => "code39",
            Self::Code93 => "code93",
            Self::Ean13 => "ean13",
            Self::Ean8 => "ean8",
            Self::UpcA => "upca",
            Self::UpcE => "upce",
            Self::Itf => "itf",
            Self::Codabar => "codabar",
            Self::QrCode => "qr",
        }
    }

    const fn bit(self) -> u16 {
        1 << (self as u8)
    }
}

/// 选中要识别的码制集合。
///
/// 这是全局设置，左侧栏的扫码控件会把它同步到所有相机的视觉分析线程。
/// 空集合表示关闭识别，只停止识别和 ROI 绘制，预览、截图、录像不受影响。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanFormats(u16);

impl Default for ScanFormats {
    fn default() -> Self {
        Self::ALL
    }
}

impl ScanFormats {
    pub const NONE: Self = Self(0);
    pub const ALL: Self = Self((1 << ScanFormat::ALL.len()) - 1);
    pub const QR_ONLY: Self = Self(ScanFormat::QrCode.bit());
    pub const BARCODES_ONLY: Self = Self(Self::ALL.0 & !ScanFormat::QrCode.bit());

    pub fn contains(self, format: ScanFormat) -> bool {
        self.0 & format.bit() != 0
    }

    pub fn set(&mut self, format: ScanFormat, enabled: bool) {
        if enabled {
            self.insert(format);
        } else {
            self.remove(format);
        }
    }

    pub fn insert(&mut self, format: ScanFormat) {
        self.0 |= format.bit();
    }

    pub fn remove(&mut self, format: ScanFormat) {
        self.0 &= !format.bit();
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn len(self) -> usize {
        self.0.count_ones() as usize
    }

    /// 按 [`ScanFormat::ALL`] 的顺序遍历已选码制。
    pub fn iter(self) -> impl Iterator<Item = ScanFormat> {
        ScanFormat::ALL
            .into_iter()
            .filter(move |format| self.contains(*format))
    }

    /// 侧栏按钮的摘要文字。
    pub fn summary(self) -> String {
        if self.is_empty() {
            t!("scan.off").to_string()
        } else if self == Self::ALL {
            t!("scan.all").to_string()
        } else if self == Self::QR_ONLY {
            t!("scan.only_qr").to_string()
        } else if self == Self::BARCODES_ONLY {
            t!("scan.only_barcodes").to_string()
        } else if self.len() == 1 {
            self.iter()
                .next()
                .map(|format| format.label().to_string())
                .unwrap_or_default()
        } else {
            t!("scan.items", count = self.len()).to_string()
        }
    }
}

/// 检测结果的类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DetectionKind {
    /// 检测到候选区域，但内容未识别。
    Roi,
    /// 一维条形码。
    Barcode,
    /// 二维码。
    QrCode,
}

/// 共享的空检测结果，避免没有识别结果时反复分配 `Arc<Vec<_>>`。
static EMPTY_DETECTIONS: LazyLock<Arc<Vec<Detection>>> = LazyLock::new(|| Arc::new(Vec::new()));

/// 共享的空检测结果。
pub(crate) fn empty_detections() -> Arc<Vec<Detection>> {
    Arc::clone(&EMPTY_DETECTIONS)
}

/// 一帧画面上的一个检测结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    /// 四角框的轴对齐外接框；无四角信息时用于定位，也用于轴对齐绘制。
    pub rect: NormalizedRect,
    /// 拟合/扩展后的旋转矩形；绘制绿色框时优先使用。
    pub quad: Option<NormalizedQuad>,
    pub kind: DetectionKind,
    /// 上游识别出的具体码制；只有成功解码的检测才有值。
    pub format: Option<ScanFormat>,
    /// 条码/二维码的识别内容，未识别时为 `None`。
    pub payload: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_i18n::t;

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
    fn rect_area_and_intersection_are_geometric() {
        let a = NormalizedRect {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.4,
        };
        let b = NormalizedRect {
            x: 0.25,
            y: 0.2,
            width: 0.5,
            height: 0.4,
        };
        assert!((a.area() - 0.2).abs() < 1e-6);
        assert!((a.intersection_area(b) - 0.25 * 0.2).abs() < 1e-6);
        assert_eq!(
            a.intersection_area(NormalizedRect {
                x: 1.0,
                y: 1.0,
                width: 0.1,
                height: 0.1,
            }),
            0.0
        );
    }

    #[test]
    fn quad_bounding_rect_covers_all_corners() {
        let quad = NormalizedQuad::from_corners(
            NormalizedPoint::new(0.2, 0.1),
            NormalizedPoint::new(0.8, 0.1),
            NormalizedPoint::new(0.8, 0.9),
            NormalizedPoint::new(0.2, 0.9),
        )
        .expect("rectangle");
        let rect = quad.bounding_rect();
        assert!((rect.x - 0.2).abs() < 1e-6);
        assert!((rect.y - 0.1).abs() < 1e-6);
        assert!((rect.width - 0.6).abs() < 1e-6);
        assert!((rect.height - 0.8).abs() < 1e-6);
    }

    #[test]
    fn quad_center_and_contains_work_for_rotated_rectangles() {
        let quad = NormalizedQuad::from_corners(
            NormalizedPoint::new(0.2, 0.2),
            NormalizedPoint::new(0.8, 0.2),
            NormalizedPoint::new(0.8, 0.4),
            NormalizedPoint::new(0.2, 0.4),
        )
        .expect("rectangle");
        let center = quad.center();
        assert!((center.x - 0.5).abs() < 1e-6);
        assert!((center.y - 0.3).abs() < 1e-6);
        assert!(quad.contains(center));
        assert!(!quad.contains(NormalizedPoint::new(0.9, 0.9)));
    }

    #[test]
    fn fitted_quad_is_a_real_rotated_rectangle() {
        // 上游给一个「上下边水平、左右边倾斜」的平行四边形。
        let quad = NormalizedQuad::from_corners(
            NormalizedPoint::new(0.2, 0.3),
            NormalizedPoint::new(0.8, 0.3),
            NormalizedPoint::new(0.7, 0.5),
            NormalizedPoint::new(0.1, 0.5),
        )
        .expect("rotated rectangle");

        let top = sub(quad.top_right, quad.top_left);
        let left = sub(quad.bottom_left, quad.top_left);
        assert!(dot(top, left).abs() < 1e-5, "corners must be right angles");
        assert!(
            (quad.top_right.y - quad.top_left.y).abs() > 1e-5,
            "top edge must be tilted, not horizontal"
        );
    }

    #[test]
    fn single_line_quad_gets_minimum_visible_height() {
        let quad = NormalizedQuad::from_corners(
            NormalizedPoint::new(0.2, 0.5),
            NormalizedPoint::new(0.8, 0.5),
            NormalizedPoint::new(0.8, 0.5),
            NormalizedPoint::new(0.2, 0.5),
        )
        .expect("line box");
        assert!(quad.bounding_rect().height >= 0.009);
    }

    #[test]
    fn clipped_corners_keep_the_quad_but_clamp_the_rect() {
        let quad = NormalizedQuad::from_corners(
            NormalizedPoint::unclamped(0.9, 0.2),
            NormalizedPoint::unclamped(1.1, 0.2),
            NormalizedPoint::unclamped(1.1, 0.4),
            NormalizedPoint::unclamped(0.9, 0.4),
        )
        .expect("edge box");
        assert!(quad.top_right.x > 1.0, "drawing quad should stay unclamped");
        let rect = quad.bounding_rect();
        assert!((rect.x + rect.width - 1.0).abs() < 1e-6);
    }

    #[test]
    fn degenerate_quad_is_invalid() {
        let point = NormalizedPoint::new(0.5, 0.5);
        assert!(NormalizedQuad::from_corners(point, point, point, point).is_none());
    }

    #[test]
    fn scan_formats_default_to_all_and_can_be_toggled() {
        let mut formats = ScanFormats::default();
        assert_eq!(formats, ScanFormats::ALL);
        assert_eq!(formats.len(), ScanFormat::ALL.len());
        assert!(formats.contains(ScanFormat::Code128));
        assert!(formats.contains(ScanFormat::QrCode));

        formats.set(ScanFormat::Code128, false);
        assert!(!formats.contains(ScanFormat::Code128));
        assert_eq!(formats.len(), ScanFormat::ALL.len() - 1);
        assert_eq!(
            formats.summary(),
            t!("scan.items", count = ScanFormat::ALL.len() - 1).to_string()
        );

        formats.set(ScanFormat::Code128, true);
        assert_eq!(formats, ScanFormats::ALL);
        assert_eq!(formats.summary(), t!("scan.all").to_string());
    }

    #[test]
    fn barcode_group_is_all_formats_without_qr() {
        let expected: Vec<_> = ScanFormat::ALL
            .into_iter()
            .filter(|format| *format != ScanFormat::QrCode)
            .collect();
        assert_eq!(ScanFormat::BARCODES.to_vec(), expected);
        assert_eq!(
            ScanFormats::BARCODES_ONLY.iter().collect::<Vec<_>>(),
            expected
        );
        assert!(!ScanFormats::BARCODES_ONLY.contains(ScanFormat::QrCode));
    }

    #[test]
    fn scan_format_presets_have_readable_summaries() {
        assert_eq!(ScanFormats::NONE.summary(), t!("scan.off").to_string());
        assert_eq!(
            ScanFormats::QR_ONLY.summary(),
            t!("scan.only_qr").to_string()
        );
        assert_eq!(
            ScanFormats::BARCODES_ONLY.summary(),
            t!("scan.only_barcodes").to_string()
        );
        assert!(ScanFormats::NONE.is_empty());
        assert!(!ScanFormats::QR_ONLY.contains(ScanFormat::Code128));
        assert!(ScanFormats::BARCODES_ONLY.contains(ScanFormat::Codabar));
        assert!(!ScanFormats::BARCODES_ONLY.contains(ScanFormat::QrCode));

        let only_ean = ScanFormat::Ean13;
        let mut formats = ScanFormats::NONE;
        formats.insert(only_ean);
        assert_eq!(formats.summary(), "EAN-13");
        assert_eq!(formats.iter().collect::<Vec<_>>(), vec![only_ean]);
    }
}
