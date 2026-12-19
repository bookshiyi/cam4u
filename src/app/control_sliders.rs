//! 相机控制项的滑动条状态。
//!
//! 滑动条由 GPUI Kit 的 `SliderState` 管理；这里只负责在 capabilities 变化时
//! 重建/复用实体，并把用户的释放事件转成相机控制命令。
//!
//! 整数范围直接按驱动单位滑动；枚举（模式）控件在滑块上使用候选值下标，
//! 释放时再映射回驱动枚举值，因此 macOS 的焦点/曝光/白平衡模式也是横向滑动条，
//! 而不是数字加减按钮。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::{AppContext, Context, Entity, Window};

use super::Cam4uApp;
use crate::domain::camera::{CameraCapabilities, CameraId};
use crate::domain::control::{ControlId, ControlInfo, ControlKind, ControlValue};

/// 滑动条数值空间：整数直接使用驱动值，枚举使用 `possible` 的下标。
#[derive(Clone, PartialEq, Eq)]
enum SliderScale {
    Integer,
    Enum(Vec<i64>),
}

struct ControlSlider {
    entity: Entity<SliderState>,
    scale: SliderScale,
    /// 上一次同步时滑动条的值域、默认值和当前值（枚举为下标）。
    signature: SliderSignature,
    /// 当前是否由鼠标指针交互驱动；键盘/辅助技术步进不做默认值吸附。
    pointer_dragging: Rc<Cell<bool>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SliderSignature {
    min: i64,
    max: i64,
    step: i64,
    value: i64,
    default: Option<i64>,
}

/// 一个控制项对应的滑动条计划。
struct SliderPlan {
    id: ControlId,
    scale: SliderScale,
    min: i64,
    max: i64,
    step: i64,
    value: i64,
    /// 默认值在滑动条数值空间中的位置；没有可用默认值时不做吸附。
    default: Option<i64>,
}

#[derive(Default)]
pub(crate) struct ControlSliders {
    sliders: BTreeMap<(CameraId, ControlId), ControlSlider>,
    /// 拖动时已吸附到默认值、等待延迟写回滑块的请求。
    pending_snaps: BTreeMap<(CameraId, ControlId), i64>,
    /// 是否已经调度了一次延迟写回，避免同一帧重复 defer。
    snap_flush_scheduled: bool,
}

impl ControlSliders {
    /// 让每个可滑动控制项都有一个与当前 capabilities 对齐的滑动条。
    ///
    /// 滑动条在用户拖动时自己维护数值；这里只在驱动报告的值域/当前值变化时
    /// 重建对应实体（例如重置、格式切换、或驱动自动改变值）。
    pub(crate) fn sync(
        &mut self,
        device: &CameraId,
        capabilities: Option<&CameraCapabilities>,
        cx: &mut Context<Cam4uApp>,
    ) {
        let plans: Vec<SliderPlan> = capabilities
            .map(|capabilities| {
                capabilities
                    .controls
                    .iter()
                    .filter_map(slider_plan)
                    .collect()
            })
            .unwrap_or_default();

        let stale: Vec<_> = self
            .sliders
            .keys()
            .filter(|(camera, control)| {
                camera == device && !plans.iter().any(|plan| plan.id == *control)
            })
            .cloned()
            .collect();
        for key in stale {
            self.sliders.remove(&key);
            self.pending_snaps.remove(&key);
        }

        for plan in plans {
            let key = (device.clone(), plan.id);
            let signature = SliderSignature {
                min: plan.min,
                max: plan.max,
                step: plan.step,
                value: plan.value,
                default: plan.default,
            };
            if let Some(existing) = self.sliders.get_mut(&key) {
                if existing.scale == plan.scale && existing.signature == signature {
                    continue;
                }
                let limits_unchanged = existing.scale == plan.scale
                    && existing.signature.min == plan.min
                    && existing.signature.max == plan.max
                    && existing.signature.step == plan.step
                    && existing.signature.default == plan.default;
                if limits_unchanged
                    && existing.entity.read(cx).value().end().round() as i64 == plan.value
                {
                    existing.signature = signature;
                    continue;
                }
            }

            let slider = cx.new(|_| {
                SliderState::new()
                    .min(plan.min as f32)
                    .max(plan.max as f32)
                    .step(plan.step as f32)
                    .default_value(plan.value as f32)
            });
            self.pending_snaps.remove(&key);
            let control_device = device.clone();
            let id = plan.id;
            let scale = plan.scale.clone();
            let default = plan.default;
            let snap_threshold = snap_threshold(&plan);
            let pointer_dragging = Rc::new(Cell::new(false));
            let pointer_for_events = Rc::clone(&pointer_dragging);
            let subscription = cx.subscribe(&slider, move |app, _, event: &SliderEvent, cx| {
                let key = (control_device.clone(), id);
                match event {
                    SliderEvent::Change(value) => {
                        let raw = value.end().round() as i64;
                        let snapped = snap_event_value(
                            raw,
                            default,
                            snap_threshold,
                            pointer_for_events.get(),
                        );
                        if snapped != raw {
                            app.control_sliders.pending_snaps.insert(key, snapped);
                            cx.notify();
                        } else {
                            app.control_sliders.pending_snaps.remove(&key);
                        }
                    }
                    SliderEvent::Release(value) => {
                        let raw = value.end().round() as i64;
                        let snapped = snap_event_value(
                            raw,
                            default,
                            snap_threshold,
                            pointer_for_events.get(),
                        );
                        pointer_for_events.set(false);
                        if snapped != raw {
                            app.control_sliders.pending_snaps.insert(key, snapped);
                        } else {
                            app.control_sliders.pending_snaps.remove(&key);
                        }
                        let raw = snapped;
                        let value = match &scale {
                            SliderScale::Integer => ControlValue::Integer(raw),
                            SliderScale::Enum(possible) => {
                                let Some(value) = possible.get(raw as usize) else {
                                    return;
                                };
                                ControlValue::Enum(*value)
                            }
                        };
                        app.set_camera_control(&control_device, id, value, cx);
                    }
                }
            });
            subscription.detach();
            self.sliders.insert(
                key,
                ControlSlider {
                    entity: slider,
                    scale: plan.scale,
                    signature,
                    pointer_dragging,
                },
            );
        }
    }

