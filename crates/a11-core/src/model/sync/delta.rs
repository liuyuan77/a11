//! 增量包（Delta）
//!
//! 同步的最小原子单元：资源在 `[id, next_id)` 的净变化（中间过程已归并：画了又删只剩删，删了又画只剩画）。
//!
//! `Delta` 是纯载体：`payload` 为不透明字节，不解释内容。结构化视图走
//! [`Delta::from_value`] / [`Delta::into_value`]，编解码由载荷类型 `T` 的 serde 负责。
//!
//! # 线上序列化（自定义 serde）
//!
//! `Delta` 手写 [`serde::Serialize`] / [`serde::Deserialize`]，直接产出 Web 端
//! 增量包 `WebDelta` 的 JSON 形状：`id/next_id/resource_id` 走 base64 不透明串、
//! `changes` 为 `{op, payload(base64)}` 数组。转换委托给 `WebDelta` 的
//! `from_domain` / `into_domain`，**领域 Id 的 i64 不直接上线**，绕开 JS `Number`
//! 精度问题。反序列化走 `into_domain` 的完整体检（区间 / op / base64 / 去重）。
//!
//! # 端点 id
//!
//! `id` / `next_id` 是完整 [`Id`]，`kind` 固定为 [`IdKind::Delta`]（游标，不指实体），
//! 裸时间从 `time_bits()` 取。构造走 [`TimeId::to_id`]
//! （`TimeId::new(time).to_id(IdKind::Delta)`）；线上仍传裸时间，转换在编解码层完成。
//!
//! # 不变量
//!
//! - `next_id > id`（按裸时间比较，区间非空）

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::id::Id;
use crate::resource::ResourceId;

// ============================================================
// Delta
// ============================================================

/// 增量包：资源在 `[id, next_id)` 的净变化载体。
///
/// `OFFSET_MS` 与时区 `Id` 保持一致；`resource_id` 复用 [`ResourceId`]
/// 承载块级归属（行级资源 id 已内嵌在各 `RawChange.payload` 的 `__rid`）。
/// 三个 id 字段都是完整 [`Id`]，端点裸时间从 `time_bits()` 取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta<const OFFSET_MS: i64> {
    /// 上层归属：目标资源 ID（必填）
    pub resource_id: ResourceId,
    /// 区间起点（闭），`kind = Delta`
    pub id: Id<OFFSET_MS>,
    /// 区间终点（开），也是下一汇总起点，`kind = Delta`
    pub next_id: Id<OFFSET_MS>,
    /// 不透明载荷；格式由使用方定义
    pub payload: Vec<u8>,
}

/// 默认时区下的增量包（块链、流程全量变更）。
///
/// 时区真源：[`crate::DEFAULT_TZ_OFFSET_MS`]（即 `const_time::DEFAULT_OFFSET_MS`，当前 UTC+8）。
/// 业务统一用此名，不另设 `Default*` 别名。
pub type SystemDelta = Delta<{ crate::DEFAULT_TZ_OFFSET_MS }>;

impl<const OFFSET_MS: i64> Delta<OFFSET_MS> {
    /// 新建增量包，字节载荷原样存放。
    ///
    /// # Panics
    /// `next_id <= id`（区间为空）时 panic。
    pub fn new(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
        payload: Vec<u8>,
    ) -> Self {
        assert!(next_id.time_bits() > id.time_bits(), "next_id must be > id");
        Self { resource_id, id, next_id, payload }
    }

    /// 由字节切片构造，切片拷贝进载荷。
    ///
    /// # Panics
    /// 同 [`Self::new`]。
    pub fn from_bytes(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
        bytes: &[u8],
    ) -> Self {
        Self::new(resource_id, id, next_id, bytes.to_vec())
    }

    /// 借用载荷字节，不拷贝。
    pub fn as_bytes(&self) -> &[u8] {
        &self.payload
    }

    /// 由可序列化值构造（serde_json 编成不透明字节）。
    pub fn from_value<T: Serialize + ?Sized>(
        resource_id: ResourceId,
        id: Id<OFFSET_MS>,
        next_id: Id<OFFSET_MS>,
        value: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(resource_id, id, next_id, serde_json::to_vec(value)?))
    }

    /// 按调用方指定的 `T` 反序列化载荷。
    pub fn into_value<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(self.as_bytes())
    }
}

/// 线上序列化：直接产出 `WebDelta` 的 JSON 形状（领域 → Web）。
///
/// 转换委托给 `WebDelta::from_domain`：base64 句柄 + `changes` 数组，领域 i64 不裸露。
impl<const OFFSET_MS: i64> Serialize for Delta<OFFSET_MS> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let web = crate::model::WebDelta::from_domain(self).map_err(serde::ser::Error::custom)?;
        web.serialize(serializer)
    }
}

