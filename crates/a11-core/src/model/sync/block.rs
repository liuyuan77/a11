//! 数据块
//!
//! 块是同步的最小原子单元，表示一段时间内的净变化。
//!
//! # 结构
//!
//! - `id`：块的唯一标识（= 区间起点）
//! - `end`：块到达的版本（= 区间终点，可推进）
//! - `changes`：块的内容（`[id, end)` 的净变化，封装为 [`Changes`]）
//!
//! # 操作判定
//!
//! 操作类型由 `RawChange.op`（[`ChangeOp`]）直接给出，不再依赖块起点推断：
//!
//! - `Insert` → 新增
//! - `Update` → 修改
//! - `Delete` → 删除
//! - `Mark` → 修改标记
//!
//! 这样完整上传把块起点归零时，增删判定不会翻转。

use serde::{Deserialize, Serialize};

use crate::time::TimeId;

use super::{AdvanceError, Changes, MergeError, RawChange};

// ============================================================
// Block
// ============================================================

/// 数据块：一段时间内的净变化
///
/// 泛型 `OFFSET_MS` 与时区 `TimeId` 保持一致。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Block<const OFFSET_MS: i64> {
    /// 块的唯一标识（区间起点）
    pub id: TimeId<OFFSET_MS>,
    /// 块到达的版本（区间终点，可推进）
    pub end: TimeId<OFFSET_MS>,
    /// 块的内容（`[id, end)` 的净变化）
    pub changes: Changes,
}

/// 北京时间块
pub type BeijingBlock = Block<{ crate::time::BEIJING_OFFSET_MS }>;

impl<const OFFSET_MS: i64> Block<OFFSET_MS> {
    // ============================================================
    // 构造
    // ============================================================

    /// 新建块
    ///
    /// # Panics
    ///
    /// `end <= id` 时 panic（区间必须非空）
    pub fn new(
        id: TimeId<OFFSET_MS>,
        end: TimeId<OFFSET_MS>,
        changes: Changes,
    ) -> Self {
        assert!(end.is_after(&id), "end must be > id");
        Self { id, end, changes }
    }

    /// 空块（仅占位，无内容）
    pub fn empty(id: TimeId<OFFSET_MS>, end: TimeId<OFFSET_MS>) -> Self {
        Self {
            id,
            end,
            changes: Changes::new(),
        }
    }

    // ============================================================
    // 查询
    // ============================================================

    /// 是否覆盖某版本（左闭右开）
    pub fn covers(&self, version: TimeId<OFFSET_MS>) -> bool {
        !version.is_before(&self.id) && version.is_before(&self.end)
    }

    /// 是否是最新块（到达资源当前版本）
    pub fn is_latest(&self, resource_end: TimeId<OFFSET_MS>) -> bool {
        self.end == resource_end
    }

    /// 区间长度（版本跨度）
    pub fn span(&self) -> i64 {
        self.end.as_i64() - self.id.as_i64()
    }

    /// 是否为空块（无内容）
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// change 数量
    pub fn len(&self) -> usize {
        self.changes.len()
    }

    // ============================================================
    // 操作判定（显式 ChangeOp）
    // ============================================================

    /// 该 change 是否新增
    pub fn is_insert(&self, change: &RawChange) -> bool {
        change.op == super::ChangeOp::Insert
    }

    /// 该 change 是否修改
    pub fn is_update(&self, change: &RawChange) -> bool {
        change.op == super::ChangeOp::Update
    }

    /// 该 change 是否删除
    pub fn is_delete(&self, change: &RawChange) -> bool {
        change.is_delete()
    }

    /// 该 change 是否修改标记
    pub fn is_mark(&self, change: &RawChange) -> bool {
        change.is_mark()
    }

    // ============================================================
    // 遍历（按操作类型过滤）
    // ============================================================

    /// 遍历所有新增
    pub fn inserts(&self) -> impl Iterator<Item = &RawChange> {
        self.changes.iter().filter(|c| self.is_insert(c))
    }

    /// 遍历所有修改
    pub fn updates(&self) -> impl Iterator<Item = &RawChange> {
        self.changes.iter().filter(|c| self.is_update(c))
    }

    /// 遍历所有删除
    pub fn deletes(&self) -> impl Iterator<Item = &RawChange> {
        self.changes.iter().filter(|c| self.is_delete(c))
    }

