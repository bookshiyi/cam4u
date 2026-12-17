//! 相机控制项（亮度、对比度、曝光等）的领域模型。

use rust_i18n::t;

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
    /// 驱动报告的默认值，供设置页重置使用。
    pub default: ControlValue,
}

impl ControlId {
    /// 所有已知控制项；新增变体时必须同步这里，标签 key 测试依赖它。
    pub const ALL: [Self; 15] = [
        Self::Brightness,
        Self::Contrast,
        Self::Hue,
        Self::Saturation,
        Self::Sharpness,
        Self::Gamma,
        Self::WhiteBalance,
        Self::BacklightComp,
        Self::Gain,
        Self::Pan,
        Self::Tilt,
        Self::Zoom,
        Self::Exposure,
        Self::Iris,
        Self::Focus,
    ];

    /// 常见控制项的翻译 key；未知控制项回退到驱动名称。
    pub fn label_key(self) -> Option<&'static str> {
        match self {
            Self::Brightness => Some("control.brightness"),
            Self::Contrast => Some("control.contrast"),
            Self::Hue => Some("control.hue"),
            Self::Saturation => Some("control.saturation"),
            Self::Sharpness => Some("control.sharpness"),
            Self::Gamma => Some("control.gamma"),
            Self::WhiteBalance => Some("control.white_balance"),
            Self::BacklightComp => Some("control.backlight_comp"),
            Self::Gain => Some("control.gain"),
            Self::Pan => Some("control.pan"),
            Self::Tilt => Some("control.tilt"),
            Self::Zoom => Some("control.zoom"),
            Self::Exposure => Some("control.exposure"),
            Self::Iris => Some("control.iris"),
            Self::Focus => Some("control.focus"),
            Self::Other(_) => None,
        }
    }
}

/// 驱动名称到翻译 key 的映射。
///
/// 同一个 [`ControlId`] 在不同后端可能代表不同含义（macOS 的 `Gamma` 实际是
/// 曝光时间，Linux 的 `Zoom` 只对应相对变焦），所以优先按驱动名称识别更具体
/// 的控制项；名称只保留 ASCII 字母和数字并转小写后匹配。
const DRIVER_KEYS: &[(&str, &str)] = &[
    ("exposureiso", "control.exposure_iso"),
    ("exposureduration", "control.exposure_duration"),
    ("exposuremode", "control.exposure_mode"),
    ("exposurebiastarget", "control.exposure_bias"),
    ("exposurefacedriven", "control.exposure_face_driven"),
    ("exposureauto", "control.exposure_auto"),
    // 部分驱动把 V4L2_CID_EXPOSURE_AUTO 命名为 "Auto Exposure"。
    ("autoexposure", "control.exposure_auto"),
    ("autoexposuremode", "control.exposure_auto"),
    ("exposureautopriority", "control.exposure_auto_priority"),
    // V4L2_CID_EXPOSURE_AUTO_PRIORITY 的内核名称是 "Exposure, Dynamic Framerate"。
    (
        "exposuredynamicframerate",
        "control.exposure_dynamic_framerate",
    ),
    ("dynamicframerate", "control.exposure_dynamic_framerate"),
    ("exposureabsolute", "control.exposure_absolute"),
    ("exposure", "control.exposure"),
    ("exposurepointofinterest", "control.exposure_point"),
    ("exposuremetering", "control.exposure_metering"),
    ("exposuremeteringmode", "control.exposure_metering"),
    ("focusmode", "control.focus_mode"),
    ("focusmanuallensposition", "control.focus_lens_position"),
    ("focusabsolute", "control.focus_absolute"),
    ("focusrelative", "control.focus_relative"),
    ("focusautomatic", "control.focus_auto"),
    // V4L2_CID_FOCUS_AUTO 的内核名称是 "Focus, Auto"。
    ("focusauto", "control.focus_auto"),
    ("autofocus", "control.focus_auto"),
    ("focusautomaticcontinuous", "control.focus_auto_continuous"),
    ("focuspointofinterest", "control.focus_point"),
    // V4L2_CID_HUE_AUTO（"Hue, Automatic"）与 V4L2_CID_AUTOGAIN（"Gain, Automatic"）。
    ("hueautomatic", "control.hue_auto"),
    ("gainautomatic", "control.gain_auto"),
    ("whitebalancemode", "control.white_balance_mode"),
    (
        "whitebalancetemperature",
        "control.white_balance_temperature",
    ),
    ("whitebalanceautomatic", "control.white_balance_auto"),
    ("whitebalancegain", "control.white_balance_gain"),
    ("lowlightcompensation", "control.low_light_compensation"),
    ("lensaperture", "control.lens_aperture"),
    ("torchmode", "control.torch_mode"),
    ("distortioncorrection", "control.distortion_correction"),
    ("powerlinefrequency", "control.power_line_frequency"),
    ("zoomabsolute", "control.zoom_absolute"),
    ("zoomrelative", "control.zoom_relative"),
    ("panabsolute", "control.pan_absolute"),
    ("panrelative", "control.pan_relative"),
    ("tiltabsolute", "control.tilt_absolute"),
    ("tiltrelative", "control.tilt_relative"),
    ("irisabsolute", "control.iris_absolute"),
    ("irisrelative", "control.iris_relative"),
];