    pub(crate) fn remove_camera(&mut self, device: &CameraId) {
        self.sliders.retain(|(camera, _), _| camera != device);
        self.pending_snaps.retain(|(camera, _), _| camera != device);
    }

    /// 把拖动期间吸附到默认值的结果延迟写回滑块实体。
    ///
    /// 不在 `Render::render` 中直接修改子实体，而是通过 `Window::defer` 在渲染结束后
    /// 统一应用；回调执行时再读取最新的 pending 请求，避免应用已经离开吸附区的旧值。
    pub(crate) fn schedule_pending_snaps(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Cam4uApp>,
    ) {
        if self.pending_snaps.is_empty() || self.snap_flush_scheduled {
            return;
        }
        self.snap_flush_scheduled = true;
        let app = cx.entity();
        window.defer(cx, move |window, cx| {
            app.update(cx, |app, cx| {
                app.control_sliders.snap_flush_scheduled = false;
                let snaps = std::mem::take(&mut app.control_sliders.pending_snaps);
                for (key, value) in snaps {
                    let Some(slider) = app.control_sliders.sliders.get(&key) else {
                        continue;
                    };
                    let entity = slider.entity.clone();
                    entity.update(cx, |state, cx| state.set_value(value as f32, window, cx));
                }
            });
        });
    }

    pub(crate) fn entity(&self, device: &CameraId, id: ControlId) -> Option<Entity<SliderState>> {
        self.sliders
            .get(&(device.clone(), id))
            .map(|slider| slider.entity.clone())
    }

