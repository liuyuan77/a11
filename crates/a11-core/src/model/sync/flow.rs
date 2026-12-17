//! 流程单（Flow）
//!
//! 流程的最小原子单元：一张可循环的流转单，传棒不留痕。
//!
//! `Flow` 是纯载体：`payload` 为不透明字节，不解释内容——正文、回程、撤销
//! 都在这一列里，由使用方约定格式。结构化视图走 [`Flow::from_value`] /
//! [`Flow::into_value`]，编解码由负载类型 `T` 的 serde 负责。
//!
//! # 字段（5 列，取代旧 flows 表的 12 列）
//!
//! | 字段 | 语义 |
//! |---|---|
//! | `owner_id` | 拥有人（原 initiator_id 改名、置顶），源头拥有者；闭环 = `to_id` 回到此人 |
//! | `id` | 建单时新建（`IdKind::Flow`），自带创建时间 = 序号 |
//! | `type_id` | 插件 id，作用同资源类型的 `resource_types.id` |
//! | `to_id` | 下一棒接棒人（可为组）；它指向谁，单子就等着谁处理 |
//! | `payload` | 关键内容；在途副本，闭环归还拥有人即清 |
//!
//! # 线上序列化（自定义 serde，仿 [`crate::model::Delta`]）
//!
//! 手写 [`serde::Serialize`] / [`serde::Deserialize`]：5 字段 JSON，
//! 四个 id 走 base64 不透明串（`id` 是裸时间、其余是完整 Id），绕开 JS `Number`
//! 精度问题；`payload` 是 UTF-8 文本字段。领域层始终把 payload 当不透明字节。
//!
//! # 端点 id
//!
//! `id.kind` 固定为 [`IdKind::Flow`]，裸时间从 `time_bits()` 取；
//! 建单分配走 [`TimeId::next_id`]（`ids.next_id(IdKind::Flow)`），时间即序号。

use serde::de::{self, DeserializeOwned, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

use crate::id::{Id, IdKind, TimeId};
use crate::model::{block_id_from_wire, block_id_to_wire};

// ============================================================
// Flow
// ============================================================

/// 流程单：一张可循环的流转单，纯载体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flow {
    /// 拥有人（源头拥有者）——闭环即 to_id 回到此人
    pub owner_id: Id,
    /// 建单时新建的 id（`kind = Flow`），自带创建时间 = 序号
    pub id: Id,
    /// 插件 id（作用同资源类型的 `resource_types.id`）
    pub type_id: Id,
    /// 下一棒接棒人（不再唯一，可为组）
    pub to_id: Id,
    /// 不透明负载：正文 / 回程 / 撤销都在这里，格式由使用方定义
    pub payload: Vec<u8>,
}

impl Flow {
    /// 新建流程单，字节负载原样存放。
    pub fn new(
        owner_id: Id,
        id: Id,
        type_id: Id,
        to_id: Id,
        payload: Vec<u8>,
    ) -> Self {
        Self { owner_id, id, type_id, to_id, payload }
    }

    /// 由字节切片构造，切片拷贝进负载。
    pub fn from_bytes(
        owner_id: Id,
        id: Id,
        type_id: Id,
        to_id: Id,
        bytes: &[u8],
    ) -> Self {
        Self::new(owner_id, id, type_id, to_id, bytes.to_vec())
    }

    /// 建单：用发号器分配 id（`IdKind::Flow`），其余字段直接给。
    ///
    /// id 的低 48 位是分配当时的毫秒时间戳，自带创建时间且单调 = 序号。
    pub fn open(
        ids: &mut TimeId,
        owner_id: Id,
        type_id: Id,
        to_id: Id,
        payload: Vec<u8>,
    ) -> Self {
        let id = ids.next_id(IdKind::Flow);
        Self::new(owner_id, id, type_id, to_id, payload)
    }

    /// 借用负载字节，不拷贝。
    pub fn as_bytes(&self) -> &[u8] {
        &self.payload
    }

    /// 由可序列化值构造（serde_json 编成不透明字节）。
    pub fn from_value<T: Serialize + ?Sized>(
        owner_id: Id,
        id: Id,
        type_id: Id,
        to_id: Id,
        value: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(
            owner_id,
            id,
            type_id,
            to_id,
            serde_json::to_vec(value)?,
        ))
    }

    /// 按调用方指定的 `T` 反序列化负载。
    pub fn into_value<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_slice(self.as_bytes())
    }
}

// ============================================================
// 线上 serde：直接产出/消费 5 字段 JSON，无中间 DTO
// ============================================================

/// web 端通讯序列化：5 字段 JSON。
///
/// `owner_id / type_id / to_id` 是完整 Id（kind 有意义），走 base64 句柄；
/// `id` 是裸时间（kind 固定 Flow）；`payload` 原样写字符串字段，须为 UTF-8 文本。
impl Serialize for Flow {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let payload = std::str::from_utf8(&self.payload)
            .map_err(serde::ser::Error::custom)?;
        let mut state = serializer.serialize_struct("Flow", 5)?;
        state.serialize_field("owner_id", &block_id_to_wire(self.owner_id.as_i64()))?;
        state.serialize_field("id", &block_id_to_wire(self.id.time_bits()))?;
        state.serialize_field("type_id", &block_id_to_wire(self.type_id.as_i64()))?;
        state.serialize_field("to_id", &block_id_to_wire(self.to_id.as_i64()))?;
        state.serialize_field("payload", &payload)?;
        state.end()
    }
}

/// 线上反序列化：读 5 字段，体检 id，payload 原样转字节。
impl<'de> Deserialize<'de> for Flow {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FlowVisitor;

