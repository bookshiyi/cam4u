//! 资源指标的类型、格式化与图表卡片。
//!
//! 单个相机磁贴和左侧栏底部「应用资源」栏共用这里的图表样式。

use gpui_kit::component::chart::LineChart;
use gpui_kit::{AnyElement, Hsla, SharedString, div, prelude::*, px};
use rust_i18n::t;

use crate::ui::theme;

use crate::platform::{FrameStats, MetricsHistory, MetricsPoint};
use crate::util::{BYTES_PER_MIB, format_bytes};

/// 指标卡片的展示属性。
struct MetricCard {
    id: String,
    title: &'static str,
    value: String,
    color: Hsla,
    domain: Option<(f32, f32)>,
    height: f32,
}

/// 一个指标卡片：标题 + 当前值 + 最近一分钟曲线。
///
/// 直接把历史迭代器交给 `LineChart`，不再先生成中间 `Vec`；x 轴关闭时也让
/// x 访问器返回静态空串，避免每个数据点分配一个 `String`。
fn metric_card(
    card: MetricCard,
    history: &MetricsHistory,
    value_of: impl Fn(&MetricsPoint) -> f32,
) -> AnyElement {
    let MetricCard {
        id,
        title,
        value,
        color,
        domain,
        height,
    } = card;

    let chart = if history.len() >= 2 {
        let mut chart = LineChart::new(
            history
                .iter()
                .enumerate()
                .map(|(index, point)| (index, value_of(point))),
        )
        .id(id)
        .x(|_| "")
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
                        .child(SharedString::from(title)),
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

/// GPU 文本：不可用时显示 `N/A`，估算值加 `~` 前缀。
pub(crate) fn format_gpu(value: f32, available: bool, estimated: bool) -> String {
    if !available {
        "N/A".to_string()
    } else if estimated {
        format!("~{value:.1}%")
    } else {
        format!("{value:.1}%")
    }
}

/// FPS / CPU / GPU / RAM 四张指标卡，供相机磁贴和应用汇总栏共用。
fn metric_cards(
    id_prefix: &str,
    current: MetricsPoint,
    history: &MetricsHistory,
    height: f32,
    cpu_domain: Option<(f32, f32)>,
    gpu_label: String,
) -> [AnyElement; 4] {
    [
        metric_card(
            MetricCard {
                id: format!("{id_prefix}-fps-chart"),
                title: "FPS",
                value: format!("{:.0}", current.fps),
                color: theme::success().into(),
                domain: None,
                height,
            },
            history,
            |point| point.fps,
        ),
        metric_card(
            MetricCard {
                id: format!("{id_prefix}-cpu-chart"),
                title: "CPU",
                value: format!("{:.0}%", current.cpu),
                color: theme::warning().into(),
                domain: cpu_domain,
                height,
            },
            history,
            |point| point.cpu,
        ),
        metric_card(
            MetricCard {
                id: format!("{id_prefix}-gpu-chart"),
                title: "GPU",
                value: gpu_label,
                color: theme::qr().into(),
                domain: Some((0.0, 100.0)),
                height,
            },
            history,
            |point| point.gpu,
        ),
        metric_card(
            MetricCard {
                id: format!("{id_prefix}-ram-chart"),
                title: "RAM",
                value: format_bytes(current.ram_bytes),
                color: theme::memory().into(),
                domain: None,
                height,
            },
            history,
            |point| (point.ram_bytes as f64 / BYTES_PER_MIB) as f32,
        ),
    ]
}

/// 相机磁贴底部：四张卡横向排列。
pub(crate) fn metrics_row(
    id_prefix: &str,
    current: MetricsPoint,
    history: &MetricsHistory,
    height: f32,
    gpu_label: String,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        // 单相机 CPU 上限约为单线程 100%，固定纵轴避免空闲抖动被放大。
        .children(metric_cards(
            id_prefix,
            current,
            history,
            height,
            Some((0.0, 100.0)),
            gpu_label,
        ))
        .into_any_element()
}

/// 左侧栏底部「应用资源」汇总栏：整个应用的实时值 + 最近一分钟曲线。
pub(crate) fn metrics_column(
    current: MetricsPoint,
    history: &MetricsHistory,
    frame: Option<FrameStats>,
) -> AnyElement {
    let gpu_label = format_gpu(current.gpu, current.gpu_available, false);
    div()
        .flex()
        .flex_col()
        .gap_3()
        .w_full()
        .min_w_0()
        .child(
            div()
                .flex_none()
                .text_xs()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme::muted())
                .child(t!("metrics.app_resources").to_string()),
        )
        // 应用 CPU 是多线程总和，可能超过 100%，因此使用自适应纵轴。
        .children(metric_cards("all", current, history, 42.0, None, gpu_label))
        .when_some(frame, |element, frame| element.child(frame_row(frame)))
        .into_any_element()
}

/// 帧耗时：平均 draw 时间 + 各阶段拆分，和资源曲线放在同一个面板里。
fn frame_row(frame: FrameStats) -> AnyElement {
    let draw_color: Hsla = if frame.late_frames > 0 {
        theme::warning().into()
    } else {
        theme::success().into()
    };
    let layout = format!("{:.1}", frame.avg_layout_ms());
    let prepaint = format!("{:.1}", frame.avg_prepaint_ms());
    let paint = format!("{:.1}", frame.avg_paint_ms());
    let max = format!("{:.1}", frame.max_draw_ms());

    div()
        .flex()
        .flex_col()
        .gap_1()
        .w_full()
        .min_w_0()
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
                        .child(t!("metrics.frame").to_string()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(draw_color)
                        .child(format!("{:.1} ms", frame.avg_draw_ms())),
                ),
        )
        .child(
            div().text_xs().text_color(theme::muted()).truncate().child(
                t!(
                    "metrics.phases",
                    layout = layout,
                    prepaint = prepaint,
                    paint = paint
                )
                .to_string(),
            ),
        )
        .child(
            div().text_xs().text_color(theme::muted()).truncate().child(
                t!(
                    "metrics.max_late",
                    max = max,
                    late = frame.late_frames,
                    frames = frame.frames
                )
                .to_string(),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_labels_distinguish_unavailable_estimates_and_actuals() {
        assert_eq!(format_gpu(0.0, false, false), "N/A");
        assert_eq!(format_gpu(0.0, false, true), "N/A");
        assert_eq!(format_gpu(3.25, true, false), "3.2%");
        assert_eq!(format_gpu(3.25, true, true), "~3.2%");
    }

    #[test]
    fn bytes_use_binary_units() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.0 GB");
    }
}
