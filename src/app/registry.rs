//! 相机发现结果与用户启用状态。
//!
//! 这里只做集合/差量计算，不启动采集、不碰 GPUI，方便单元测试。

use std::collections::{BTreeMap, BTreeSet};

use crate::domain::camera::{CameraId, CameraInfo};

/// 一次扫描相对当前已知设备集合的变化。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanDiff {
    pub added: Vec<CameraId>,
    pub updated: Vec<CameraId>,
    pub removed: Vec<CameraId>,
}

/// 已发现相机 + 用户启用状态。
#[derive(Debug, Default)]
pub struct CameraRegistry {
    discovered: BTreeMap<CameraId, CameraInfo>,
    enabled: BTreeSet<CameraId>,
}

impl CameraRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn discovered(&self) -> &BTreeMap<CameraId, CameraInfo> {
        &self.discovered
    }

    pub fn enabled(&self) -> &BTreeSet<CameraId> {
        &self.enabled
    }

    pub fn contains(&self, id: &CameraId) -> bool {
        self.discovered.contains_key(id)
    }

    pub fn is_enabled(&self, id: &CameraId) -> bool {
        self.enabled.contains(id)
    }

    /// 设置启用状态；返回状态是否发生变化。
    pub fn set_enabled(&mut self, id: &CameraId, enabled: bool) -> bool {
        if !self.discovered.contains_key(id) {
            return false;
        }
        if enabled {
            self.enabled.insert(id.clone())
        } else {
            self.enabled.remove(id)
        }
    }

    /// 应用一次扫描结果。
    ///
    /// - 新设备默认启用；
    /// - 已存在设备保留用户启用状态，只更新设备信息；
    /// - 扫描结果中缺失的设备默认移除，但 `keep_missing` 返回 `true` 时保留
    ///   （例如设备短暂枚举失败但仍在正常出流）。
    pub fn apply_scan(
        &mut self,
        infos: Vec<CameraInfo>,
        keep_missing: impl Fn(&CameraId) -> bool,
    ) -> ScanDiff {
        let next: BTreeMap<CameraId, CameraInfo> = infos
            .into_iter()
            .map(|info| (info.id.clone(), info))
            .collect();

        let mut diff = ScanDiff::default();

        for (id, info) in &next {
            match self.discovered.get(id) {
                None => {
                    diff.added.push(id.clone());
                    self.enabled.insert(id.clone());
                }
                Some(existing) if existing != info => diff.updated.push(id.clone()),
                Some(_) => {}
            }
        }

        let missing: Vec<CameraId> = self
            .discovered
            .keys()
            .filter(|id| !next.contains_key(*id))
            .cloned()
            .collect();

        for id in missing {
            if keep_missing(&id) {
                continue;
            }
            diff.removed.push(id.clone());
            self.discovered.remove(&id);
            self.enabled.remove(&id);
        }

        for (id, info) in next {
            self.discovered.insert(id, info);
        }

        diff
    }

    /// 按设备序号排序后的发现列表，用于 UI 选择器。
    pub fn sorted_infos(&self) -> Vec<&CameraInfo> {
        let mut infos: Vec<&CameraInfo> = self.discovered.values().collect();
        infos.sort_by_key(|info| info.index);
        infos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, index: u32) -> CameraInfo {
        CameraInfo::new(
            id,
            index,
            format!("Camera {index}"),
            format!("description {index}"),
            format!("/dev/video{index}"),
            format!("index:{index}"),
        )
    }

    #[test]
    fn newly_discovered_cameras_are_enabled() {
        let mut registry = CameraRegistry::new();
        let diff = registry.apply_scan(vec![info("a", 0), info("b", 1)], |_| false);

        assert_eq!(diff.added.len(), 2);
        assert!(registry.is_enabled(&CameraId::new("a")));
        assert!(registry.is_enabled(&CameraId::new("b")));
        assert_eq!(registry.sorted_infos().len(), 2);
    }

    #[test]
    fn user_disabled_state_survives_rescan() {
        let mut registry = CameraRegistry::new();
        registry.apply_scan(vec![info("a", 0)], |_| false);
        let id = CameraId::new("a");
        assert!(registry.set_enabled(&id, false));

        registry.apply_scan(vec![info("a", 0)], |_| false);
        assert!(!registry.is_enabled(&id));
        assert!(registry.contains(&id));
    }

    #[test]
    fn missing_camera_is_removed_and_disabled() {
        let mut registry = CameraRegistry::new();
        registry.apply_scan(vec![info("a", 0), info("b", 1)], |_| false);

        let diff = registry.apply_scan(vec![info("a", 0)], |_| false);
        assert_eq!(diff.removed, vec![CameraId::new("b")]);
        assert!(!registry.contains(&CameraId::new("b")));
        assert!(!registry.is_enabled(&CameraId::new("b")));
    }

    #[test]
    fn live_camera_can_be_kept_when_enumeration_glitches() {
        let mut registry = CameraRegistry::new();
        registry.apply_scan(vec![info("a", 0)], |_| false);

        let diff = registry.apply_scan(vec![], |id| id == &CameraId::new("a"));
        assert!(diff.removed.is_empty());
        assert!(registry.contains(&CameraId::new("a")));
        assert!(registry.is_enabled(&CameraId::new("a")));
    }

    #[test]
    fn changed_info_is_reported_as_updated() {
        let mut registry = CameraRegistry::new();
        registry.apply_scan(vec![info("a", 0)], |_| false);

        let mut changed = info("a", 0);
        changed.name = "Renamed".to_string();
        let diff = registry.apply_scan(vec![changed.clone()], |_| false);

        assert_eq!(diff.updated, vec![CameraId::new("a")]);
        assert!(diff.added.is_empty());
        assert_eq!(
            registry.discovered().get(&CameraId::new("a")).unwrap().name,
            "Renamed"
        );
    }
}
