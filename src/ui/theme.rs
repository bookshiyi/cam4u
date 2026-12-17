//! 应用配色与布局常量。

use gpui_kit::{Rgba, rgb};

pub fn window_bg() -> Rgba {
    rgb(0x0b0f14)
}

pub fn surface() -> Rgba {
    rgb(0x121822)
}

pub fn border() -> Rgba {
    rgb(0x243040)
}

pub fn text() -> Rgba {
    rgb(0xe6edf3)
}

pub fn muted() -> Rgba {
    rgb(0x8493a5)
}

pub fn success() -> Rgba {
    rgb(0x3ddc97)
}

pub fn warning() -> Rgba {
    rgb(0xffb020)
}

pub fn danger() -> Rgba {
    rgb(0xff6b6b)
}

pub fn qr() -> Rgba {
    rgb(0x35d0ff)
}

pub fn memory() -> Rgba {
    rgb(0xa78bfa)
}

pub const RADIUS: f32 = 10.0;
/// 相机画布与窗口边缘/侧栏的间距，比侧栏内部间距更紧凑。
pub const CAMERA_PADDING: f32 = 6.0;
/// 相机磁贴之间的间距；半间距加在 cell 内侧，保证网格紧凑但仍可区分。
pub const TILE_GAP: f32 = 6.0;
/// 右侧相机设置栏宽度；布局计算和设置栏本身共用。
pub const SETTINGS_WIDTH: f32 = 300.0;
