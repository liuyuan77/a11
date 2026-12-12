//! 原始变更
//!
//! 块内的净变化项。操作类型由独立 `op` 字段给出（见 [`ChangeOp`]）：
//!
//! - `resource` 恒为正、只作资源标识；
//! - `op` 给出增 / 改 / 删 / 修改标记；
//! - `payload` 为整行快照（增删改）或标记数据（Mark），删除时为空。
//!
//! 取代旧「id 正负编码删除 + 与块起点比较判增删」规则。

use serde::{Deserialize, Serialize};

use crate::principal::ResourceId;

use crate::model::ChangeOp;

// ============================================================
// RawChange
// ============================================================

/// 原始变更（块内的净变化项）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawChange {
    /// 操作类型（1 增 / 2 改 / 3 删 / 4 修改标记）
    pub op: ChangeOp,
    /// 资源标识（恒为正，不再承载操作语义）
    pub resource: ResourceId,
    /// 数据（增/改 = 整行快照；Mark = 标记数据；删 = 空）
    pub payload: Vec<u8>,
}

impl RawChange {
    /// 增：新资源，首次出现。
    pub fn insert(resource: ResourceId, payload: Vec<u8>) -> Self {
        Self { op: ChangeOp::Insert, resource, payload }
    }

    /// 改：已存在资源，按 id 覆盖。
    pub fn update(resource: ResourceId, payload: Vec<u8>) -> Self {
        Self { op: ChangeOp::Update, resource, payload }
    }

    /// 删：标记资源删除，payload 为空。
    pub fn delete(resource: ResourceId) -> Self {
        Self { op: ChangeOp::Delete, resource, payload: Vec::new() }
    }

    /// 修改标记：只改状态/确认位，不动档案主体。
    pub fn mark(resource: ResourceId, payload: Vec<u8>) -> Self {
        Self { op: ChangeOp::Mark, resource, payload }
    }

    /// 兼容旧调用：消息同步场景里每条消息都是新资源，等价于 `insert`。
    pub fn alive(resource: ResourceId, payload: Vec<u8>) -> Self {
        debug_assert!(
            !resource.is_delete(),
            "RawChange::alive: resource must be positive"
        );
        Self::insert(resource, payload)
    }

    /// 兼容旧调用：等价于 `delete`（新 API 见 [`RawChange::delete`]）。
    pub fn deleted(resource: ResourceId) -> Self {
        Self::delete(resource)
    }

    /// 是否删除标记。
    pub const fn is_delete(&self) -> bool {
        self.op.is_delete()
    }

    /// 是否修改标记。
    pub const fn is_mark(&self) -> bool {
        self.op.is_mark()
    }

    /// 资源 id（恒为正）。
    pub const fn abs_id(&self) -> i64 {
        self.resource.abs()
    }
}

// ============================================================
// 集合工具：Vec<RawChange> 直接作为载荷值类型，不再需要包装类型
// ============================================================

/// 规范化变更列表：按 `abs_id` 去重（后者覆盖前者）+ 升序排列。
///
/// 这是原包装类型的不变量逻辑，现在直接作用于 `Vec<RawChange>`：
/// 同一资源在一段区间内只保留最后一次净变化（画了又删只剩删、删了又画只剩画）。
pub fn normalize_changes(v: Vec<RawChange>) -> Vec<RawChange> {
    use std::collections::BTreeMap;
    let mut map: BTreeMap<i64, RawChange> = BTreeMap::new();
    for c in v {
        map.insert(c.abs_id(), c);
    }
    map.into_values().collect()
}

/// 按 `abs_id` 查找（列表须已规范化升序）。
pub fn find_change<'a>(v: &'a [RawChange], abs_id: i64) -> Option<&'a RawChange> {
    v.binary_search_by_key(&abs_id, |c| c.abs_id())
        .ok()
        .map(|i| &v[i])
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::TimeId;
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }

    #[test]
    fn test_insert() {
        let c = RawChange::insert(rid(100), vec![1, 2, 3]);
        assert_eq!(c.op, ChangeOp::Insert);
        assert!(!c.is_delete());
        assert_eq!(c.abs_id(), 100);
        assert_eq!(c.resource.as_i64(), 100);
        assert_eq!(c.payload, vec![1, 2, 3]);
    }

    #[test]
    fn test_update() {
        let c = RawChange::update(rid(100), vec![9]);
        assert_eq!(c.op, ChangeOp::Update);
        assert!(!c.is_delete());
        assert_eq!(c.abs_id(), 100);
    }

    #[test]
    fn test_delete() {
        let c = RawChange::delete(rid(100));
        assert_eq!(c.op, ChangeOp::Delete);
        assert!(c.is_delete());
        assert_eq!(c.abs_id(), 100);
        // id 恒为正，不再靠负数表示删除
        assert_eq!(c.resource.as_i64(), 100);
        assert!(c.payload.is_empty());
    }

    #[test]
    fn test_mark() {
        let c = RawChange::mark(rid(100), vec![7]);
        assert_eq!(c.op, ChangeOp::Mark);
        assert!(c.is_mark());
        assert!(!c.is_delete());
        assert_eq!(c.payload, vec![7]);
    }

    #[test]
    fn test_compat_aliases() {
        let a = RawChange::alive(rid(100), vec![1]);
        assert_eq!(a.op, ChangeOp::Insert);
        let d = RawChange::deleted(rid(100));
        assert_eq!(d.op, ChangeOp::Delete);
        assert_eq!(d.abs_id(), 100);
    }

    #[test]
    fn test_normalize_changes_dedup_and_sort() {
        let v = vec![
            RawChange::insert(rid(300), vec![3]),
            RawChange::insert(rid(100), vec![1]),
            RawChange::update(rid(300), vec![9]),
        ];
        let n = super::normalize_changes(v);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].abs_id(), 100);
        assert_eq!(n[1].abs_id(), 300);
        assert_eq!(n[1].payload, vec![9], "同 id 后者覆盖");
        assert_eq!(find_change(&n, 300).unwrap().payload, vec![9]);
        assert!(find_change(&n, 999).is_none());
    }

    #[test]
    fn test_serde_roundtrip() {
        for c in [
            RawChange::insert(rid(100), vec![1]),
            RawChange::update(rid(101), vec![2]),
            RawChange::delete(rid(102)),
            RawChange::mark(rid(103), vec![4]),
        ] {
            let j = serde_json::to_string(&c).unwrap();
            let back: RawChange = serde_json::from_str(&j).unwrap();
            assert_eq!(back.op, c.op);
            assert_eq!(back.abs_id(), c.abs_id());
            assert_eq!(back.payload, c.payload);
        }
    }
}