    /// 遍历所有修改标记
    pub fn marks(&self) -> impl Iterator<Item = &RawChange> {
        self.changes.iter().filter(|c| self.is_mark(c))
    }

    // ============================================================
    // 连续性
    // ============================================================

    /// 是否与下一块连续（`self.end == next.id`）
    pub fn is_continuous_with(&self, next: &Self) -> bool {
        self.end == next.id
    }

    // ============================================================
    // 更新
    // ============================================================

    /// 推进块的 `end`（单调）
    ///
    /// 前置：`new_end > self.end`
    pub fn advance_end(&mut self, new_end: TimeId<OFFSET_MS>) -> Result<(), AdvanceError> {
        if !new_end.is_after(&self.end) {
            return Err(AdvanceError::NotMonotonic {
                current: self.end.as_i64(),
                got: new_end.as_i64(),
            });
        }
        self.end = new_end;
        Ok(())
    }

    /// 替换块内容
    pub fn replace_changes(&mut self, changes: Changes) {
        self.changes = changes;
    }

    /// 插入或覆盖单条变更
    pub fn upsert_change(&mut self, change: RawChange) {
        self.changes.upsert(change);
    }

    // ============================================================
    // 合并
    // ============================================================

    /// 合并下一块
    ///
    /// - 前置：`self.end == next.id`（连续）
    /// - 后置：
    ///   - `self.end = next.end`
    ///   - `self.changes.merge(next.changes)`
    ///   - `next` 被消费
    pub fn merge(&mut self, next: Self) -> Result<(), MergeError> {
        if self.end != next.id {
            return Err(MergeError::NotContinuous {
                expected: self.end.as_i64(),
                got: next.id.as_i64(),
            });
        }

        self.changes.merge(next.changes);
        self.end = next.end;
        Ok(())
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::principal::ResourceId;
    use crate::sync::{Changes, RawChange};
    use crate::time::{TimeId, BEIJING_OFFSET_MS};

    const U: i64 = BEIJING_OFFSET_MS;

    fn tid(v: i64) -> TimeId<U> {
        TimeId::new(v)
    }

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }

    fn empty_block(id: i64, end: i64) -> Block<U> {
        Block::empty(tid(id), tid(end))
    }

    fn block_with_alive(id: i64, end: i64, res: i64) -> Block<U> {
        Block::new(
            tid(id),
            tid(end),
            Changes::from_vec(vec![RawChange::alive(rid(res), vec![1, 2, 3])]),
        )
    }

    #[allow(dead_code)]
    fn block_with_deleted(id: i64, end: i64, res: i64) -> Block<U> {
        Block::new(
            tid(id),
            tid(end),
            Changes::from_vec(vec![RawChange::deleted(rid(res))]),
        )
    }

    // ---------- 构造 ----------

    #[test]
    fn test_new() {
        let b = empty_block(10, 20);
        assert_eq!(b.id.as_i64(), 10);
        assert_eq!(b.end.as_i64(), 20);
        assert!(b.is_empty());
        assert_eq!(b.len(), 0);
    }

    #[test]
    #[should_panic(expected = "end must be > id")]
    fn test_new_invalid_range() {
        let _ = Block::new(tid(20), tid(10), Changes::new());
    }

    // ---------- 覆盖 / 长度 / 最新 ----------

    #[test]
    fn test_covers() {
        let b = empty_block(10, 20);
        assert!(!b.covers(tid(9)));
        assert!(b.covers(tid(10)));
        assert!(b.covers(tid(15)));
        assert!(b.covers(tid(19)));
        assert!(!b.covers(tid(20)));
        assert!(!b.covers(tid(21)));
    }

    #[test]
    fn test_span() {
        assert_eq!(empty_block(10, 20).span(), 10);
    }

    #[test]
    fn test_is_latest() {
        let b = empty_block(10, 20);
        assert!(b.is_latest(tid(20)));
        assert!(!b.is_latest(tid(21)));
    }

    // ---------- 连续性 ----------

    #[test]
    fn test_is_continuous() {
        let a = empty_block(10, 20);
        let b = empty_block(20, 30);
        let c = empty_block(25, 30);
        assert!(a.is_continuous_with(&b));
        assert!(!a.is_continuous_with(&c));
    }

    // ---------- 操作判定 ----------

