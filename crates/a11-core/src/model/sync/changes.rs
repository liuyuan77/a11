//! 块内的变更集合
//!
//! 封装 `Vec<RawChange>`，强制不变量：
//!
//! - 按资源绝对 ID **唯一**
//! - 按绝对 ID **升序**
//!
//! 序列化透明为 `Vec<RawChange>`（`#[serde(transparent)]`）。

use serde::{Deserialize, Serialize};

use super::RawChange;

// ============================================================
// Changes
// ============================================================

/// 块内的变更集合
///
/// # 不变量
///
/// - 按资源绝对 ID **唯一**（同一资源只有一条净变化）
/// - 按绝对 ID **升序**排列
///
/// # 序列化
///
/// 透明为 `Vec<RawChange>`，JSON 格式与裸 `Vec` 一致。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Changes {
    items: Vec<RawChange>,
}

impl Changes {
    // ============================================================
    // 构造
    // ============================================================

    /// 空集合
    pub const fn new() -> Self {
        Self { items: Vec::new() }
    }

    /// 从 `Vec` 构造（去重 + 排序）
    ///
    /// 同一 `abs_id` 的项，后者覆盖前者。
    pub fn from_vec(v: Vec<RawChange>) -> Self {
        use std::collections::BTreeMap;
        let mut map: BTreeMap<i64, RawChange> = BTreeMap::new();
        for c in v {
            map.insert(c.abs_id(), c);
        }
        Self {
            items: map.into_values().collect(),
        }
    }

    /// 转为 `Vec`（按序）
    pub fn into_vec(self) -> Vec<RawChange> {
        self.items
    }

    // ============================================================
    // 查询
    // ============================================================

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, RawChange> {
        self.items.iter()
    }

    pub fn as_slice(&self) -> &[RawChange] {
        &self.items
    }

    /// 按绝对 ID 查找
    pub fn get(&self, abs_id: i64) -> Option<&RawChange> {
        self.items
            .binary_search_by_key(&abs_id, |c| c.abs_id())
            .ok()
            .map(|i| &self.items[i])
    }

    /// 是否包含某资源
    pub fn contains(&self, abs_id: i64) -> bool {
        self.items
            .binary_search_by_key(&abs_id, |c| c.abs_id())
            .is_ok()
    }

    // ============================================================
    // 修改
    // ============================================================

    /// 插入或覆盖（保持有序 + 唯一）
    ///
    /// 同 `abs_id` 的旧项被新项替换。
    pub fn upsert(&mut self, change: RawChange) {
        let key = change.abs_id();
        match self.items.binary_search_by_key(&key, |c| c.abs_id()) {
            Ok(idx) => self.items[idx] = change,
            Err(idx) => self.items.insert(idx, change),
        }
    }

    /// 移除某资源
    pub fn remove(&mut self, abs_id: i64) -> Option<RawChange> {
        match self.items.binary_search_by_key(&abs_id, |c| c.abs_id()) {
            Ok(idx) => Some(self.items.remove(idx)),
            Err(_) => None,
        }
    }

    /// 清空
    pub fn clear(&mut self) {
        self.items.clear();
    }

    // ============================================================
    // 合并
    // ============================================================

    /// 合并另一集合（后者覆盖前者）
    ///
    /// 同 `abs_id` 的项，`other` 中的覆盖 `self` 中的。
    pub fn merge(&mut self, other: Changes) {
        for c in other.items {
            self.upsert(c);
        }
    }
}

impl<'a> IntoIterator for &'a Changes {
    type Item = &'a RawChange;
    type IntoIter = std::slice::Iter<'a, RawChange>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl IntoIterator for Changes {
    type Item = RawChange;
    type IntoIter = std::vec::IntoIter<RawChange>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::principal::ResourceId;
    use crate::time::{TimeId, SYSTEM_TZ_OFFSET_MS};

