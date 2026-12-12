//! 变更汇总（Changes）
//!
//! 变更汇总是同步的最小原子单元：某一份广义资源在 `[id, next_id)` 区间内的
//! **净变化**——不是变更操作的集合，而是去掉中间过程后剩下的结果
//! （画了又删只剩删，删了又画只剩画）。
//!
//! # 设计要点：不关心内容
//!
//! [`Changes`] 是**纯载体**：`changes` 字段是不透明字节 `Vec<u8>`，本结构
//! 不解释、不解析、不修改这些字节。这让同一套汇总能承载任何内容
//! （变更项、消息、计划、流程载荷），内容格式由使用方定义。
//!
//! 需要结构化视图时显式走 [`Changes::from_value`] / [`Changes::into_value`]，
//! 直接用 serde 的 `Serialize` / `Deserialize` 编解码——**serde 的 trait 就是接口**，
//! 不再自造编解码 trait。值只要能序列化成字节，就能装进本载体。
//!
//! # 结构
//!
//! - `resource_id`：**上层归属**——这份汇总是谁的货（目标资源 ID，必填）。
//!   没有它，`id` / `next_id` 会在各资源间打架（张三的货给了李四）；
//!   它也是服务器分发的依据、终端接收时身份比对的源头。
//! - `id` / `next_id`：资源内序号，左闭右开 `[id, next_id)`；`next_id` = 下一汇总起点。
//! - `changes`：区间内的净变化载荷（不透明字节，Changes 不解释）。
//!
//! # 不变量
//!
//! - `next_id > id`（区间非空）；
//! - 连续性判定必须**先比 `resource_id` 相同**再比序号，跨资源拒合。

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::id::TimeId;
use crate::resource::ResourceId;

use super::AdvanceError;

// ============================================================
// Changes
// ============================================================

/// 变更汇总：某份资源在 `[id, next_id)` 的净变化载体。
///
/// 泛型 `OFFSET_MS` 与时区 `TimeId` 保持一致；`resource_id` 复用 [`ResourceId`]
/// （与 `RawChange.resource` 同一类型），高 14 位 `IdKind` 可参与协议分派。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes<const OFFSET_MS: i64> {
    /// 上层归属：这份汇总是谁的货（目标资源 ID，必填）。
    pub resource_id: ResourceId,
    /// 区间起点（闭）
    pub id: TimeId<OFFSET_MS>,
    /// 区间终点（开）= 下一汇总起点
    pub next_id: TimeId<OFFSET_MS>,
    /// 不透明载荷：Changes 不解释这些字节，内容格式由使用方定义。
    pub changes: Vec<u8>,
}

// 默认时区下的变更汇总：权威定义在 `crate::system`，这里重导出便于 `model::sync` 路径使用。
pub use crate::system::SystemChanges;

impl<const OFFSET_MS: i64> Changes<OFFSET_MS> {
    /// 新建变更汇总（字节载荷原样存放，不做任何解释）
    ///
    /// # Panics
    ///
    /// `next_id <= id` 时 panic（区间必须非空）
    pub fn new(
        resource_id: ResourceId,
        id: TimeId<OFFSET_MS>,
        next_id: TimeId<OFFSET_MS>,
        changes: Vec<u8>,
    ) -> Self {
        assert!(next_id.is_after(&id), "next_id must be > id");
        Self { resource_id, id, next_id, changes }
    }

    /// 空变更汇总（字节载荷为空）
    pub fn empty(
        resource_id: ResourceId,
        id: TimeId<OFFSET_MS>,
        next_id: TimeId<OFFSET_MS>,
    ) -> Self {
        Self { resource_id, id, next_id, changes: Vec::new() }
    }

