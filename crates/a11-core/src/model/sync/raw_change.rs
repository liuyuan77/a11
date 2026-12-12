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
    /// 消息同步场景：每条消息都是新资源，等价于 Insert。
    pub fn alive(resource: ResourceId, payload: Vec<u8>) -> Self {
        Self { op: ChangeOp::Insert, resource, payload }
    }

    /// 资源 id（恒为正）。
    pub const fn abs_id(&self) -> i64 {
        self.resource.as_i64()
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

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::Id;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(Id::from_raw(v))
    }

    fn mk(op: ChangeOp, id: i64, payload: Vec<u8>) -> RawChange {
        RawChange { op, resource: rid(id), payload }
    }

    #[test]
    fn test_alive_is_insert() {
        let c = RawChange::alive(rid(100), vec![1, 2, 3]);
        assert_eq!(c.op, ChangeOp::Insert);
        assert_eq!(c.abs_id(), 100);
        assert_eq!(c.resource.as_i64(), 100);
        assert_eq!(c.payload, vec![1, 2, 3]);
    }

    #[test]
    fn test_delete_op_keeps_positive_id() {
        let c = mk(ChangeOp::Delete, 100, vec![]);
        assert_eq!(c.op, ChangeOp::Delete);
        assert_eq!(c.abs_id(), 100); // id 恒为正，不靠负数表示删除
        assert!(c.payload.is_empty());
    }

    #[test]
    fn test_normalize_changes_dedup_and_sort() {
        let v = vec![
            mk(ChangeOp::Insert, 300, vec![3]),
            mk(ChangeOp::Insert, 100, vec![1]),
            mk(ChangeOp::Update, 300, vec![9]),
        ];
        let n = normalize_changes(v);
        assert_eq!(n.len(), 2);
        assert_eq!(n[0].abs_id(), 100);
        assert_eq!(n[1].abs_id(), 300);
        assert_eq!(n[1].payload, vec![9], "同 id 后者覆盖");
    }

    #[test]
    fn test_serde_roundtrip() {
        for c in [
            mk(ChangeOp::Insert, 100, vec![1]),
            mk(ChangeOp::Update, 101, vec![2]),
            mk(ChangeOp::Delete, 102, vec![]),
            mk(ChangeOp::Mark, 103, vec![4]),
        ] {
            let j = serde_json::to_string(&c).unwrap();
            let back: RawChange = serde_json::from_str(&j).unwrap();
            assert_eq!(back.op, c.op);
            assert_eq!(back.abs_id(), c.abs_id());
            assert_eq!(back.payload, c.payload);
        }
    }
}
