//! 资源指标的类型、格式化与图表卡片。
//!
//! 单个相机磁贴和顶部「整个应用」汇总栏共用这里的图表样式。

use std::collections::VecDeque;

use gpui_kit::component::chart::LineChart;
use gpui_kit::{AnyElement, Hsla, SharedString, div, prelude::*, px};

use crate::ui::theme;

/// 一个时间点的资源占用。单个相机和应用汇总栏共用。
#[derive(Clone, Copy, Default)]
pub struct MetricsPoint {
    pub fps: f32,
    pub cpu: f32,
    /// 相机磁贴里是进程 GPU 按帧吞吐量分摊的估算值；应用汇总栏是进程 GPU 实际值。
    pub gpu: f32,
    pub ram_bytes: u64,
    /// GPU 数据是否可用；不可用时 UI 显示 `N/A`。
    pub gpu_available: bool,
}

/// 把历史记录转换成图表需要的 `(序号, 值)`。
pub fn chart_data(
    history: &VecDeque<MetricsPoint>,
    value: impl Fn(&MetricsPoint) -> f32,
) -> Vec<(usize, f32)> {
    history
        .iter()
        .enumerate()
        .map(|(index, point)| (index, value(point)))
        .collect()
}

/// 一个指标卡片：标题 + 当前值 + 最近一分钟曲线。
pub fn metric_card(
    id: String,
    title: &str,
    value: String,
    color: Hsla,
    data: Vec<(usize, f32)>,
    domain: Option<(f32, f32)>,
    height: f32,
) -> AnyElement {
    let chart = if data.len() >= 2 {
        let mut chart = LineChart::new(data)
            .id(id)
            .x(|(index, _)| index.to_string())
            .y(|(_, value)| *value)
            .stroke(color)
            .linear()
            .x_axis(false)
            .grid(false)
            .interactive(false)
            .appear(false)
            .y_padding(2.0, 2.0);
        if let Some((min, max)) = domain {
            chart = chart.y_domain(min, max);
        }
        chart.into_any_element()
    } else {
        div().into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme::muted())
                        .truncate()
                        .child(SharedString::from(title.to_string())),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(color)
                        .truncate()
                        .child(SharedString::from(value)),
                ),
        )
        .child(div().h(px(height)).w_full().child(chart))
        .into_any_element()
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let bytes = bytes as f64;

    if bytes >= GIB {
        format!("{:.1} GB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes / KIB)
    } else {
        format!("{} B", bytes as u64)
    }
}

/// 顶部「Application」汇总栏：整个应用的实时值 + 最近一分钟曲线。
pub fn metrics_bar(current: MetricsPoint, history: &VecDeque<MetricsPoint>) -> AnyElement {
    let gpu_value = if current.gpu_available {
        format!("{:.1}%", current.gpu)
    } else {
        "N/A".to_string()
    };

    div()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py_2()
        .border_b_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .gap_1()
                .w(px(112.0))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child("Application"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child("process · last 60 s"),
                ),
        )
        .child(metric_card(
            "all-fps-chart".to_string(),
            "FPS",
            format!("{:.0}", current.fps),
            theme::success().into(),
            chart_data(history, |point| point.fps),
            None,
            42.0,
        ))
        .child(metric_card(
            "all-cpu-chart".to_string(),
            "CPU",
            format!("{:.0}%", current.cpu),
            theme::warning().into(),
            chart_data(history, |point| point.cpu),
            None,
            42.0,
        ))
        .child(metric_card(
            "all-gpu-chart".to_string(),
            "GPU",
            gpu_value,
            theme::qr().into(),
            chart_data(history, |point| point.gpu),
            Some((0.0, 100.0)),
            42.0,
        ))
        .child(metric_card(
            "all-ram-chart".to_string(),
            "RAM",
            format_bytes(current.ram_bytes),
            theme::memory().into(),
            chart_data(history, |point| point.ram_bytes as f32 / 1_048_576.0),
            None,
            42.0,
        ))
        .into_any_element()
}
