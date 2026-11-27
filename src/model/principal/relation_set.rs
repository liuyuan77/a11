//! id/relation_set.rs
//!
//! 关系集合（查询引擎）
//!
//! 单条 `Relation` 没有意义，集合才有意义。
//!
//! # 只装两类关系
//!
//! ```text
//! Membership : User  → Group   用户属于组
//! Hierarchy  : Group → Group   子组属于父组
//! ```
//!
//! - 负责人（Group → User）由 `groups.owner_id` 承担，不在本集合
//! - 师徒（User → User）不在项目范围，不实现
//!
//! # 查询能力
//!
//! - 直接父 / 直接子
//! - 递归祖先 / 递归后代（含防环）
//! - 所有到根路径（支持多父）
//! - 按类型过滤（用户所属组 / 组成员 / 子组 / 父组）

use std::collections::{HashMap, HashSet};

use crate::id::{Id, IdKind};
use super::relation::{Relation, RelationKind};
use crate::time::Timezone;

// ============================================================
// 北京时间别名
// ============================================================

/// 北京时间关系集合
pub type BeijingRelationSet = RelationSet<{ Timezone::BEIJING }>;

// ============================================================
// RelationSet
// ============================================================

/// 关系集合 + 查询引擎
///
/// # 双索引
///
/// - `parent_to_children`：父 → 子（O(1) 查子节点）
/// - `child_to_parents`：子 → 父（O(1) 查父节点）
///
/// # 多父支持
///
/// 一个子节点可以有多个父节点，`get_parents` 返回全部。
/// `get_all_paths_to_root` 返回所有分支路径。
#[derive(Debug, Clone)]
pub struct RelationSet<const OFFSET_MS: i64> {
    /// 所有关系（原始列表）
    relations: Vec<Relation<OFFSET_MS>>,
    /// 索引：父 → 子
    parent_to_children: HashMap<Id<OFFSET_MS>, Vec<Id<OFFSET_MS>>>,
    /// 索引：子 → 父
    child_to_parents: HashMap<Id<OFFSET_MS>, Vec<Id<OFFSET_MS>>>,
}

impl<const OFFSET_MS: i64> Default for RelationSet<OFFSET_MS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const OFFSET_MS: i64> RelationSet<OFFSET_MS> {
    // ============================================================
    // 构造
    // ============================================================

    /// 创建空集合
    pub fn new() -> Self {
        Self {
            relations: Vec::new(),
            parent_to_children: HashMap::new(),
            child_to_parents: HashMap::new(),
        }
    }

    /// 从关系列表构建（自动建索引）
    pub fn from_relations(relations: Vec<Relation<OFFSET_MS>>) -> Self {
        let mut set = Self::new();
        for r in relations {
            set.add(r);
        }
        set
    }

    /// 添加一条关系（自动更新索引，去重）
    ///
    /// 非法关系（非 Membership / Hierarchy）被忽略。
    pub fn add(&mut self, relation: Relation<OFFSET_MS>) {
        if relation.kind().is_none() {
            return;   // 非法关系，跳过
        }
        if self.has_relation(relation.id, relation.parent) {
            return;   // 已存在，跳过
        }

        self.relations.push(relation);

        self.parent_to_children
            .entry(relation.parent)
            .or_default()
            .push(relation.id);

        self.child_to_parents
            .entry(relation.id)
            .or_default()
            .push(relation.parent);
    }

    /// 批量添加
    pub fn extend(
        &mut self,
        relations: impl IntoIterator<Item = Relation<OFFSET_MS>>,
    ) {
        for r in relations {
            self.add(r);
        }
    }

    // ============================================================
    // 基础查询（单层）
    // ============================================================

    /// 获取节点的所有直接父节点
    pub fn get_parents(&self, id: Id<OFFSET_MS>) -> Vec<Id<OFFSET_MS>> {
        self.child_to_parents
            .get(&id)
            .cloned()
            .unwrap_or_default()
    }

    /// 获取节点的所有直接子节点
    pub fn get_children(&self, id: Id<OFFSET_MS>) -> Vec<Id<OFFSET_MS>> {
        self.parent_to_children
            .get(&id)
            .cloned()
            .unwrap_or_default()
    }

    /// 检查是否存在直接关系（id → parent）
    pub fn has_relation(
        &self,
        id: Id<OFFSET_MS>,
        parent: Id<OFFSET_MS>,
    ) -> bool {
        self.child_to_parents
            .get(&id)
            .map(|parents| parents.contains(&parent))
            .unwrap_or(false)
    }

