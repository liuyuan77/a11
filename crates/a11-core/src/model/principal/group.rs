//! id/group.rs
//!
//! 组：部门 / 项目
//!
//! 组的 `id` 是 `Id`（kind = Group），时区固定为默认。

use serde::{Deserialize, Serialize};

use crate::id::Id;

// ============================================================
// 北京时间别名
// ============================================================

/// 北京时间组
pub use crate::system::SystemGroup;

// ============================================================
// Group
// ============================================================

/// 组（部门 / 项目）
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Group {
    /// 主键（kind = Group，time 是创建时刻）
    pub id: Id,
    /// 名称
    pub name: String,
}

impl Group {
    /// 构造
    pub const fn new(id: Id, name: String) -> Self {
        Self { id, name }
    }

    /// 取 id
    pub const fn id(&self) -> Id {
        self.id
    }

    /// 取名称
    pub fn name(&self) -> &str {
        &self.name
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{IdKind, TimeId};

    fn make_group(time: i64, name: &str) -> Group {
        let id = TimeId::new(time).to_id(IdKind::Group);
        Group::new(id, name.to_string())
    }

    #[test]
    fn test_new() {
        let g = make_group(1000, "技术部");
        assert_eq!(g.id().kind(), Some(IdKind::Group));
        assert_eq!(g.id().time().as_i64(), 1000);
        assert_eq!(g.name(), "技术部");
    }

    #[test]
    fn test_beijing_alias() {
        let id = TimeId::new(1000).to_id(IdKind::Group);
        let a: SystemGroup = SystemGroup::new(id, "技术部".to_string());
        let b: Group = Group::new(id, "技术部".to_string());
        assert_eq!(a, b);
    }

    #[test]
    fn test_serialize() {
        let g = make_group(1000, "技术部");
        let json = serde_json::to_string(&g).unwrap();
        let back: Group = serde_json::from_str(&json).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn test_serialize_layout() {
        let g = make_group(1000, "技术部");
        let json = serde_json::to_string(&g).unwrap();
        // id 线上为 base64 字符串，name 是字符串
        let expected = format!(
            r#"{{"id":"{}","name":"技术部"}}"#,
            crate::id::wire_encode(g.id().as_i64())
        );
        assert_eq!(json, expected);
    }
}