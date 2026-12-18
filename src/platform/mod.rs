//! 平台/运行时观测能力：CPU、GPU、内存和 UI 帧率。
//!
//! 纯数据类型在 [`crate::domain::metrics`]；这里只保留采样器。

pub(crate) mod app_metrics;
mod metrics;

pub use metrics::{CameraMetrics, init};