    #[test]
    fn test_is_insert() {
        let b = empty_block(50, 100);
        // 判定只看 op，与块起点无关
        assert!(b.is_insert(&RawChange::insert(rid(49), vec![])));
        assert!(b.is_insert(&RawChange::insert(rid(500), vec![])));
        assert!(!b.is_insert(&RawChange::update(rid(60), vec![])));
        assert!(!b.is_insert(&RawChange::delete(rid(60))));
        assert!(!b.is_insert(&RawChange::mark(rid(60), vec![])));
    }

    #[test]
    fn test_is_update() {
        let b = empty_block(50, 100);
        assert!(b.is_update(&RawChange::update(rid(1), vec![])));
        assert!(b.is_update(&RawChange::update(rid(150), vec![])));
        assert!(!b.is_update(&RawChange::insert(rid(49), vec![])));
        assert!(!b.is_update(&RawChange::delete(rid(10))));
    }

    #[test]
    fn test_is_delete() {
        let b = empty_block(50, 100);
        assert!(b.is_delete(&RawChange::delete(rid(50))));
        assert!(b.is_delete(&RawChange::delete(rid(60))));
        assert!(!b.is_delete(&RawChange::alive(rid(60), vec![])));
        assert!(!b.is_delete(&RawChange::mark(rid(60), vec![])));
    }

    #[test]
    fn test_is_mark() {
        let b = Block::<U>::new(
            tid(50),
            tid(100),
            Changes::from_vec(vec![RawChange::mark(rid(60), vec![])]),
        );
        assert!(b.is_mark(&RawChange::mark(rid(60), vec![])));
        assert!(!b.is_mark(&RawChange::alive(rid(60), vec![])));
        assert_eq!(b.marks().count(), 1);
    }

    // ---------- 遍历过滤 ----------

