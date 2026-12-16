//! 增量（Delta）
//!
//! 同步的最小原子单元：资源在 `[id, next_id)` 的净变化。
//!
//! `Delta` 是纯载体：`payload` 为不透明字节，不解释内容。结构化视图走
//! [`Delta::from_value`] / [`Delta::into_value`]，编解码由负载类型 `T` 的 serde 负责。
//!
//! # 线上序列化（自定义 serde）
//!
//! `Delta` 手写 [`serde::Serialize`] / [`serde::Deserialize`]，直接产出 Web 端
//! 增量的 JSON 形状：`id/next_id/resource_id` 走 base64 不透明串、
//! `payload` 为原样 UTF-8 文本（不展开、不 base64）。**领域 Id 的 i64 不直接上线**，
//! 绕开 JS `Number` 精度问题。payload 内容由发方与收方约定；反序列化只体检区间与 id。
//!
//! 线上 JSON 由 `Delta` 的 serde impl 直出 4 字段（`resource_id/id/next_id/payload`），无需独立 DTO。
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

use serde::de::{self, DeserializeOwned, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

use crate::id::{Id, IdKind, TimeId};
use crate::model::{block_id_from_wire, block_id_to_wire};
use crate::resource::ResourceId;
use crate::DefaultId;

// ============================================================
// Delta
// ============================================================

/// 增量：资源在 `[id, next_id)` 的净变化载体。
///
/// `OFFSET_MS` 与时区 `Id` 保持一致；`resource_id` 复用 [`ResourceId`]
/// 承载包级归属（行级资源 id 已内嵌在各 `RawChange.payload` 的 `__rid`）。
/// 三个 id 字段都是完整 [`Id`]，端点裸时间从 `time_bits()` 取。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delta<const OFFSET_MS: i64> {
    /// 上层归属：目标资源 ID（必填）
    pub resource_id: ResourceId,
    /// 区间起点（闭），`kind = Delta`
    pub id: Id<OFFSET_MS>,
    /// 区间终点（开），也是下一汇总起点，`kind = Delta`
    pub next_id: Id<OFFSET_MS>,
    /// 不透明负载；格式由使用方定义
    pub payload: Vec<u8>,
}

/// 默认时区下的增量（增量链、流程全量变更）。
///
/// 时区真源：[`crate::DEFAULT_TZ_OFFSET_MS`]（即 `const_time::DEFAULT_OFFSET_MS`，当前 UTC+8）。
/// 与 `crate::DefaultId` / `crate::DefaultTimeId` 同属 `Default*` 家族，不设 `System*` 兼容名。
pub type DefaultDelta = Delta<{ crate::DEFAULT_TZ_OFFSET_MS }>;

impl<const OFFSET_MS: i64> Delta<OFFSET_MS> {
    /// 新建增量，字节负载原样存放。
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

    /// 由字节切片构造，切片拷贝进负载。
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

    /// 借用负载字节，不拷贝。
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

    /// 按调用方指定的 `T` 反序列化负载。
    pub fn into_value<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(self.as_bytes())
    }
}

// ============================================================
// 线上 serde：直接产出/消费 4 字段 JSON，无中间 DTO
// ============================================================

/// 线上序列化：4 字段 JSON（三个 id 走 base64 句柄，payload 原样 UTF-8 文本）。
impl<const OFFSET_MS: i64> Serialize for Delta<OFFSET_MS> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let payload = std::str::from_utf8(&self.payload)
            .map_err(serde::ser::Error::custom)?;
        let mut state = serializer.serialize_struct("Delta", 4)?;
        state.serialize_field("resource_id", &block_id_to_wire(self.resource_id.as_i64()))?;
        state.serialize_field("id", &block_id_to_wire(self.id.time_bits()))?;
        state.serialize_field("next_id", &block_id_to_wire(self.next_id.time_bits()))?;
        state.serialize_field("payload", &payload)?;
        state.end()
    }
}

