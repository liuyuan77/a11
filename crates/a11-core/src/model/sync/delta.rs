//! 增量包（Delta）
//!
//! 同步的最小原子单元：某资源在 `[id, next_id)` 内的净变化——去掉中间过程后的结果
//! （画了又删只剩删，删了又画只剩画）。
//!
//! `Delta` 是纯载体：`payload` 为不透明字节 `Vec<u8>`，本结构不解释、不解析。
//! 需要结构化视图时走 [`Delta::from_value`] / [`Delta::into_value`]，
//! 载荷类型 `T` 的 serde 即编解码接口（`Delta` 自身不派生 serde）。
//!
//! # 端点 id
//!
//! `id` / `next_id` 是完整 [`Id`]，`kind` 固定为 [`IdKind::Delta`]（块链游标专用，
//! 不指实体），裸时间游标从 `time_bits()` 取。构造走 [`TimeId::to_id`]，
//! 即 `TimeId::new(time).to_id(IdKind::Delta)`。线上仍传裸时间，编解码在转换层。
//!
//! # 不变量
//! - `next_id > id`（按裸时间比较，区间非空）
//! - 连续性判定先比 `resource_id` 相同再比序号，跨资源拒合

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::id::{Id, IdKind, TimeId};
use crate::resource::ResourceId;

use super::AdvanceError;

// ============================================================
// Delta
// ============================================================

/// 增量包：某份资源在 `[id, next_id)` 的净变化载体。
///
/// `OFFSET_MS` 与时区 `Id` 保持一致；`resource_id` 复用 [`ResourceId`]
/// （与 `RawChange.resource` 同类型）。三个 id 字段都是完整 [`Id`]，
/// 端点裸时间从 `time_bits()` 取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta<const OFFSET_MS: i64> {
    /// 上层归属：这份汇总是谁的货（目标资源 ID，必填）。
    pub resource_id: ResourceId,
    /// 区间起点（闭），`kind = Delta`
    pub id: Id<OFFSET_MS>,
    /// 区间终点（开）= 下一汇总起点，`kind = Delta`
    pub next_id: Id<OFFSET_MS>,
    /// 不透明载荷：Delta 不解释这些字节，内容格式由使用方定义。
    pub payload: Vec<u8>,
}

/// 由裸时间游标构造 Delta 端点 id（带 `IdKind::Delta`）。
pub fn endpoint<const OFFSET_MS: i64>(time: i64) -> Id<OFFSET_MS> {
    TimeId::<OFFSET_MS>::new(time).to_id(IdKind::Delta)
}

/// 取 Delta 端点 id 的裸时间游标。
pub fn endpoint_time<const OFFSET_MS: i64>(id: Id<OFFSET_MS>) -> i64 {
    id.time_bits()
}

/// 默认时区下的增量包（块链、流程全量变更）。
///
/// 时区真源在 [`crate::DEFAULT_TZ_OFFSET_MS`]（= `const_time::DEFAULT_OFFSET_MS`，当前 UTC+8）。
/// 定义与载体内聚在此处；业务统一用此名，不再另设 `Default*` 英文别名。
pub type SystemDelta = Delta<{ crate::DEFAULT_TZ_OFFSET_MS }>;

impl<const OFFSET_MS: i64> Delta<OFFSET_MS> {
    /// 新建增量包（字节载荷原样存放）
    ///
    /// # Panics
    /// `next_id <= id` 时 panic（区间必须非空）
    pub fn new(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
        payload: Vec<u8>,
    ) -> Self {
        assert!(endpoint_time(next_id) > endpoint_time(id), "next_id must be > id");
        Self { resource_id, id, next_id, payload }
    }

    /// 空增量包（字节载荷为空）
    pub fn empty(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
    ) -> Self {
        Self::new(resource_id, id, next_id, Vec::new())
    }

