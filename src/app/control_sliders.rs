//! 相机控制项的滑动条状态。
//!
//! 滑动条由 GPUI Kit 的 `SliderState` 管理；这里只负责在 capabilities 变化时
//! 重建/复用实体，并把用户的释放事件转成相机控制命令。
//!
//! 整数范围直接按驱动单位滑动；枚举（模式）控件在滑块上使用候选值下标，
//! 释放时再映射回驱动枚举值，因此 macOS 的焦点/曝光/白平衡模式也是横向滑动条，
//! 而不是数字加减按钮。

use std::collections::BTreeMap;

use gpui_kit::AppContext;
use gpui_kit::Context;
use gpui_kit::Entity;
use gpui_kit::component::slider::{SliderEvent, SliderState};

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
    /// 上一次同步时滑动条的值域和值（枚举为下标）。
    signature: SliderSignature,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SliderSignature {
    min: i64,
    max: i64,
    step: i64,
    value: i64,
}

/// 一个控制项对应的滑动条计划。
struct SliderPlan {
    id: ControlId,
    scale: SliderScale,
    min: i64,
    max: i64,
    step: i64,
    value: i64,
}

#[derive(Default)]
pub(crate) struct ControlSliders {
    sliders: BTreeMap<(CameraId, ControlId), ControlSlider>,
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
        }

        for plan in plans {
            let key = (device.clone(), plan.id);
            let signature = SliderSignature {
                min: plan.min,
                max: plan.max,
                step: plan.step,
                value: plan.value,
            };
            if let Some(existing) = self.sliders.get_mut(&key) {
                if existing.scale == plan.scale && existing.signature == signature {
                    continue;
                }
                let limits_unchanged = existing.scale == plan.scale
                    && existing.signature.min == plan.min
                    && existing.signature.max == plan.max
                    && existing.signature.step == plan.step;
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
            let control_device = device.clone();
            let id = plan.id;
            let scale = plan.scale.clone();
            let subscription = cx.subscribe(&slider, move |app, _, event: &SliderEvent, cx| {
                let SliderEvent::Release(value) = event else {
                    return;
                };
                let raw = value.end().round() as i64;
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
            });
            subscription.detach();
            self.sliders.insert(
                key,
                ControlSlider {
                    entity: slider,
                    scale: plan.scale,
                    signature,
                },
            );
        }
    }

    pub(crate) fn remove_camera(&mut self, device: &CameraId) {
        self.sliders.retain(|(camera, _), _| camera != device);
    }

    pub(crate) fn entity(&self, device: &CameraId, id: ControlId) -> Option<Entity<SliderState>> {
        self.sliders
            .get(&(device.clone(), id))
            .map(|slider| slider.entity.clone())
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
        }),
        ControlKind::Enum { value, possible } => {
            let index = possible.iter().position(|item| item == value)?;
            (possible.len() > 1).then_some(SliderPlan {
                id: control.id,
                scale: SliderScale::Enum(possible.clone()),
                min: 0,
                max: possible.len() as i64 - 1,
                step: 1,
                value: index as i64,
            })
        }
        ControlKind::Boolean { .. } => None,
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
        assert!(matches!(plan.scale, SliderScale::Integer));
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