/// 线上反序列化：读 4 字段，做 id/区间体检，payload 原样转字节。
impl<'de, const OFFSET_MS: i64> Deserialize<'de> for Delta<OFFSET_MS> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DeltaVisitor<const OFFSET_MS: i64>;

        impl<'de, const OFFSET_MS: i64> Visitor<'de> for DeltaVisitor<OFFSET_MS> {
            type Value = Delta<OFFSET_MS>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("包含 resource_id/id/next_id/payload 的增量 JSON")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut resource_id: Option<String> = None;
                let mut id: Option<String> = None;
                let mut next_id: Option<String> = None;
                let mut payload: Option<String> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "resource_id" => resource_id = Some(map.next_value()?),
                        "id" => id = Some(map.next_value()?),
                        "next_id" => next_id = Some(map.next_value()?),
                        "payload" => payload = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                let resource_id =
                    resource_id.ok_or_else(|| de::Error::missing_field("resource_id"))?;
                if resource_id.is_empty() {
                    return Err(de::Error::custom("增量缺少 resource_id（上层归属必填）"));
                }
                let resource_id_raw = block_id_from_wire(&resource_id)
                    .ok_or_else(|| de::Error::custom(format!("增量 resource_id 非法：{resource_id}")))?;

                let id = id.ok_or_else(|| de::Error::missing_field("id"))?;
                let id_raw = block_id_from_wire(&id)
                    .ok_or_else(|| de::Error::custom(format!("增量 id 非法：{id}")))?;

                let next_id = next_id.ok_or_else(|| de::Error::missing_field("next_id"))?;
                let next_id_raw = block_id_from_wire(&next_id)
                    .ok_or_else(|| de::Error::custom(format!("增量 next_id 非法：{next_id}")))?;

                if next_id_raw <= id_raw {
                    return Err(de::Error::custom(format!(
                        "增量区间非法：next_id({next_id_raw}) <= id({id_raw})"
                    )));
                }

                let payload = payload.ok_or_else(|| de::Error::missing_field("payload"))?;

                Ok(Delta::from_bytes(
                    ResourceId::new(DefaultId::from_raw(resource_id_raw)),
                    TimeId::new(id_raw).to_id(IdKind::Delta),
                    TimeId::new(next_id_raw).to_id(IdKind::Delta),
                    payload.as_bytes(),
                ))
            }
        }

        deserializer.deserialize_struct(
            "Delta",
            &["resource_id", "id", "next_id", "payload"],
            DeltaVisitor::<OFFSET_MS>,
        )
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
        // 入参已拷贝，改动不影响负载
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
        // 空负载无法解码为 Point，错误原样上抛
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

    // ---------- 自定义 serde（线上 JSON 直出 4 字段）----------

    #[test]
    fn test_serde_wire_json_shape() {
        let changes = normalize_changes(vec![RawChange::alive(150, br#"{"msg":"hi"}"#.to_vec())]);
        let cs = Delta::from_value(rid(OWNER), tid(10), tid(20), &changes).unwrap();

        // 领域 Delta 直接序列化即为线上 JSON
        let direct = serde_json::to_string(&cs).unwrap();

        // 字段断言：base64 句柄 + 原样 payload 文本，不含裸 i64、不展开 changes
        let value: serde_json::Value = serde_json::from_str(&direct).unwrap();
        assert_eq!(value["id"], a11_wire_id(10));
        assert_eq!(value["next_id"], a11_wire_id(20));
        let payload_text = value["payload"].as_str().unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(payload_text).is_ok(),
            "payload 是原样 JSON 文本");
        assert!(value.get("changes").is_none(), "不再有 changes 数组");
    }

    #[test]
    fn test_serde_roundtrip() {
        let changes = normalize_changes(vec![RawChange::alive(150, b"a".to_vec())]);
        let cs = Delta::from_value(rid(OWNER), tid(10), tid(20), &changes).unwrap();
        let json = serde_json::to_string(&cs).unwrap();
        let back: Delta<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, cs, "serde 往返无损");
    }

    #[test]
    fn test_serde_payload_passthrough_roundtrip() {
        let payload = br#"[{"msg":"hi","__rid":150}]"#;
        let cs = Delta::from_bytes(rid(OWNER), tid(100), tid(200), payload);

        let json = serde_json::to_string(&cs).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["resource_id"], a11_wire_id(OWNER));
        assert_eq!(value["id"], a11_wire_id(100));
        assert_eq!(value["next_id"], a11_wire_id(200));
        assert_eq!(value["payload"].as_str().unwrap(), std::str::from_utf8(payload).unwrap());

        let back: Delta<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back.resource_id, rid(OWNER));
        assert_eq!(back.id.time_bits(), 100);
        assert_eq!(back.next_id.time_bits(), 200);
        assert_eq!(back.as_bytes(), payload, "payload 文本原样无损往返");
    }

    #[test]
    fn test_serde_payload_is_plain_text_not_base64() {
        let text = r#"[{"msg":"hi"}]"#;
        let cs = Delta::from_bytes(rid(OWNER), tid(100), tid(200), text.as_bytes());
        let json = serde_json::to_string(&cs).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["payload"].as_str().unwrap(), text, "payload 必须是原样文本，不做 base64");
    }

    #[test]
    fn test_serde_rejects_bad_wire() {
        // 空 resource_id、非法区间、非法 id 均须拒绝；全量包十进制 "0" 起点可解
        let json = |rid_s: &str, id_s: &str, next_s: &str| {
            format!(
                r#"{{"resource_id":"{rid_s}","id":"{id_s}","next_id":"{next_s}","payload":"[]"}}"#
            )
        };
        let rid_wire = block_id_to_wire(OWNER);
        let w100 = block_id_to_wire(100);
        let w200 = block_id_to_wire(200);
        assert!(serde_json::from_str::<Delta<U>>(&json("", &w100, &w200)).is_err());
        assert!(serde_json::from_str::<Delta<U>>(&json(&rid_wire, &w200, &w100)).is_err());
        assert!(serde_json::from_str::<Delta<U>>(&json(&rid_wire, "!!!", &w200)).is_err());
        assert!(serde_json::from_str::<Delta<U>>(&json(&rid_wire, "0", &w200)).is_ok());
    }

    fn a11_wire_id(v: i64) -> serde_json::Value {
        serde_json::Value::String(crate::model::block_id_to_wire(v))
    }
}
