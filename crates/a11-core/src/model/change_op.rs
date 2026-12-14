//! 操作类型枚举
//!
//! 取代旧「id 正负编码删除 + 与增量包起点比较判增删」规则：
//! - 旧规则把操作语义塞进 id（id 既是标识又是操作码），语义混淆；
//! - 「增/改」靠与增量包起点比较推断，增量包起点一变（如完整上传归零）判定就翻，脆弱。
//!
//! 现规则：`resource`（id）恒为正、只作资源标识；操作由独立 `op` 字段给出。

use serde::{Deserialize, Serialize};

/// 变更操作类型。
///
/// 线协议与库内均存数字。`0` 保留为非法/默认，不作有效操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ChangeOp {
    /// 增：新资源，首次出现；payload = 整行快照
    Insert = 1,
    /// 改：已存在资源，按 id 覆盖；payload = 整行快照
    Update = 2,
    /// 删：标记资源删除；payload 为空
    Delete = 3,
    /// 修改标记：只改状态/确认位，不动档案主体；payload = 标记数据
    Mark = 4,
}

impl ChangeOp {
    /// 数字 → 操作；`0` 及未知值返回 `None`。
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Insert),
            2 => Some(Self::Update),
            3 => Some(Self::Delete),
            4 => Some(Self::Mark),
            _ => None,
        }
    }

    /// 操作的数字值（1～4）。
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// 是否删除操作。
    pub const fn is_delete(self) -> bool {
        matches!(self, Self::Delete)
    }

    /// 是否修改标记操作。
    pub const fn is_mark(self) -> bool {
        matches!(self, Self::Mark)
    }

    /// 是否携带整行快照（增 / 改）。
    pub const fn carries_snapshot(self) -> bool {
        matches!(self, Self::Insert | Self::Update)
    }
}

// 不实现 Default：0 是非法值，缺省必须显式报错（serde 反序列化只接受 1～4）。

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_values() {
        assert_eq!(ChangeOp::Insert.as_u8(), 1);
        assert_eq!(ChangeOp::Update.as_u8(), 2);
        assert_eq!(ChangeOp::Delete.as_u8(), 3);
        assert_eq!(ChangeOp::Mark.as_u8(), 4);
    }

    #[test]
    fn test_from_u8() {
        assert_eq!(ChangeOp::from_u8(1), Some(ChangeOp::Insert));
        assert_eq!(ChangeOp::from_u8(2), Some(ChangeOp::Update));
        assert_eq!(ChangeOp::from_u8(3), Some(ChangeOp::Delete));
        assert_eq!(ChangeOp::from_u8(4), Some(ChangeOp::Mark));
        assert_eq!(ChangeOp::from_u8(0), None);
        assert_eq!(ChangeOp::from_u8(5), None);
        assert_eq!(ChangeOp::from_u8(255), None);
    }

    #[test]
    fn test_predicates() {
        assert!(ChangeOp::Delete.is_delete());
        assert!(!ChangeOp::Insert.is_delete());
        assert!(ChangeOp::Mark.is_mark());
        assert!(ChangeOp::Insert.carries_snapshot());
        assert!(ChangeOp::Update.carries_snapshot());
        assert!(!ChangeOp::Delete.carries_snapshot());
        assert!(!ChangeOp::Mark.carries_snapshot());
    }

    #[test]
    fn test_serde_roundtrip() {
        for op in [ChangeOp::Insert, ChangeOp::Update, ChangeOp::Delete, ChangeOp::Mark] {
            let j = serde_json::to_string(&op).unwrap();
            let back: ChangeOp = serde_json::from_str(&j).unwrap();
            assert_eq!(back, op);
        }
    }
}