    #[test]
    fn test_inserts_updates_deletes_iter() {
        let b = Block::<U>::new(
            tid(50),
            tid(100),
            Changes::from_vec(vec![
                RawChange::update(rid(10), vec![1]),  // 改
                RawChange::insert(rid(60), vec![2]),  // 增
                RawChange::delete(rid(70)),           // 删
                RawChange::insert(rid(80), vec![3]),  // 增
                RawChange::mark(rid(90), vec![4]),    // 修改标记
            ]),
        );

        let inserts: Vec<_> = b.inserts().collect();
        assert_eq!(inserts.len(), 2);
        assert_eq!(inserts[0].abs_id(), 60);
        assert_eq!(inserts[1].abs_id(), 80);

        let updates: Vec<_> = b.updates().collect();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].abs_id(), 10);

        let deletes: Vec<_> = b.deletes().collect();
        assert_eq!(deletes.len(), 1);
        assert_eq!(deletes[0].abs_id(), 70);

        let marks: Vec<_> = b.marks().collect();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0].abs_id(), 90);
    }

    // ---------- 合并 ----------

    #[test]
    fn test_merge_empty() {
        let mut a = empty_block(10, 20);
        let b = empty_block(20, 30);
        a.merge(b).unwrap();
        assert_eq!(a.id.as_i64(), 10);
        assert_eq!(a.end.as_i64(), 30);
        assert!(a.is_empty());
    }

    #[test]
    fn test_merge_with_changes() {
        let mut a = block_with_alive(10, 20, 100);
        let b = block_with_alive(20, 30, 200);
        a.merge(b).unwrap();
        assert_eq!(a.id.as_i64(), 10);
        assert_eq!(a.end.as_i64(), 30);
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn test_merge_same_resource() {
        let mut a = Block::<U>::new(
            tid(10),
            tid(20),
            Changes::from_vec(vec![RawChange::alive(rid(100), vec![1])]),
        );
        let b = Block::<U>::new(
            tid(20),
            tid(30),
            Changes::from_vec(vec![RawChange::alive(rid(100), vec![2])]),
        );
        a.merge(b).unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a.changes.get(100).unwrap().payload, vec![2]);
    }

    #[test]
    fn test_merge_alive_then_delete() {
        let mut a = Block::<U>::new(
            tid(10),
            tid(20),
            Changes::from_vec(vec![RawChange::alive(rid(100), vec![1])]),
        );
        let b = Block::<U>::new(
            tid(20),
            tid(30),
            Changes::from_vec(vec![RawChange::deleted(rid(100))]),
        );
        a.merge(b).unwrap();
        assert_eq!(a.len(), 1);
        assert!(a.changes.get(100).unwrap().is_delete());
    }

    #[test]
    fn test_merge_delete_then_alive() {
        let mut a = Block::<U>::new(
            tid(10),
            tid(20),
            Changes::from_vec(vec![RawChange::deleted(rid(100))]),
        );
        let b = Block::<U>::new(
            tid(20),
            tid(30),
            Changes::from_vec(vec![RawChange::alive(rid(100), vec![2])]),
        );
        a.merge(b).unwrap();
        assert_eq!(a.len(), 1);
        assert!(!a.changes.get(100).unwrap().is_delete());
    }

    #[test]
    fn test_merge_not_continuous() {
        let mut a = empty_block(10, 20);
        let b = empty_block(25, 30);
        assert!(a.merge(b).is_err());
    }

    // ---------- 推进 / 替换 / upsert ----------

    #[test]
    fn test_advance_end() {
        let mut b = empty_block(10, 20);
        b.advance_end(tid(30)).unwrap();
        assert_eq!(b.end.as_i64(), 30);
    }

    #[test]
    fn test_advance_end_not_monotonic() {
        let mut b = empty_block(10, 20);
        assert!(b.advance_end(tid(15)).is_err());
    }

    #[test]
    fn test_replace_changes() {
        let mut b = empty_block(10, 20);
        b.replace_changes(Changes::from_vec(vec![RawChange::alive(rid(60), vec![])]));
        assert_eq!(b.len(), 1);
    }

    #[test]
    fn test_upsert_change() {
        let mut b = empty_block(10, 20);
        b.upsert_change(RawChange::alive(rid(60), vec![1]));
        b.upsert_change(RawChange::alive(rid(70), vec![2]));
        assert_eq!(b.len(), 2);

        // 覆盖
        b.upsert_change(RawChange::alive(rid(60), vec![3]));
        assert_eq!(b.len(), 2);
        assert_eq!(b.changes.get(60).unwrap().payload, vec![3]);
    }

    // ---------- 链式合并 / 覆盖 ----------

    #[test]
    fn test_chain_merge() {
        let mut a = block_with_alive(10, 20, 1);
        let b = block_with_alive(20, 30, 2);
        let c = block_with_alive(30, 40, 3);
        a.merge(b).unwrap();
        a.merge(c).unwrap();
        assert_eq!(a.id.as_i64(), 10);
        assert_eq!(a.end.as_i64(), 40);
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn test_cover_after_merge() {
        let mut a = empty_block(50, 100);
        let b = empty_block(100, 200);
        a.merge(b).unwrap();
        // 合并后覆盖 [50, 200)
        assert!(a.covers(tid(50)));
        assert!(a.covers(tid(150)));
        assert!(a.covers(tid(199)));
        assert!(!a.covers(tid(200)));
    }

    // ---------- 合并后的操作判定 ----------

    #[test]
    fn test_merged_insert_vs_update() {
        let mut a = Block::<U>::new(
            tid(50),
            tid(100),
            Changes::from_vec(vec![RawChange::insert(rid(60), vec![1])]),
        );
        let b = Block::<U>::new(
            tid(100),
            tid(200),
            Changes::from_vec(vec![RawChange::update(rid(150), vec![2])]),
        );
        a.merge(b).unwrap();

        // 合并后块起点仍是 50，但操作判定只看 op
        assert_eq!(a.id.as_i64(), 50);
        assert!(a.is_insert(&RawChange::insert(rid(60), vec![])));
        assert!(a.is_update(&RawChange::update(rid(150), vec![])));
        assert_eq!(a.inserts().count(), 1);
        assert_eq!(a.updates().count(), 1);
    }

    // ---------- 序列化 ----------

    #[test]
    fn test_serialize() {
        let b = block_with_alive(10, 20, 100);
        let json = serde_json::to_string(&b).unwrap();
        let back: Block<U> = serde_json::from_str(&json).unwrap();

        assert_eq!(back.id.as_i64(), 10);
        assert_eq!(back.end.as_i64(), 20);
        assert_eq!(back.len(), 1);
        assert_eq!(back.changes.get(100).unwrap().abs_id(), 100);
    }
}