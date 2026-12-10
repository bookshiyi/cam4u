//! 相机控制项（亮度、对比度、曝光等）的领域模型。

use std::fmt;

/// 相机控制项的稳定标识。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ControlId {
    Brightness,
    Contrast,
    Hue,
    Saturation,
    Sharpness,
    Gamma,
    WhiteBalance,
    BacklightComp,
    Gain,
    Pan,
    Tilt,
    Zoom,
    Exposure,
    Iris,
    Focus,
    Other(u128),
}

impl fmt::Display for ControlId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

/// 写入相机的一个控制值。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlValue {
    Integer(i64),
    Boolean(bool),
    Enum(i64),
}

/// 控制项可调节的值域。
#[derive(Clone, Debug, PartialEq)]
pub enum ControlKind {
    Integer {
        min: i64,
        max: i64,
        step: i64,
        value: i64,
    },
    Boolean {
        value: bool,
    },
    Enum {
        value: i64,
        possible: Vec<i64>,
    },
}

/// 一个可调节的相机控制项。
#[derive(Clone, Debug, PartialEq)]
pub struct ControlInfo {
    pub id: ControlId,
    pub name: String,
    pub kind: ControlKind,
    /// 驱动报告的默认值，供设置页 Reset 使用。
    pub default: ControlValue,
}

impl ControlInfo {
    pub fn value_label(&self) -> String {
        match &self.kind {
            ControlKind::Integer { value, .. } => value.to_string(),
            ControlKind::Boolean { value } => {
                if *value {
                    "On".to_string()
                } else {
                    "Off".to_string()
                }
            }
            ControlKind::Enum { value, .. } => value.to_string(),
        }
    }

    pub fn can_step(&self) -> bool {
        matches!(
            self.kind,
            ControlKind::Integer { .. } | ControlKind::Enum { .. }
        )
    }

    /// 基于当前值计算向前/向后一步的新值。
    ///
    /// 整数会裁剪到 `[min, max]`，枚举会在候选值之间循环；
    /// 如果当前枚举值不在候选列表中，则返回 `None`，避免把错误值写回相机。
    pub fn adjust(&self, forward: bool) -> Option<ControlValue> {
        match &self.kind {
            ControlKind::Integer {
                min,
                max,
                step,
                value,
            } => {
                let delta = if forward { *step } else { -*step };
                Some(ControlValue::Integer(
                    value.saturating_add(delta).clamp(*min, *max),
                ))
            }
            ControlKind::Boolean { value } => Some(ControlValue::Boolean(!value)),
            ControlKind::Enum { value, possible } => {
                if possible.is_empty() {
                    return None;
                }
                let index = possible.iter().position(|item| item == value)?;
                let next = if forward {
                    (index + 1) % possible.len()
                } else {
                    (index + possible.len() - 1) % possible.len()
                };
                Some(ControlValue::Enum(possible[next]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn integer(value: i64, min: i64, max: i64, step: i64) -> ControlInfo {
        ControlInfo {
            id: ControlId::Brightness,
            name: "Brightness".to_string(),
            kind: ControlKind::Integer {
                min,
                max,
                step,
                value,
            },
            default: ControlValue::Integer(100),
        }
    }

    #[test]
    fn integer_adjustment_is_clamped() {
        let control = integer(250, 0, 255, 10);
        assert_eq!(
            control.adjust(true),
            Some(ControlValue::Integer(255)),
            "upper bound must not be exceeded"
        );

        let control = integer(5, 0, 255, 10);
        assert_eq!(control.adjust(false), Some(ControlValue::Integer(0)));
    }

    #[test]
    fn boolean_toggles() {
        let control = ControlInfo {
            id: ControlId::WhiteBalance,
            name: "White balance".to_string(),
            kind: ControlKind::Boolean { value: true },
            default: ControlValue::Boolean(true),
        };
        assert_eq!(control.adjust(true), Some(ControlValue::Boolean(false)));
        assert_eq!(control.value_label(), "On");
        assert!(!control.can_step());
    }

    #[test]
    fn enum_wraps_around() {
        let control = ControlInfo {
            id: ControlId::Exposure,
            name: "Exposure".to_string(),
            kind: ControlKind::Enum {
                value: 1,
                possible: vec![1, 2, 3],
            },
            default: ControlValue::Enum(1),
        };
        assert_eq!(control.adjust(true), Some(ControlValue::Enum(2)));
        assert_eq!(control.adjust(false), Some(ControlValue::Enum(3)));

        let last = ControlInfo {
            kind: ControlKind::Enum {
                value: 3,
                possible: vec![1, 2, 3],
            },
            ..control
        };
        assert_eq!(last.adjust(true), Some(ControlValue::Enum(1)));
    }

    #[test]
    fn unknown_enum_value_is_rejected() {
        let control = ControlInfo {
            id: ControlId::Exposure,
            name: "Exposure".to_string(),
            kind: ControlKind::Enum {
                value: 99,
                possible: vec![1, 2, 3],
            },
            default: ControlValue::Enum(1),
        };
        assert_eq!(control.adjust(true), None);
    }
}