    const U: i64 = SYSTEM_TZ_OFFSET_MS;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }

    // ---------- 构造 ----------

    #[test]
    fn test_new_empty() {
        let c = Changes::new();
        assert!(c.is_empty());
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn test_from_vec_sorts() {
        let c = Changes::from_vec(vec![
            RawChange::alive(rid(300), vec![]),
            RawChange::alive(rid(100), vec![]),
            RawChange::alive(rid(200), vec![]),
        ]);
        assert_eq!(c.len(), 3);
        assert_eq!(c.as_slice()[0].abs_id(), 100);
        assert_eq!(c.as_slice()[1].abs_id(), 200);
        assert_eq!(c.as_slice()[2].abs_id(), 300);
    }

    #[test]
    fn test_from_vec_dedup() {
        let c = Changes::from_vec(vec![
            RawChange::alive(rid(100), vec![1]),
            RawChange::alive(rid(100), vec![2]),
        ]);
        assert_eq!(c.len(), 1);
        assert_eq!(c.get(100).unwrap().payload, vec![2]);
    }

    // ---------- upsert / remove ----------

    #[test]
    fn test_upsert_insert() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));
        c.upsert(RawChange::alive(rid(200), vec![2]));
        assert_eq!(c.len(), 2);
        assert_eq!(c.as_slice()[0].abs_id(), 100);
        assert_eq!(c.as_slice()[1].abs_id(), 200);
    }

    #[test]
    fn test_upsert_overwrite() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));
        c.upsert(RawChange::alive(rid(100), vec![2]));
        assert_eq!(c.len(), 1);
        assert_eq!(c.get(100).unwrap().payload, vec![2]);
    }

    #[test]
    fn test_upsert_delete_overwrite() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));
        c.upsert(RawChange::deleted(rid(100)));
        assert_eq!(c.len(), 1);
        assert!(c.get(100).unwrap().is_delete());
    }

    #[test]
    fn test_remove() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));
        let removed = c.remove(100);
        assert!(removed.is_some());
        assert!(c.is_empty());
    }

    #[test]
    fn test_remove_missing() {
        let mut c = Changes::new();
        assert!(c.remove(100).is_none());
    }

    // ---------- 查询 ----------

    #[test]
    fn test_contains() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![]));
        assert!(c.contains(100));
        assert!(!c.contains(200));
    }

    #[test]
    fn test_get() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));
        assert!(c.get(100).is_some());
        assert!(c.get(200).is_none());
    }

    // ---------- 合并 ----------

    #[test]
    fn test_merge_same_resource() {
        let mut a = Changes::new();
        a.upsert(RawChange::alive(rid(100), vec![1]));

        let mut b = Changes::new();
        b.upsert(RawChange::alive(rid(100), vec![2]));

        a.merge(b);
        assert_eq!(a.len(), 1);
        assert_eq!(a.get(100).unwrap().payload, vec![2]);
    }

    #[test]
    fn test_merge_alive_then_delete() {
        let mut a = Changes::new();
        a.upsert(RawChange::alive(rid(100), vec![1]));

        let mut b = Changes::new();
        b.upsert(RawChange::deleted(rid(100)));

        a.merge(b);
        assert_eq!(a.len(), 1);
        assert!(a.get(100).unwrap().is_delete());
    }

    #[test]
    fn test_merge_delete_then_alive() {
        let mut a = Changes::new();
        a.upsert(RawChange::deleted(rid(100)));

        let mut b = Changes::new();
        b.upsert(RawChange::alive(rid(100), vec![2]));

        a.merge(b);
        assert_eq!(a.len(), 1);
        assert!(!a.get(100).unwrap().is_delete());
    }

    #[test]
    fn test_merge_different_resources() {
        let mut a = Changes::new();
        a.upsert(RawChange::alive(rid(100), vec![1]));

        let mut b = Changes::new();
        b.upsert(RawChange::alive(rid(200), vec![2]));

        a.merge(b);
        assert_eq!(a.len(), 2);
        assert_eq!(a.as_slice()[0].abs_id(), 100);
        assert_eq!(a.as_slice()[1].abs_id(), 200);
    }

    #[test]
    fn test_merge_sorted() {
        let mut a = Changes::new();
        a.upsert(RawChange::alive(rid(300), vec![]));

        let mut b = Changes::new();
        b.upsert(RawChange::alive(rid(100), vec![]));
        b.upsert(RawChange::alive(rid(200), vec![]));

        a.merge(b);
        assert_eq!(a.as_slice()[0].abs_id(), 100);
        assert_eq!(a.as_slice()[1].abs_id(), 200);
        assert_eq!(a.as_slice()[2].abs_id(), 300);
    }

    // ---------- 序列化 ----------

    #[test]
    fn test_serde_transparent() {
        let mut c = Changes::new();
        c.upsert(RawChange::alive(rid(100), vec![1]));

        let json = serde_json::to_string(&c).unwrap();
        // transparent：直接是数组
        assert!(json.starts_with('['));

        let back: Changes = serde_json::from_str(&json).unwrap();
        assert_eq!(back.len(), 1);
    }
}