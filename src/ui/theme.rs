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

pub fn border_live() -> Rgba {
    rgb(0x2f5f4a)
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
pub const GAP: f32 = 12.0;
/// 右侧相机设置栏宽度；布局计算和设置栏本身共用。
pub const SETTINGS_WIDTH: f32 = 380.0;
