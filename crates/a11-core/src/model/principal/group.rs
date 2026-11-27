//! id/group.rs
//!
//! 组：部门 / 项目
//!
//! 组的 `id` 是 `Id<OFFSET_MS>`（kind = Group），时区由泛型 `OFFSET_MS` 保证。

use serde::{Deserialize, Serialize};

use crate::id::Id;
use crate::time::Timezone;

// ============================================================
// 北京时间别名
// ============================================================

/// 北京时间组
pub type BeijingGroup = Group<{ Timezone::BEIJING }>;

// ============================================================
// Group
// ============================================================

/// 组（部门 / 项目）
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Group<const OFFSET_MS: i64> {
    /// 主键（kind = Group，time 是创建时刻）
    pub id: Id<OFFSET_MS>,
    /// 名称
    pub name: String,
}

impl<const OFFSET_MS: i64> Group<OFFSET_MS> {
    /// 构造
    pub const fn new(id: Id<OFFSET_MS>, name: String) -> Self {
        Self { id, name }
    }

    /// 取 id
    pub const fn id(&self) -> Id<OFFSET_MS> {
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

    const U: i64 = Timezone::BEIJING;

    fn make_group(time: i64, name: &str) -> Group<U> {
        let id = TimeId::<U>::new(time).to_id(IdKind::Group);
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
        let id = TimeId::<U>::new(1000).to_id(IdKind::Group);
        let a: BeijingGroup = BeijingGroup::new(id, "技术部".to_string());
        let b: Group<U> = Group::new(id, "技术部".to_string());
        assert_eq!(a, b);
    }

    #[test]
    fn test_serialize() {
        let g = make_group(1000, "技术部");
        let json = serde_json::to_string(&g).unwrap();
        let back: Group<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, g);
    }

    #[test]
    fn test_serialize_layout() {
        let g = make_group(1000, "技术部");
        let json = serde_json::to_string(&g).unwrap();
        // id 是 transparent i64，name 是字符串
        let expected = format!(
            r#"{{"id":{},"name":"技术部"}}"#,
            g.id().as_i64()
        );
        assert_eq!(json, expected);
    }
}