    /// 供界面层在指针按下/抬起时维护拖动状态，让键盘步进不参与吸附。
    pub(crate) fn pointer_dragging(
        &self,
        device: &CameraId,
        id: ControlId,
    ) -> Option<Rc<Cell<bool>>> {
        self.sliders
            .get(&(device.clone(), id))
            .map(|slider| Rc::clone(&slider.pointer_dragging))
    }
}

/// 把控制项转换成滑动条计划；无法滑动或是固定值时返回 `None`。
fn slider_plan(control: &ControlInfo) -> Option<SliderPlan> {
    match &control.kind {
        ControlKind::Integer {
            min,
            max,
            step,
            value,
        } => (max > min).then_some(SliderPlan {
            id: control.id,
            scale: SliderScale::Integer,
            min: *min,
            max: *max,
            step: (*step).max(1),
            value: *value,
            default: match control.default {
                ControlValue::Integer(default) => Some(default.clamp(*min, *max)),
                _ => None,
            },
        }),
        ControlKind::Enum { value, possible } => {
            let index = possible.iter().position(|item| item == value)?;
            let default = match control.default {
                ControlValue::Enum(default) => possible
                    .iter()
                    .position(|item| *item == default)
                    .map(|ix| ix as i64),
                _ => None,
            };
            (possible.len() > 1).then_some(SliderPlan {
                id: control.id,
                scale: SliderScale::Enum(possible.clone()),
                min: 0,
                max: possible.len() as i64 - 1,
                step: 1,
                value: index as i64,
                default,
            })
        }
        ControlKind::Boolean { .. } => None,
    }
}

/// 滑动条默认值附近的吸附阈值，单位为滑动条数值。
///
/// 枚举滑块的值本身就是离散下标，吸附会阻止选择默认值相邻的档位，因此保持 0。
fn snap_threshold(plan: &SliderPlan) -> f32 {
    if !matches!(plan.scale, SliderScale::Integer) || plan.default.is_none() {
        return 0.0;
    }
    let range = (plan.max - plan.min) as f32;
    if range <= 0.0 {
        return 0.0;
    }
    let step = plan.step.max(1) as f32;
    // 约 2% 的轨道宽度，至少一个步进；但不超过量程的 1/3，避免小量程无法离开默认值。
    (range * 0.02).max(step).min(range / 3.0)
}

/// 落在默认值吸附范围内时返回默认值，否则保持原值。
fn snap_to_default(raw: i64, default: Option<i64>, threshold: f32) -> i64 {
    match default {
        Some(default) if threshold > 0.0 && raw != default => {
            let distance = (raw - default).abs() as f32;
            if distance <= threshold { default } else { raw }
        }
        _ => raw,
    }
}

/// 只有鼠标拖动产生的数值变化才吸附；键盘和辅助技术步进保持原值。
fn snap_event_value(raw: i64, default: Option<i64>, threshold: f32, pointer_active: bool) -> i64 {
    if pointer_active {
        snap_to_default(raw, default, threshold)
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(kind: ControlKind) -> ControlInfo {
        ControlInfo {
            id: ControlId::Brightness,
            name: "Brightness".to_string(),
            kind,
            default: ControlValue::Integer(0),
        }
    }

    #[test]
    fn fixed_integer_and_boolean_controls_do_not_get_sliders() {
        assert!(
            slider_plan(&control(ControlKind::Integer {
                min: 7,
                max: 7,
                step: 1,
                value: 7,
            }))
            .is_none()
        );
        assert!(slider_plan(&control(ControlKind::Boolean { value: true })).is_none());
    }

    #[test]
    fn integer_step_is_at_least_one() {
        let plan = slider_plan(&control(ControlKind::Integer {
            min: 0,
            max: 10,
            step: 0,
            value: 4,
        }))
        .expect("integer range");
        assert_eq!(plan.step, 1);
        assert_eq!((plan.value, plan.min, plan.max), (4, 0, 10));
        assert_eq!(plan.default, Some(0));
        assert!(matches!(plan.scale, SliderScale::Integer));
    }

    #[test]
    fn integer_controls_snap_near_their_default_without_trapping_small_ranges() {
        let plan = slider_plan(&control(ControlKind::Integer {
            min: 0,
            max: 100,
            step: 1,
            value: 10,
        }))
        .expect("integer range");
        let threshold = snap_threshold(&plan);
        assert!(threshold >= 2.0);
        assert_eq!(snap_to_default(1, plan.default, threshold), 0);
        assert_eq!(snap_to_default(2, plan.default, threshold), 0);
        assert_eq!(snap_to_default(3, plan.default, threshold), 3);

        let tiny = slider_plan(&control(ControlKind::Integer {
            min: 0,
            max: 1,
            step: 1,
            value: 1,
        }))
        .expect("tiny range");
        let threshold = snap_threshold(&tiny);
        assert_eq!(snap_to_default(1, tiny.default, threshold), 1);
    }

    #[test]
    fn keyboard_steps_are_not_snapped_back_to_the_default() {
        let plan = slider_plan(&control(ControlKind::Integer {
            min: 0,
            max: 100,
            step: 1,
            value: 0,
        }))
        .expect("integer range");
        let threshold = snap_threshold(&plan);
        assert_eq!(
            snap_event_value(1, plan.default, threshold, true),
            0,
            "pointer drag near the default snaps"
        );
        assert_eq!(
            snap_event_value(1, plan.default, threshold, false),
            1,
            "keyboard step away from the default must not be trapped"
        );
    }

    #[test]
    fn removing_a_camera_clears_its_pending_snaps() {
        let mut sliders = ControlSliders::default();
        let device = CameraId::new("cam-0");
        let other = CameraId::new("cam-1");
        sliders
            .pending_snaps
            .insert((device.clone(), ControlId::Brightness), 128);
        sliders
            .pending_snaps
            .insert((other.clone(), ControlId::Brightness), 64);

        sliders.remove_camera(&device);

        assert!(!sliders.pending_snaps.keys().any(|(id, _)| *id == device));
        assert!(sliders.pending_snaps.keys().any(|(id, _)| *id == other));
    }

    #[test]
    fn enum_controls_do_not_snap_between_modes() {
        let mut control = control(ControlKind::Enum {
            value: 1,
            possible: vec![0, 1, 2],
        });
        control.default = ControlValue::Enum(0);
        let plan = slider_plan(&control).expect("enum range");
        assert_eq!(plan.default, Some(0));
        assert_eq!(snap_threshold(&plan), 0.0);
        assert_eq!(snap_to_default(1, plan.default, snap_threshold(&plan)), 1);
    }

    #[test]
    fn enum_slider_uses_indices_for_non_contiguous_values() {
        let plan = slider_plan(&control(ControlKind::Enum {
            value: 3,
            possible: vec![1, 3],
        }))
        .expect("enum range");
        assert_eq!((plan.value, plan.min, plan.max), (1, 0, 1));
        assert!(matches!(&plan.scale, SliderScale::Enum(values) if values == &vec![1, 3]));
    }

    #[test]
    fn single_or_unknown_enum_values_do_not_get_sliders() {
        assert!(
            slider_plan(&control(ControlKind::Enum {
                value: 1,
                possible: vec![1],
            }))
            .is_none()
        );
        assert!(
            slider_plan(&control(ControlKind::Enum {
                value: 9,
                possible: vec![1, 3],
            }))
            .is_none()
        );
    }
}
