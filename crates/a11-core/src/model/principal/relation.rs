//! id/relation.rs
//!
//! 层级关系
//!
//! 一条 `Relation` 表示"子节点属于某父节点"。
//!
//! 支持多父：一个节点可以有多条 Relation（parent 不同），构成有向无环图。
//!
//! 用途：
//!
//! - 树遍历（`parents_of` / `children_of`）
//! - 权限继承（`is_descendant`）
//! - 组织结构（部门树、项目成员）
//!
//! # 语义推断
//!
//! `edge_kind` 不单独存，靠 `id.kind()` 推断：
//!
//! ```text
//! id.kind() == User   → 用户属于组（membership）
//! id.kind() == Group  → 子组属于父组（hierarchy）
//! ```

use serde::{Deserialize, Serialize};

use crate::id::{Id,IdKind};

// ============================================================
// 北京时间别名
// ============================================================

/// 北京时间层级关系
pub use crate::system::SystemRelation;

// ============================================================
// Relation
// ============================================================

/// 层级关系：`id` 的父节点是 `parent`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Relation<const OFFSET_MS: i64> {
    /// 子节点（用户或组）
    pub id: Id<OFFSET_MS>,
    /// 父节点（组）
    pub parent: Id<OFFSET_MS>,
}

impl<const OFFSET_MS: i64> Relation<OFFSET_MS> {
    /// 构造
    pub const fn new(id: Id<OFFSET_MS>, parent: Id<OFFSET_MS>) -> Self {
        Self { id, parent }
    }

    /// 取子节点
    pub const fn id(&self) -> Id<OFFSET_MS> {
        self.id
    }

    /// 取父节点
    pub const fn parent(&self) -> Id<OFFSET_MS> {
        self.parent
    }

    /// 语义类型（靠 `id.kind()` 推断）
    ///
    /// - `User` → 成员归属
    /// - `Group` → 组层级
    /// - 其它 → 非法
    pub fn kind(self) -> Option<RelationKind> {
        match self.id.kind()? {
            IdKind::User => Some(RelationKind::Membership),
            IdKind::Group => Some(RelationKind::Hierarchy),
            _ => None,
        }
    }

    /// 合法性校验
    ///
    /// - `id` 必须是 User 或 Group
    /// - `parent` 必须是 Group
    pub fn is_valid(self) -> bool {
        let id_ok = matches!(self.id.kind(), Some(IdKind::User) | Some(IdKind::Group));
        let parent_ok = matches!(self.parent.kind(), Some(IdKind::Group));
        id_ok && parent_ok
    }
}

// ============================================================
// RelationKind（由 id.kind 推断）
// ============================================================

/// 层级关系类型（由 `id.kind()` 推断，不单独存储）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationKind {
    /// 用户属于组
    Membership,
    /// 子组属于父组
    Hierarchy,
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::TimeId;

    const U: i64 = crate::system::SYSTEM_TZ_OFFSET_MS;

    fn user(time: i64) -> Id<U> {
        TimeId::<U>::new(time).to_id(IdKind::User)
    }

    fn group(time: i64) -> Id<U> {
        TimeId::<U>::new(time).to_id(IdKind::Group)
    }

    #[test]
    fn test_new() {
        let r = Relation::<U>::new(user(1000), group(2000));
        assert_eq!(r.id(), user(1000));
        assert_eq!(r.parent(), group(2000));
    }

    #[test]
    fn test_kind_membership() {
        let r = Relation::<U>::new(user(1000), group(2000));
        assert_eq!(r.kind(), Some(RelationKind::Membership));
    }

    #[test]
    fn test_kind_hierarchy() {
        let r = Relation::<U>::new(group(1000), group(2000));
        assert_eq!(r.kind(), Some(RelationKind::Hierarchy));
    }

    #[test]
    fn test_kind_invalid() {
        // id 是 Resource，不是 User/Group
        let resource = TimeId::<U>::new(1000).to_id(IdKind::Resource);
        let r = Relation::<U>::new(resource, group(2000));
        assert_eq!(r.kind(), None);
    }

    #[test]
    fn test_is_valid() {
        // User → Group：合法
        assert!(Relation::<U>::new(user(1000), group(2000)).is_valid());

        // Group → Group：合法
        assert!(Relation::<U>::new(group(1000), group(2000)).is_valid());

        // User → User：非法（parent 必须是 Group）
        assert!(!Relation::<U>::new(user(1000), user(2000)).is_valid());

        // Resource → Group：非法（id 必须是 User/Group）
        let resource = TimeId::<U>::new(1000).to_id(IdKind::Resource);
        assert!(!Relation::<U>::new(resource, group(2000)).is_valid());
    }

    #[test]
    fn test_beijing_alias() {
        let a: SystemRelation = SystemRelation::new(user(1000), group(2000));
        let b: Relation<U> = Relation::new(user(1000), group(2000));
        assert_eq!(a, b);
    }

    #[test]
    fn test_serialize() {
        let r = Relation::<U>::new(user(1000), group(2000));
        let json = serde_json::to_string(&r).unwrap();
        let back: Relation<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn test_serialize_layout() {
        let r = Relation::<U>::new(user(1000), group(2000));
        let json = serde_json::to_string(&r).unwrap();
        // id / parent 线上均为 base64 字符串
        let expected = format!(
            r#"{{"id":"{}","parent":"{}"}}"#,
            crate::id::wire_encode(r.id.as_i64()),
            crate::id::wire_encode(r.parent.as_i64())
        );
        assert_eq!(json, expected);
    }
}