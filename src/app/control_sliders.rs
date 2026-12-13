//! 相机数字控制项的滑动条状态。
//!
//! 滑动条由 GPUI Kit 的 `SliderState` 管理；这里只负责在 capabilities 变化时
//! 重建/复用实体，并把用户的释放事件转成相机控制命令。

use std::collections::BTreeMap;

use gpui_kit::AppContext;
use gpui_kit::Context;
use gpui_kit::Entity;
use gpui_kit::component::slider::{SliderEvent, SliderState};

use super::Cam4uApp;
use crate::domain::camera::{CameraCapabilities, CameraId};
use crate::domain::control::{ControlId, ControlKind, ControlValue};

struct ControlSlider {
    entity: Entity<SliderState>,
    /// 上一次同步时驱动报告的值域和当前值。
    signature: SliderSignature,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SliderSignature {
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
    /// 让每个数字控制项都有一个与当前 capabilities 对齐的滑动条。
    ///
    /// 滑动条在用户拖动时自己维护数值；这里只在驱动报告的值域/当前值变化时
    /// 重建对应实体（例如重置、格式切换、或驱动自动改变值）。
    pub(crate) fn sync(
        &mut self,
        device: &CameraId,
        capabilities: Option<&CameraCapabilities>,
        cx: &mut Context<Cam4uApp>,
    ) {
        let controls: Vec<(ControlId, i64, i64, i64, i64)> = capabilities
            .map(|capabilities| {
                capabilities
                    .controls
                    .iter()
                    .filter_map(|control| match control.kind {
                        ControlKind::Integer {
                            min,
                            max,
                            step,
                            value,
                        } => Some((control.id, min, max, step, value)),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();

        let stale: Vec<_> = self
            .sliders
            .keys()
            .filter(|(camera, control)| {
                camera == device && !controls.iter().any(|(id, ..)| id == control)
            })
            .cloned()
            .collect();
        for key in stale {
            self.sliders.remove(&key);
        }

        for (id, min, max, step, value) in controls {
            if min >= max {
                self.sliders.remove(&(device.clone(), id));
                continue;
            }

            let key = (device.clone(), id);
            let signature = SliderSignature {
                min,
                max,
                step,
                value,
            };
            if let Some(existing) = self.sliders.get_mut(&key) {
                if existing.signature == signature {
                    continue;
                }
                let limits_unchanged = existing.signature.min == min
                    && existing.signature.max == max
                    && existing.signature.step == step;
                let slider_value = existing.entity.read(cx).value().end().round() as i64;
                if limits_unchanged && slider_value == value {
                    existing.signature = signature;
                    continue;
                }
            }

            let slider = cx.new(|_| {
                SliderState::new()
                    .min(min as f32)
                    .max(max as f32)
                    .step(step.max(1) as f32)
                    .default_value(value as f32)
            });
            let control_device = device.clone();
            let subscription = cx.subscribe(&slider, move |app, _, event: &SliderEvent, cx| {
                let SliderEvent::Release(value) = event else {
                    return;
                };
                let value = value.end().round() as i64;
                app.set_camera_control(&control_device, id, ControlValue::Integer(value), cx);
            });
            subscription.detach();
            self.sliders.insert(
                key,
                ControlSlider {
                    entity: slider,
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