    /// 关系数量
    pub fn len(&self) -> usize {
        self.relations.len()
    }

    /// 是否为空
    pub fn is_empty(&self) -> bool {
        self.relations.is_empty()
    }

    // ============================================================
    // 递归查询（多层，含防环）
    // ============================================================

    /// 获取节点的所有祖先（递归向上，不含自身）
    ///
    /// 返回顺序：从近到远（直接父 → … → 根）。
    /// 多父时，各分支的祖先都收集。
    pub fn get_ancestors(&self, id: Id<OFFSET_MS>) -> Vec<Id<OFFSET_MS>> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        visited.insert(id);
        self.collect_ancestors(id, &mut result, &mut visited);
        result
    }

    fn collect_ancestors(
        &self,
        id: Id<OFFSET_MS>,
        result: &mut Vec<Id<OFFSET_MS>>,
        visited: &mut HashSet<Id<OFFSET_MS>>,
    ) {
        for parent in self.get_parents(id) {
            if !visited.insert(parent) {
                continue;   // 防环
            }
            result.push(parent);
            self.collect_ancestors(parent, result, visited);
        }
    }

    /// 获取节点的所有后代（递归向下，不含自身）
    pub fn get_descendants(&self, id: Id<OFFSET_MS>) -> Vec<Id<OFFSET_MS>> {
        let mut result = Vec::new();
        let mut visited = HashSet::new();
        visited.insert(id);
        self.collect_descendants(id, &mut result, &mut visited);
        result
    }

    fn collect_descendants(
        &self,
        id: Id<OFFSET_MS>,
        result: &mut Vec<Id<OFFSET_MS>>,
        visited: &mut HashSet<Id<OFFSET_MS>>,
    ) {
        for child in self.get_children(id) {
            if !visited.insert(child) {
                continue;   // 防环
            }
            result.push(child);
            self.collect_descendants(child, result, visited);
        }
    }

    // ============================================================
    // 到根路径（多父返回所有）
    // ============================================================

    /// 获取从节点到根的**所有路径**
    ///
    /// 每条路径格式：`[自身, 父, 祖父, ..., 根]`（从自身到根）。
    ///
    /// - 单父：返回 1 条路径
    /// - 多父：返回多条路径（每个分支一条）
    /// - 自身无父（本身是根）：返回 `[[自身]]`
    /// - 环：该分支被跳过（不会死循环）
    pub fn get_all_paths_to_root(
        &self,
        id: Id<OFFSET_MS>,
    ) -> Vec<Vec<Id<OFFSET_MS>>> {
        let mut paths = Vec::new();
        let mut path = vec![id];
        let mut visited = HashSet::new();
        visited.insert(id);
        self.collect_paths(id, &mut path, &mut visited, &mut paths);
        paths
    }

    fn collect_paths(
        &self,
        id: Id<OFFSET_MS>,
        path: &mut Vec<Id<OFFSET_MS>>,
        visited: &mut HashSet<Id<OFFSET_MS>>,
        out: &mut Vec<Vec<Id<OFFSET_MS>>>,
    ) {
        let parents = self.get_parents(id);

        if parents.is_empty() {
            // 到根（没有父），记录当前路径
            out.push(path.clone());
            return;
        }

        for parent in parents {
            if !visited.insert(parent) {
                continue;   // 防环
            }
            path.push(parent);
            self.collect_paths(parent, path, visited, out);
            path.pop();
            visited.remove(&parent);   // 回溯：允许不同分支经过同一祖先
        }
    }

    /// 获取到根的第一条路径（便捷方法）
    ///
    /// 等价于 `get_all_paths_to_root(id).into_iter().next()`。
    pub fn get_first_path_to_root(
        &self,
        id: Id<OFFSET_MS>,
    ) -> Option<Vec<Id<OFFSET_MS>>> {
        self.get_all_paths_to_root(id).into_iter().next()
    }

    // ============================================================
    // 按类型查询（Membership / Hierarchy）
    // ============================================================

    /// 用户所属的所有组（Membership：User → Group）
    pub fn get_groups_of_user(
        &self,
        user_id: Id<OFFSET_MS>,
    ) -> Vec<Id<OFFSET_MS>> {
        self.get_parents(user_id)
            .into_iter()
            .filter(|id| matches!(id.kind(), Some(IdKind::Group)))
            .collect()
    }

    /// 组的所有用户成员（Membership：User → Group）
    pub fn get_users_of_group(
        &self,
        group_id: Id<OFFSET_MS>,
    ) -> Vec<Id<OFFSET_MS>> {
        self.get_children(group_id)
            .into_iter()
            .filter(|id| matches!(id.kind(), Some(IdKind::User)))
            .collect()
    }

    /// 组的所有直接子组（Hierarchy：Group → Group）
    pub fn get_child_groups(
        &self,
        group_id: Id<OFFSET_MS>,
    ) -> Vec<Id<OFFSET_MS>> {
        self.get_children(group_id)
            .into_iter()
            .filter(|id| matches!(id.kind(), Some(IdKind::Group)))
            .collect()
    }

    /// 组的所有直接父组（Hierarchy：Group → Group）
    pub fn get_parent_groups(
        &self,
        group_id: Id<OFFSET_MS>,
    ) -> Vec<Id<OFFSET_MS>> {
        self.get_parents(group_id)
            .into_iter()
            .filter(|id| matches!(id.kind(), Some(IdKind::Group)))
            .collect()
    }

    // ============================================================
    // 迭代
    // ============================================================

    /// 遍历所有关系
    pub fn iter(&self) -> std::slice::Iter<'_, Relation<OFFSET_MS>> {
        self.relations.iter()
    }

    /// 按关系类型过滤遍历
    pub fn iter_by_kind(
        &self,
        kind: RelationKind,
    ) -> impl Iterator<Item = &Relation<OFFSET_MS>> {
        self.relations
            .iter()
            .filter(move |r| r.kind() == Some(kind))
    }

    // ============================================================
    // 转换
    // ============================================================

    /// 关系列表只读视图
    pub fn as_slice(&self) -> &[Relation<OFFSET_MS>] {
        &self.relations
    }

    /// 消耗集合，返回关系列表
    pub fn into_vec(self) -> Vec<Relation<OFFSET_MS>> {
        self.relations
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::TimeId;
    use crate::time::Timezone;

    const U: i64 = Timezone::BEIJING;

    fn user(t: i64) -> Id<U> {
        TimeId::<U>::new(t).to_id(IdKind::User)
    }

    fn group(t: i64) -> Id<U> {
        TimeId::<U>::new(t).to_id(IdKind::Group)
    }

    fn resource(t: i64) -> Id<U> {
        TimeId::<U>::new(t).to_id(IdKind::Resource)
    }

    /// 样本：
    ///
    /// ```text
    /// 根组(1000)
    ///   ├── 结构室(2000)
    ///   │     ├── 张三(1)
    ///   │     └── 李四(2)
    ///   └── 项目组(3000)
    ///         └── 张三(1)   （多父：张三同时在结构室和项目组）
    /// ```
    fn sample() -> RelationSet<U> {
        RelationSet::from_relations(vec![
            Relation::new(group(2000), group(1000)),   // 结构室 → 根组
            Relation::new(group(3000), group(1000)),   // 项目组 → 根组
            Relation::new(user(1), group(2000)),       // 张三 → 结构室
            Relation::new(user(1), group(3000)),       // 张三 → 项目组
            Relation::new(user(2), group(2000)),       // 李四 → 结构室
        ])
    }

    // ---------- 构造 ----------

    #[test]
    fn test_empty() {
        let set = RelationSet::<U>::new();
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
    }

    #[test]
    fn test_add_dedup() {
        let mut set = RelationSet::<U>::new();
        let r = Relation::new(user(1), group(2000));
        set.add(r);
        set.add(r);   // 重复，忽略
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn test_add_illegal_relation_ignored() {
        let mut set = RelationSet::<U>::new();
        // Resource → Group 不是合法关系
        set.add(Relation::new(resource(100), group(2000)));
        assert_eq!(set.len(), 0);
    }

    // ---------- 基础查询 ----------

    #[test]
    fn test_get_parents_multi() {
        let set = sample();
        let parents = set.get_parents(user(1));
        assert_eq!(parents.len(), 2);
        assert!(parents.contains(&group(2000)));
        assert!(parents.contains(&group(3000)));
    }

    #[test]
    fn test_get_children() {
        let set = sample();
        let children = set.get_children(group(1000));
        assert_eq!(children.len(), 2);
        assert!(children.contains(&group(2000)));
        assert!(children.contains(&group(3000)));
    }

    #[test]
    fn test_has_relation() {
        let set = sample();
        assert!(set.has_relation(user(1), group(2000)));
        assert!(set.has_relation(group(2000), group(1000)));
        assert!(!set.has_relation(user(2), group(3000)));
    }

    // ---------- 递归查询 ----------

    #[test]
    fn test_get_ancestors() {
        let set = sample();
        let ancestors = set.get_ancestors(user(1));
        // 张三 → 结构室 → 根组；张三 → 项目组 → 根组
        assert!(ancestors.contains(&group(2000)));
        assert!(ancestors.contains(&group(3000)));
        assert!(ancestors.contains(&group(1000)));
    }

    #[test]
    fn test_get_descendants() {
        let set = sample();
        let descendants = set.get_descendants(group(1000));
        assert!(descendants.contains(&group(2000)));
        assert!(descendants.contains(&group(3000)));
        assert!(descendants.contains(&user(1)));
        assert!(descendants.contains(&user(2)));
    }

    #[test]
    fn test_ancestors_no_cycle() {
        let mut set = RelationSet::<U>::new();
        // 人为造环：A → B → A
        set.add(Relation::new(group(1), group(2)));
        set.add(Relation::new(group(2), group(1)));
        // 不会死循环
        let ancestors = set.get_ancestors(group(1));
        assert!(ancestors.len() <= 2);
    }

    // ---------- 到根路径 ----------

    #[test]
    fn test_path_single() {
        let set = sample();
        let paths = set.get_all_paths_to_root(user(2));
        // 李四 → 结构室 → 根组
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0], vec![user(2), group(2000), group(1000)]);
    }

    #[test]
    fn test_path_multi() {
        let set = sample();
        let paths = set.get_all_paths_to_root(user(1));
        // 张三 → 结构室 → 根组
        // 张三 → 项目组 → 根组
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().any(|p| p == &vec![user(1), group(2000), group(1000)]));
        assert!(paths.iter().any(|p| p == &vec![user(1), group(3000), group(1000)]));
    }

    #[test]
    fn test_path_root_self() {
        let set = sample();
        let paths = set.get_all_paths_to_root(group(1000));
        // 根本身，路径只有自己
        assert_eq!(paths, vec![vec![group(1000)]]);
    }

    #[test]
    fn test_path_isolated_node() {
        let set = sample();
        let orphan = user(99);
        let paths = set.get_all_paths_to_root(orphan);
        // 孤立节点，路径只有自己
        assert_eq!(paths, vec![vec![orphan]]);
    }

    #[test]
    fn test_first_path() {
        let set = sample();
        let path = set.get_first_path_to_root(user(1));
        assert!(path.is_some());
        let path = path.unwrap();
        assert_eq!(path[0], user(1));
        assert_eq!(*path.last().unwrap(), group(1000));
    }

    // ---------- 按类型查询 ----------

    #[test]
    fn test_get_groups_of_user() {
        let set = sample();
        let groups = set.get_groups_of_user(user(1));
        assert_eq!(groups.len(), 2);
        assert!(groups.contains(&group(2000)));
        assert!(groups.contains(&group(3000)));
    }

    #[test]
    fn test_get_users_of_group() {
        let set = sample();
        let users = set.get_users_of_group(group(2000));
        assert_eq!(users.len(), 2);
        assert!(users.contains(&user(1)));
        assert!(users.contains(&user(2)));
    }

    #[test]
    fn test_get_child_groups() {
        let set = sample();
        let groups = set.get_child_groups(group(1000));
        assert_eq!(groups.len(), 2);
        assert!(groups.contains(&group(2000)));
        assert!(groups.contains(&group(3000)));
    }

    #[test]
    fn test_get_parent_groups() {
        let set = sample();
        let groups = set.get_parent_groups(group(2000));
        assert_eq!(groups, vec![group(1000)]);
    }

    // ---------- 迭代 ----------

    #[test]
    fn test_iter_by_kind() {
        let set = sample();
        let membership_count = set.iter_by_kind(RelationKind::Membership).count();
        let hierarchy_count = set.iter_by_kind(RelationKind::Hierarchy).count();
        assert_eq!(membership_count, 3);   // 张三×2, 李四×1
        assert_eq!(hierarchy_count, 2);    // 结构室→根, 项目组→根
    }

    // ---------- 转换 ----------

    #[test]
    fn test_into_vec() {
        let set = sample();
        let vec = set.into_vec();
        assert_eq!(vec.len(), 5);
    }
}