    /// 由任意可序列化值构造（serde_json 编成不透明字节）
    pub fn from_value<T: Serialize + ?Sized>(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
        value: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(resource_id, id, next_id, serde_json::to_vec(value)?))
    }

    /// 把不透明字节反序列化成调用方指定的类型 `T`
    pub fn into_value<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(&self.payload)
    }

    /// 区间长度（版本跨度）
    pub fn span(&self) -> i64 {
        endpoint_time(self.next_id) - endpoint_time(self.id)
    }

    /// 载荷是否为空（只看字节）
    pub fn is_empty(&self) -> bool {
        self.payload.is_empty()
    }

    /// 是否与下一增量包连续：同资源且 `self.next_id == next.id`
    pub fn is_continuous_with(&self, next: &Self) -> bool {
        self.resource_id == next.resource_id && self.next_id == next.id
    }

    /// 推进 `next_id`（单调）
    ///
    /// 前置：`new_next_id > self.next_id`
    pub fn advance_next_id(
        &mut self,
        new_next_id: Id<OFFSET_MS>,
    ) -> Result<(), AdvanceError> {
        if endpoint_time(new_next_id) <= endpoint_time(self.next_id) {
            return Err(AdvanceError::NotMonotonic {
                current: endpoint_time(self.next_id),
                got: endpoint_time(new_next_id),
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
    use serde::Deserialize;
    use crate::sync::{normalize_changes, RawChange};
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;
    const OWNER: i64 = 1000; // 汇总级归属资源

    fn tid(v: i64) -> Id<U> {
        endpoint(v)
    }

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(Id::from_raw(v))
    }

    fn empty_cs(id: i64, next_id: i64) -> Delta<U> {
        Delta::empty(rid(OWNER), tid(id), tid(next_id))
    }

    /// 测试用值：证明 Delta 可承载任意 serde 值，不止变更项
    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Point {
        x: i32,
        y: i32,
    }

    // ---------- 构造 ----------

    #[test]
    fn test_new_opaque_bytes() {
        let c = Delta::new(rid(OWNER), tid(10), tid(20), vec![1, 2, 3]);
        assert_eq!(c.resource_id, rid(OWNER));
        assert_eq!(endpoint_time(c.id), 10);
        assert_eq!(endpoint_time(c.next_id), 20);
        assert_eq!(c.payload, vec![1, 2, 3]); // 字节原样存放
        assert!(!c.is_empty());
    }

    #[test]
    fn test_empty() {
        let c = empty_cs(10, 20);
        assert!(c.payload.is_empty());
        assert!(c.is_empty());
    }

    #[test]
    #[should_panic(expected = "next_id must be > id")]
    fn test_new_invalid_range() {
        let _ = Delta::new(rid(OWNER), tid(20), tid(10), Vec::new());
    }

    // ---------- 值编解码（serde 即接口）----------

    #[test]
    fn test_value_roundtrip_arbitrary_type() {
        let p = Point { x: 3, y: 4 };
        let c = Delta::from_value(rid(OWNER), tid(10), tid(20), &p).unwrap();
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
        // Vec<RawChange> 只是可序列化的一种值
        let items: Vec<RawChange> = Vec::new();
        let c = Delta::from_value(rid(OWNER), tid(10), tid(20), &items).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert!(back.is_empty());

        // 多条变更 normalize 后作为值
        let many = normalize_changes(vec![
            RawChange::insert(rid(200), vec![2]),
            RawChange::insert(rid(100), vec![1]),
        ]);
        let c = Delta::from_value(rid(OWNER), tid(10), tid(20), &many).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].abs_id(), 100);
    }

    // ---------- 长度 / 最新 ----------

    #[test]
    fn test_span() {
        assert_eq!(empty_cs(10, 20).span(), 10);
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
        assert_eq!(endpoint_time(c.next_id), 30);
    }

    #[test]
    fn test_advance_next_id_not_monotonic() {
        let mut c = empty_cs(10, 20);
        assert!(c.advance_next_id(tid(15)).is_err());
    }

}