    /// 由任意可序列化值构造：serde_json 编成不透明字节载荷。
    ///
    /// `Changes` 不认识 `T` 的具体类型，只要求它能序列化；接口即 serde 的 trait。
    pub fn from_value<T: Serialize + ?Sized>(
        resource_id: ResourceId,
        id: TimeId<OFFSET_MS>,
        next_id: TimeId<OFFSET_MS>,
        value: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(resource_id, id, next_id, serde_json::to_vec(value)?))
    }

    /// 把不透明字节载荷反序列化成调用方指定的类型 `T`。
    pub fn into_value<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(&self.changes)
    }

    /// 是否覆盖某版本（左闭右开）
    pub fn covers(&self, version: TimeId<OFFSET_MS>) -> bool {
        !version.is_before(&self.id) && version.is_before(&self.next_id)
    }

    /// 是否到达资源当前版本
    pub fn is_latest(&self, resource_next_id: TimeId<OFFSET_MS>) -> bool {
        self.next_id == resource_next_id
    }

    /// 区间长度（版本跨度）
    pub fn span(&self) -> i64 {
        self.next_id.as_i64() - self.id.as_i64()
    }

    /// 载荷是否为空（只看字节，不解释内容）
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// 是否与下一变更汇总连续：**同资源**且 `self.next_id == next.id`
    pub fn is_continuous_with(&self, next: &Self) -> bool {
        self.resource_id == next.resource_id && self.next_id == next.id
    }

    /// 推进 `next_id`（单调）
    ///
    /// 前置：`new_next_id > self.next_id`
    pub fn advance_next_id(
        &mut self,
        new_next_id: TimeId<OFFSET_MS>,
    ) -> Result<(), AdvanceError> {
        if !new_next_id.is_after(&self.next_id) {
            return Err(AdvanceError::NotMonotonic {
                current: self.next_id.as_i64(),
                got: new_next_id.as_i64(),
            });
        }
        self.next_id = new_next_id;
        Ok(())
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{normalize_changes, RawChange};
    use crate::id::TimeId;
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;
    const OWNER: i64 = 1000; // 汇总级归属资源

    fn tid(v: i64) -> TimeId<U> {
        TimeId::new(v)
    }

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(TimeId::<U>::new(v))
    }

    fn empty_cs(id: i64, next_id: i64) -> Changes<U> {
        Changes::empty(rid(OWNER), tid(id), tid(next_id))
    }

    // 测试用值：可序列化的普通结构（证明 Changes 可承载任意 serde 值，不止变更项）
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Point {
        x: i32,
        y: i32,
    }

    // ---------- 构造 ----------

    #[test]
    fn test_new_opaque_bytes() {
        let c = Changes::new(rid(OWNER), tid(10), tid(20), vec![1, 2, 3]);
        assert_eq!(c.resource_id, rid(OWNER));
        assert_eq!(c.id.as_i64(), 10);
        assert_eq!(c.next_id.as_i64(), 20);
        // 字节原样存放，不解释
        assert_eq!(c.changes, vec![1, 2, 3]);
        assert!(!c.is_empty());
    }

    #[test]
    fn test_empty() {
        let c = empty_cs(10, 20);
        assert!(c.changes.is_empty());
        assert!(c.is_empty());
    }

    #[test]
    #[should_panic(expected = "next_id must be > id")]
    fn test_new_invalid_range() {
        let _ = Changes::new(rid(OWNER), tid(20), tid(10), Vec::new());
    }

    // ---------- 值编解码（from_value / into_value，serde 即接口）----------

    #[test]
    fn test_value_roundtrip_arbitrary_type() {
        // Changes 不认识 Point 的语义，只按 serde 编解码
        let p = Point { x: 3, y: 4 };
        let c = Changes::from_value(rid(OWNER), tid(10), tid(20), &p).unwrap();
        let back: Point = c.into_value().unwrap();
        assert_eq!(back, p);
    }

    #[test]
    fn test_value_decode_error_surfaces() {
        // 空字节不是合法 Point 编码，serde_json 错误原样上抛
        let c = empty_cs(10, 20);
        assert!(c.into_value::<Point>().is_err());
    }

    #[test]
    fn test_change_items_as_value() {
        // Vec<RawChange> 只是可序列化的一种值，不是 Changes 的捆绑字段
        let items: Vec<RawChange> = Vec::new();
        let c = Changes::from_value(rid(OWNER), tid(10), tid(20), &items).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert!(back.is_empty());

        // 多条变更走 normalize_changes 去重排序后作为值
        let many = normalize_changes(vec![
            RawChange::insert(rid(200), vec![2]),
            RawChange::insert(rid(100), vec![1]),
        ]);
        let c = Changes::from_value(rid(OWNER), tid(10), tid(20), &many).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].abs_id(), 100);
    }

    // ---------- 覆盖 / 长度 / 最新 ----------

    #[test]
    fn test_covers() {
        let c = empty_cs(10, 20);
        assert!(!c.covers(tid(9)));
        assert!(c.covers(tid(10)));
        assert!(c.covers(tid(15)));
        assert!(c.covers(tid(19)));
        assert!(!c.covers(tid(20)));
        assert!(!c.covers(tid(21)));
    }

    #[test]
    fn test_span() {
        assert_eq!(empty_cs(10, 20).span(), 10);
    }

    #[test]
    fn test_is_latest() {
        let c = empty_cs(10, 20);
        assert!(c.is_latest(tid(20)));
        assert!(!c.is_latest(tid(21)));
    }

    // ---------- 连续性（同资源 + 序号）----------

    #[test]
    fn test_is_continuous() {
        let a = empty_cs(10, 20);
        let b = empty_cs(20, 30);
        let c = empty_cs(25, 30);
        assert!(a.is_continuous_with(&b));
        assert!(!a.is_continuous_with(&c));
    }

    #[test]
    fn test_not_continuous_different_resource() {
        // 序号连续但资源不同 → 不连续（张三的货不接李四链）
        let a = empty_cs(10, 20);
        let mut b = empty_cs(20, 30);
        b.resource_id = rid(2000);
        assert!(!a.is_continuous_with(&b));
    }

    // ---------- 推进 ----------

    #[test]
    fn test_advance_next_id() {
        let mut c = empty_cs(10, 20);
        c.advance_next_id(tid(30)).unwrap();
        assert_eq!(c.next_id.as_i64(), 30);
    }

    #[test]
    fn test_advance_next_id_not_monotonic() {
        let mut c = empty_cs(10, 20);
        assert!(c.advance_next_id(tid(15)).is_err());
    }

    // ---------- 序列化（整块结构，与值编解码无关）----------

    #[test]
    fn test_serde_transparent_bytes() {
        let c = Changes::new(rid(OWNER), tid(10), tid(20), vec![1, 2, 3]);
        let json = serde_json::to_string(&c).unwrap();
        let back: Changes<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.resource_id, rid(OWNER));
        assert_eq!(back.id.as_i64(), 10);
        assert_eq!(back.next_id.as_i64(), 20);
        assert_eq!(back.changes, vec![1, 2, 3]);
    }
}