        impl<'de> Visitor<'de> for FlowVisitor {
            type Value = Flow;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("包含 owner_id/id/type_id/to_id/payload 的流程单 JSON")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut owner_id: Option<String> = None;
                let mut id: Option<String> = None;
                let mut type_id: Option<String> = None;
                let mut to_id: Option<String> = None;
                let mut payload: Option<String> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "owner_id" => owner_id = Some(map.next_value()?),
                        "id" => id = Some(map.next_value()?),
                        "type_id" => type_id = Some(map.next_value()?),
                        "to_id" => to_id = Some(map.next_value()?),
                        "payload" => payload = Some(map.next_value()?),
                        _ => {
                            let _: de::IgnoredAny = map.next_value()?;
                        }
                    }
                }

                let take_id = |field: &'static str, val: Option<String>| -> Result<i64, A::Error> {
                    let s = val.ok_or_else(|| de::Error::missing_field(field))?;
                    if s.is_empty() {
                        return Err(de::Error::custom(format!("流程单 {field} 为空")));
                    }
                    block_id_from_wire(&s)
                        .ok_or_else(|| de::Error::custom(format!("流程单 {field} 非法：{s}")))
                };

                let owner_raw = take_id("owner_id", owner_id)?;
                let id_raw = take_id("id", id)?;
                let type_raw = take_id("type_id", type_id)?;
                let to_raw = take_id("to_id", to_id)?;
                let payload = payload.ok_or_else(|| de::Error::missing_field("payload"))?;

                Ok(Flow::from_bytes(
                    Id::from_raw(owner_raw),
                    TimeId::new(id_raw).to_id(IdKind::Flow),
                    Id::from_raw(type_raw),
                    Id::from_raw(to_raw),
                    payload.as_bytes(),
                ))
            }
        }

        deserializer.deserialize_struct(
            "Flow",
            &["owner_id", "id", "type_id", "to_id", "payload"],
            FlowVisitor,
        )
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn id(v: i64, kind: IdKind) -> Id {
        TimeId::new(v).to_id(kind)
    }

    fn sample() -> Flow {
        Flow::new(
            id(100, IdKind::User),
            id(200, IdKind::Flow),
            id(3, IdKind::Resource),
            id(300, IdKind::Group),
            br#"{"msg":"hi"}"#.to_vec(),
        )
    }

    #[test]
    fn test_fields_roundtrip() {
        let f = sample();
        assert_eq!(f.owner_id, id(100, IdKind::User));
        assert_eq!(f.id.time_bits(), 200);
        assert_eq!(f.type_id, id(3, IdKind::Resource));
        assert_eq!(f.to_id, id(300, IdKind::Group));
        assert_eq!(f.as_bytes(), br#"{"msg":"hi"}"#);
    }

    #[test]
    fn test_open_allocates_flow_id_with_time() {
        let mut ids = TimeId::new(0);
        let f = Flow::open(
            &mut ids,
            id(100, IdKind::User),
            id(3, IdKind::Resource),
            id(100, IdKind::User),
            Vec::new(),
        );
        assert_eq!(f.id.kind_bits(), IdKind::Flow as u16);
        assert!(f.id.time_bits() > 0, "id 自带创建时间");
    }

    #[test]
    fn test_value_roundtrip() {
        let payload = vec![("a", 1i32), ("b", 2)];
        let f = Flow::from_value(
            id(100, IdKind::User),
            id(200, IdKind::Flow),
            id(3, IdKind::Resource),
            id(300, IdKind::Group),
            &payload,
        )
        .unwrap();
        let back: Vec<(String, i32)> = f.into_value().unwrap();
        assert_eq!(back.len(), 2);
    }

    #[test]
    fn test_wire_json_shape() {
        let f = sample();
        let json = serde_json::to_string(&f).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v.as_object().unwrap().len(), 5, "恰好 5 字段");
        assert_eq!(v["owner_id"], crate::model::block_id_to_wire(id(100, IdKind::User).as_i64()));
        assert_eq!(v["id"], crate::model::block_id_to_wire(200));
        assert_eq!(v["type_id"], crate::model::block_id_to_wire(id(3, IdKind::Resource).as_i64()));
        assert_eq!(v["to_id"], crate::model::block_id_to_wire(id(300, IdKind::Group).as_i64()));
        assert_eq!(v["payload"].as_str().unwrap(), r#"{"msg":"hi"}"#, "payload 原样文本");
    }

    #[test]
    fn test_serde_roundtrip() {
        let f = sample();
        let json = serde_json::to_string(&f).unwrap();
        let back: Flow = serde_json::from_str(&json).unwrap();
        assert_eq!(back, f, "serde 往返无损");
    }

    #[test]
    fn test_reject_bad_wire() {
        let json = |owner: &str, id_: &str, ty: &str, to: &str| {
            format!(
                r#"{{"owner_id":"{owner}","id":"{id_}","type_id":"{ty}","to_id":"{to}","payload":"[]"}}"#
            )
        };
        let w = |v: i64, k: IdKind| crate::model::block_id_to_wire(id(v, k).as_i64());
        assert!(serde_json::from_str::<Flow>(&json("", &w(200, IdKind::Flow), &w(3, IdKind::Resource), &w(300, IdKind::Group))).is_err());
        assert!(serde_json::from_str::<Flow>(&json(&w(100, IdKind::User), "!!!", &w(3, IdKind::Resource), &w(300, IdKind::Group))).is_err());
        assert!(serde_json::from_str::<Flow>(&json(&w(100, IdKind::User), &w(200, IdKind::Flow), &w(3, IdKind::Resource), &w(300, IdKind::Group))).is_ok());
    }
}