/// 归一化驱动控制项名称：`White Balance, Automatic` → `whitebalanceautomatic`。
fn normalize_driver_name(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

impl ControlInfo {
    /// 当前控制项的翻译 key；先看驱动名称，再回退到稳定 id。
    pub fn label_key(&self) -> Option<&'static str> {
        let normalized = normalize_driver_name(&self.name);
        DRIVER_KEYS
            .iter()
            .find(|(driver, _)| *driver == normalized)
            .map(|(_, key)| *key)
            .or_else(|| self.id.label_key())
    }

    pub fn label(&self) -> String {
        self.label_key()
            .map(|key| t!(key).to_string())
            .unwrap_or_else(|| self.name.clone())
    }

    /// 信息按钮的提示文案；未知驱动名称也能给出当前语言的解释。
    pub fn description(&self) -> String {
        if let Some(key) = self.label_key() {
            let description_key = format!("{key}_desc");
            let text = t!(&description_key).to_string();
            // 缺失的 key 会被 rust-i18n 原样返回；此时回退到通用说明。
            if !text.contains(&description_key) {
                return text;
            }
        }
        t!("control.driver_specific_desc", name = self.name).to_string()
    }

    pub fn value_label(&self) -> String {
        match &self.kind {
            ControlKind::Integer { value, .. } => self.integer_value_label(*value),
            ControlKind::Boolean { value } => {
                if *value {
                    t!("control.on").to_string()
                } else {
                    t!("control.off").to_string()
                }
            }
            ControlKind::Enum { value, .. } => self.enum_value_label(*value),
        }
    }

    /// 整数控制项的显示值；已知的菜单式控制项（如电源频率）显示名称。
    pub fn integer_value_label(&self, value: i64) -> String {
        if let Some("control.power_line_frequency") = self.label_key() {
            let label = match value {
                0 => Some(t!("control.mode_disabled").to_string()),
                1 => Some(t!("control.mode_50hz").to_string()),
                2 => Some(t!("control.mode_60hz").to_string()),
                3 => Some(t!("control.mode_auto").to_string()),
                _ => None,
            };
            if let Some(label) = label {
                return label;
            }
        }
        value.to_string()
    }

    /// 枚举控制项的模式名称（焦点/曝光/白平衡/补光灯）；未知值显示为“模式 N”。
    pub fn enum_value_label(&self, value: i64) -> String {
        self.enum_value_key(value)
            .map(|key| t!(key).to_string())
            .unwrap_or_else(|| t!("control.mode_value", value = value).to_string())
    }

    fn enum_value_key(&self, value: i64) -> Option<&'static str> {
        match self.label_key()? {
            "control.focus_mode" => match value {
                0 => Some("control.mode_locked"),
                1 => Some("control.mode_auto"),
                2 => Some("control.mode_continuous"),
                _ => None,
            },
            "control.exposure_mode" => match value {
                0 => Some("control.mode_locked"),
                1 => Some("control.mode_auto"),
                2 => Some("control.mode_continuous"),
                3 => Some("control.mode_custom"),
                _ => None,
            },
            "control.white_balance_mode" => match value {
                0 => Some("control.mode_locked"),
                1 => Some("control.mode_auto"),
                2 => Some("control.mode_continuous"),
                _ => None,
            },
            "control.torch_mode" => match value {
                0 => Some("control.mode_off"),
                1 => Some("control.mode_on"),
                2 => Some("control.mode_auto"),
                _ => None,
            },
            _ => None,
        }
    }

    /// 基于当前值计算向前/向后一步的新值。
    ///
    /// 设置面板已经改用滑动条，这里保留给需要单步调整的调用方和领域测试。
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
    use rust_i18n::t;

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

    fn other_control(name: &str) -> ControlInfo {
        ControlInfo {
            id: ControlId::Other(0),
            name: name.to_string(),
            kind: ControlKind::Boolean { value: true },
            default: ControlValue::Boolean(true),
        }
    }

    fn named_control(id: ControlId, name: &str) -> ControlInfo {
        ControlInfo {
            id,
            name: name.to_string(),
            kind: ControlKind::Boolean { value: true },
            default: ControlValue::Boolean(true),
        }
    }

    fn assert_translated(key: &str) {
        for locale in ["en", "zh-CN"] {
            let text = t!(key, locale = locale).to_string();
            assert!(!text.contains(key), "missing {key} for {locale}");

            let description_key = format!("{key}_desc");
            let text = t!(&description_key, locale = locale).to_string();
            assert!(
                !text.contains(&description_key),
                "missing {description_key} for {locale}"
            );
        }
    }

    #[test]
    fn driver_names_take_precedence_over_misleading_ids() {
        assert_eq!(
            named_control(ControlId::Gamma, "ExposureDuration").label_key(),
            Some("control.exposure_duration")
        );
        assert_eq!(
            named_control(ControlId::Zoom, "Zoom, Absolute").label_key(),
            Some("control.zoom_absolute")
        );
        assert_eq!(
            named_control(ControlId::Brightness, "Brightness").label_key(),
            Some("control.brightness")
        );
    }

    #[test]
    fn driver_names_map_to_localized_controls() {
        assert_eq!(
            other_control("TorchMode").label_key(),
            Some("control.torch_mode")
        );
        assert_eq!(
            other_control("DistortionCorrection").label_key(),
            Some("control.distortion_correction")
        );
        assert_eq!(
            other_control("White Balance, Automatic").label_key(),
            Some("control.white_balance_auto")
        );
        assert_eq!(
            other_control("Power Line Frequency").label_key(),
            Some("control.power_line_frequency")
        );
        assert_eq!(
            other_control("Zoom, Absolute").label_key(),
            Some("control.zoom_absolute")
        );
        assert_eq!(
            other_control("ExposureISO").label_key(),
            Some("control.exposure_iso")
        );
        assert_eq!(
            other_control("Auto Exposure").label_key(),
            Some("control.exposure_auto")
        );
        assert_eq!(
            other_control("Exposure, Dynamic Framerate").label_key(),
            Some("control.exposure_dynamic_framerate")
        );
        assert_eq!(
            other_control("Focus, Auto").label_key(),
            Some("control.focus_auto")
        );
        assert_eq!(
            other_control("Hue, Automatic").label_key(),
            Some("control.hue_auto")
        );
        assert_eq!(
            other_control("Gain, Automatic").label_key(),
            Some("control.gain_auto")
        );
        assert_eq!(
            other_control("Exposure, Metering Mode").label_key(),
            Some("control.exposure_metering")
        );
    }

    #[test]
    fn dynamic_framerate_uses_a_specific_tooltip() {
        assert_eq!(
            other_control("Exposure, Dynamic Framerate").description(),
            t!("control.exposure_dynamic_framerate_desc").to_string()
        );
    }

    #[test]
    fn every_driver_key_has_labels_and_descriptions_in_both_locales() {
        for (driver, key) in DRIVER_KEYS {
            let control = other_control(driver);
            assert_eq!(control.label_key(), Some(*key), "driver {driver}");
            assert_translated(key);
        }
    }

    #[test]
    fn every_control_id_has_labels_and_descriptions_in_both_locales() {
        for id in ControlId::ALL {
            let control = named_control(id, "unrecognized-driver-name");
            let key = control.label_key().expect("known control id");
            assert_eq!(Some(key), id.label_key());
            assert_translated(key);
        }
    }

    #[test]
    fn enum_values_use_localized_mode_names() {
        let mut control = other_control("TorchMode");
        control.kind = ControlKind::Enum {
            value: 1,
            possible: vec![0, 1, 2],
        };
        assert_eq!(control.value_label(), t!("control.mode_on").to_string());
        assert_eq!(
            control.enum_value_label(2),
            t!("control.mode_auto").to_string()
        );
        assert_eq!(
            control.enum_value_label(9),
            t!("control.mode_value", value = 9).to_string()
        );
    }

    #[test]
    fn power_line_frequency_values_use_localized_names() {
        let mut control = named_control(ControlId::Other(1), "Power Line Frequency");
        control.kind = ControlKind::Integer {
            min: 0,
            max: 3,
            step: 1,
            value: 1,
        };

        assert_eq!(control.value_label(), t!("control.mode_50hz").to_string());
        assert_eq!(
            control.integer_value_label(0),
            t!("control.mode_disabled").to_string()
        );
        assert_eq!(
            control.integer_value_label(2),
            t!("control.mode_60hz").to_string()
        );
        assert_eq!(control.integer_value_label(9), "9");
    }

    #[test]
    fn known_controls_have_localized_labels() {
        assert_eq!(
            ControlId::Brightness.label_key(),
            Some("control.brightness")
        );
        assert_eq!(ControlId::Exposure.label_key(), Some("control.exposure"));
        assert_eq!(ControlId::Other(1).label_key(), None);
        assert_eq!(
            integer(100, 0, 255, 1).label(),
            t!("control.brightness").to_string()
        );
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
        assert_eq!(control.value_label(), t!("control.on").to_string());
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