/// 线上反序列化：从 `WebDelta` 的 JSON 形状还原，走 `into_domain` 完整体检。
impl<'de, const OFFSET_MS: i64> Deserialize<'de> for Delta<OFFSET_MS> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let web = crate::model::WebDelta::deserialize(deserializer)?;
        web.into_domain().map_err(serde::de::Error::custom)
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use crate::id::{IdKind, TimeId};
    use crate::sync::{normalize_changes, RawChange};
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = SYSTEM_TZ_OFFSET_MS;
    const OWNER: i64 = 1000; // 归属资源 id

    fn tid(v: i64) -> Id<U> {
        TimeId::<U>::new(v).to_id(IdKind::Delta)
    }

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(Id::from_raw(v))
    }

    fn empty_cs(id: i64, next_id: i64) -> Delta<U> {
        Delta::new(rid(OWNER), tid(id), tid(next_id), Vec::new())
    }

    /// 测试用值：验证 Delta 可承载任意 serde 值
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
        assert_eq!(c.id.time_bits(), 10);
        assert_eq!(c.next_id.time_bits(), 20);
        assert_eq!(c.payload, vec![1, 2, 3]);
    }

    #[test]
    fn test_empty_payload() {
        let c = empty_cs(10, 20);
        assert!(c.payload.is_empty());
    }

    #[test]
    #[should_panic(expected = "next_id must be > id")]
    fn test_new_invalid_range() {
        let _ = Delta::new(rid(OWNER), tid(20), tid(10), Vec::new());
    }

    // ---------- 字节层进出 ----------

    #[test]
    fn test_bytes_roundtrip() {
        let bytes = [1u8, 2, 3, 4];
        let c = Delta::from_bytes(rid(OWNER), tid(10), tid(20), &bytes);
        assert_eq!(c.as_bytes(), &bytes);
        // 入参已拷贝，改动不影响载荷
        let mut src = bytes;
        src[0] = 9;
        assert_eq!(src[0], 9);
        assert_eq!(c.as_bytes()[0], 1);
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
        // 空载荷无法解码为 Point，错误原样上抛
        let c = empty_cs(10, 20);
        assert!(c.into_value::<Point>().is_err());
    }

    #[test]
    fn test_change_items_as_value() {
        let items: Vec<RawChange> = Vec::new();
        let c = Delta::from_value(rid(OWNER), tid(10), tid(20), &items).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert!(back.is_empty());

        // normalize 后的多条变更作为值
        let op = crate::model::ChangeOp::Insert;
        let many = normalize_changes(vec![
            RawChange::new(op, 200, vec![2]),
            RawChange::new(op, 100, vec![1]),
        ]);
        let c = Delta::from_value(rid(OWNER), tid(10), tid(20), &many).unwrap();
        let back: Vec<RawChange> = c.into_value().unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].resource_id(), Some(100));
    }

    // ---------- 自定义 serde（线上 JSON = WebDelta 形状）----------

    #[test]
    fn test_serde_matches_web_delta_json() {
        let changes = normalize_changes(vec![RawChange::alive(150, br#"{"msg":"hi"}"#.to_vec())]);
        let cs = Delta::from_value(rid(OWNER), tid(10), tid(20), &changes).unwrap();

        // 领域 Delta 直接序列化的 JSON，与显式转 WebDelta 的形状一致
        let direct = serde_json::to_string(&cs).unwrap();
        let via_web = serde_json::to_string(&crate::model::WebDelta::from_domain(&cs).unwrap()).unwrap();
        assert_eq!(direct, via_web, "Delta 的线上 JSON 与 WebDelta 完全同形");

        // 字段断言：base64 句柄 + changes 数组，不含裸 i64
        let value: serde_json::Value = serde_json::from_str(&direct).unwrap();
        assert_eq!(value["id"], a11_wire_id(10));
        assert_eq!(value["next_id"], a11_wire_id(20));
        assert_eq!(value["changes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn test_serde_roundtrip() {
        let changes = normalize_changes(vec![RawChange::alive(150, b"a".to_vec())]);
        let cs = Delta::from_value(rid(OWNER), tid(10), tid(20), &changes).unwrap();
        let json = serde_json::to_string(&cs).unwrap();
        let back: Delta<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cs, "serde 往返无损");
    }

    fn a11_wire_id(v: i64) -> serde_json::Value {
        serde_json::Value::String(crate::model::block_id_to_wire(v))
    }
}
