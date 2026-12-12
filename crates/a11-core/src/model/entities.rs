//! 实体聚合与线上视图
//!
//! 领域实体（User / Group / Terminal / Relation）定义在 `principal`，
//! 这里给出消息实体与「服务端 → 前端」的会话视图。
//!
//! # 线上 id 为什么是字符串
//!
//! 领域 Id 是 i64 位编码，最大值约 4.6×10^18，超过 JS `Number` 的安全整数
//! （2^53）。因此线上 JSON 用字符串承载。
//!
//! ## 两类 id 承载（12/05 定稿，见知识库《IT资源库与服务器身份设计定稿说明》6.6）
//!
//! - **块协议内部句柄**（`WireDelta` 的 id/end/resource、块游标）：统一 **base64**
//!   字符串，作为不透明句柄回传，前端不做数值解读。编解码用本文件专有的
//!   `encode_wire_id` / `decode_wire_id`，**不影响全局 `id_string` / `parse_id`**。
//! - **工号 / 身份标识**（`Login.id` / `UserView.id` 等）：保持**十进制**，
//!   走全站共用的 `id_string` / `parse_id` / `to_wire` / `to_raw`，方便人工输入核对。
//!
//! 两者按用途判定、互不混用：改块的承载不动工号，改工号不动块。

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::id::{Id, IdKind, TimeId};
use crate::DefaultId;

/// 线上 payload 使用的 base64 引擎（标准字母表，带 padding）。
fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// 领域 Id → 线上字符串（**十进制**；用于工号 / 消息 / 部门等全站句柄）
pub fn id_string(id: DefaultId) -> String {
    id.as_i64().to_string()
}

/// 线上字符串 → 领域 Id（**十进制**；非法串返回 None）
pub fn parse_id(s: &str) -> Option<DefaultId> {
    s.parse::<i64>().ok().map(Id::from_raw)
}

// ============================================================
// 块协议专用 id 承载（base64；与全站十进制 id_string/parse_id 隔离）
// ============================================================

/// 块协议 id（i64）→ 线上 base64 字符串。
///
/// 用于 `WireDelta.id/end` 与 `WireChange.resource`：这些是内部句柄，
/// 前端当不透明串回传、不做数值解读。工号等身份标识不走这里。
pub fn block_id_to_wire(raw: i64) -> String {
    b64().encode(raw.to_le_bytes())
}

/// payload 裸字节 → 线上 base64 串（与块 id 同一编码口径，标准字母表带 padding）。
///
/// 客户端（asset 直传、hr_sync）出站时用它编码 `WireChange.payload`；
/// 服务端 `into_domain` / 各资源 codec 用对应解码还原。
pub fn payload_to_wire(bytes: &[u8]) -> String {
    b64().encode(bytes)
}

/// 线上块 id 字符串 → i64。
///
/// 优先按 base64 解（新协议，8 字节小端）；若为**纯十进制串**则按十进制解——
/// 兼容全量包哨兵 `"0"`（不编码直接传）与历史库里已存的十进制块。
/// 两种都失败返回 None。
pub fn block_id_from_wire(s: &str) -> Option<i64> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<i64>().ok();
    }
    let bytes = b64().decode(s).ok()?;
    let arr: [u8; 8] = bytes.try_into().ok()?;
    Some(i64::from_le_bytes(arr))
}

/// 消息实体。线上的 id / conv_id / sender_id 均为十进制字符串。
///
/// `state` 表达消息自身的命运（消息是会话资源的块内容，块不可变，撤回只能
/// 追加「作废」事实而不是删除行）：
/// - 0 = 正常
/// - 2 = 已撤回（内容以"已撤回"呈现，正文不再展示）
///
/// 老客户端没有该字段，故 `default`；老库读出来是 0。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub conv_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub content: String,
    pub created_at: String,
    #[serde(default)]
    pub state: i64,
}

/// 服务端下发的会话视图。
///
/// 领域上会话就是 Group（id + name），成员由 Relation 表达；
/// 这里把成员 id 一并下发，供前端展示会话名与成员数。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConversation {
    pub id: String,
    pub name: String,
    pub members: Vec<String>,
    pub created_at: String,
}

// ============================================================
// 增量同步的线上视图
// ============================================================

/// 线上变更项：领域 `sync::RawChange` 的传输视图。
///
/// - `op`：操作类型数字（1 增 / 2 改 / 3 删 / 4 修改标记），见 `model::ChangeOp`。
/// - `resource`：资源 id 十进制字符串（恒为正，不再靠负数表示删除），避免 JS 精度丢失。
/// - `payload`：base64 编码的原始字节，内容由资源类型决定（消息场景为序列化的 Message JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChange {
    pub op: u8,
    pub resource: String,
    pub payload: String,
}

/// 线上增量包：领域 `sync::Delta` 的传输视图。
///
/// - `resource_id`：这块是谁的货（目标资源 id），base64(8 字节小端) 承载；
///   服务器据此查路由分发、终端据此做接收身份比对。
/// - `id` / `next_id`：资源内序号，左闭右开 `[id, next_id)`，base64 承载；
///   前端当不透明串回传，不做数值解读。
/// - `changes`：净变化集合。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireDelta {
    pub resource_id: String,
    pub id: String,
    pub next_id: String,
    pub changes: Vec<WireChange>,
}

impl WireDelta {
    /// 领域增量包 → 线上增量包。resource_id / id / next_id / change.resource
    /// 以 base64 承载，payload 转 base64。
    ///
    /// 领域 `Delta.payload` 是不透明字节；这里显式按 `Vec<RawChange>` 解码，
    /// 再转成线上结构。编解码知识属于**转换层**，不属于 `Delta` 本身。
    pub fn from_domain(cs: &crate::sync::SystemDelta) -> Result<Self, String> {
        use crate::sync::RawChange;
        let items: Vec<RawChange> = cs
            .into_value()
            .map_err(|e| format!("增量包载荷解码失败：{e}"))?;
        Ok(Self {
            resource_id: block_id_to_wire(cs.resource_id.as_i64()),
            id: block_id_to_wire(cs.id.time_bits()),
            next_id: block_id_to_wire(cs.next_id.time_bits()),
            changes: items
                .iter()
                .map(|c| WireChange {
                    op: c.op.as_u8(),
                    resource: block_id_to_wire(c.resource.as_i64()),
                    payload: b64().encode(&c.payload),
                })
                .collect(),
        })
    }

    /// 线上增量包 → 领域增量包（base64 与十进制均可解，见 [`block_id_from_wire`]）。
    ///
    /// 校验：resource_id 必填且可解、op ∈ 1..=4、change.resource 合法且为正、
    /// 区间非空（next_id > id）、payload base64 合法；
    /// 同一 resource 的重复 change 由 [`normalize_changes`] 去重（后者覆盖）。
    pub fn into_domain(&self) -> Result<crate::sync::SystemDelta, String> {
        use crate::model::{ChangeOp, ResourceId};
        use crate::sync::{normalize_changes, Delta, RawChange};

        if self.resource_id.is_empty() {
            return Err("块缺少 resource_id（上层归属必填）".to_string());
        }
        let resource_id_raw = block_id_from_wire(&self.resource_id)
            .ok_or_else(|| format!("块 resource_id 非法：{}", self.resource_id))?;
        let id_raw = block_id_from_wire(&self.id)
            .ok_or_else(|| format!("块 id 非法：{}", self.id))?;
        let next_id_raw = block_id_from_wire(&self.next_id)
            .ok_or_else(|| format!("块 next_id 非法：{}", self.next_id))?;
        if next_id_raw <= id_raw {
            return Err(format!("块区间非法：next_id({next_id_raw}) <= id({id_raw})"));
        }

        let mut changes = Vec::with_capacity(self.changes.len());
        for c in &self.changes {
            let op = ChangeOp::from_u8(c.op)
                .ok_or_else(|| format!("非法 op：{}", c.op))?;
            let res_raw = block_id_from_wire(&c.resource)
                .ok_or_else(|| format!("资源 id 非法：{}", c.resource))?;
            if res_raw <= 0 {
                return Err(format!("资源 id 必须为正：{res_raw}"));
            }
            let payload = b64()
                .decode(&c.payload)
                .map_err(|_| format!("payload base64 非法：{}", c.resource))?;
            let resource = ResourceId::new(DefaultId::from_raw(res_raw));
            changes.push(RawChange { op, resource, payload });
        }

        Delta::from_value(
            ResourceId::new(DefaultId::from_raw(resource_id_raw)),
            TimeId::new(id_raw).to_id(IdKind::Delta),
            TimeId::new(next_id_raw).to_id(IdKind::Delta),
            &normalize_changes(changes),
        )
        .map_err(|e| format!("增量包载荷编码失败：{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::IdKind;
    use crate::resource::ResourceId;
    use crate::sync::{normalize_changes, Delta, RawChange};

    const OWNER: i64 = 123456;

    fn rid(v: i64) -> ResourceId {
        ResourceId::new(DefaultId::from_raw(v))
    }

    #[test]
    fn test_id_roundtrip() {
        let id = DefaultId::from_raw(((IdKind::Group as i64) << 48) | 12345);
        let s = id_string(id);
        assert_eq!(parse_id(&s), Some(id));
        assert_eq!(parse_id("not-a-number"), None);
    }

    #[test]
    fn test_wire_changes_from_domain_base64_and_roundtrip() {
        let start = TimeId::new(100).to_id(IdKind::Delta);
        let next = TimeId::new(200).to_id(IdKind::Delta);
        let owner = rid(OWNER);
        let change_res = ResourceId::new(DefaultId::from_raw(150));
        let changes = normalize_changes(vec![RawChange::alive(change_res, b"hello".to_vec())]);
        let cs = Delta::from_value(owner, start, next, &changes).unwrap();

        let wire = WireDelta::from_domain(&cs).unwrap();
        // resource_id/id/next_id/resource 走 base64（块协议专用），不再是裸十进制
        assert_eq!(wire.resource_id, block_id_to_wire(OWNER));
        assert_eq!(wire.id, block_id_to_wire(100));
        assert_eq!(wire.next_id, block_id_to_wire(200));
        assert_ne!(wire.id, "100");
        assert_eq!(wire.changes.len(), 1);
        assert_eq!(wire.changes[0].resource, block_id_to_wire(150));
        assert_eq!(b64().decode(&wire.changes[0].payload).unwrap(), b"hello");

        // 反向：domain → wire → domain 无损往返
        let back = wire.into_domain().unwrap();
        assert_eq!(back.resource_id, owner);
        assert_eq!(back.id.time_bits(), 100);
        assert_eq!(back.next_id.time_bits(), 200);
        let back_items: Vec<RawChange> = back.into_value().unwrap();
        assert_eq!(back_items.len(), 1);
        let found = back_items.iter().find(|c| c.abs_id() == 150).unwrap();
        assert_eq!(found.payload, b"hello");
    }

    #[test]
    fn test_block_id_from_wire_compat_and_invalid() {
        // 新协议 base64
        assert_eq!(block_id_from_wire(&block_id_to_wire(281474976710656)), Some(281474976710656));
        assert_eq!(block_id_from_wire(&block_id_to_wire(0)), Some(0));
        // 兼容裸十进制（全量包 "0" 与历史十进制块）
        assert_eq!(block_id_from_wire("0"), Some(0));
        assert_eq!(block_id_from_wire("999"), Some(999));
        // 非法串
        assert_eq!(block_id_from_wire(""), None);
        assert_eq!(block_id_from_wire("not-a-number"), None);
        assert_eq!(block_id_from_wire("abc"), None); // 非 8 字节 base64
    }

    #[test]
    fn test_wire_changes_into_domain_rejects_bad() {
        fn wire(
            resource_id: &str,
            id: &str,
            next_id: &str,
            op: u8,
            res: &str,
            payload: &str,
        ) -> WireDelta {
            WireDelta {
                resource_id: resource_id.to_string(),
                id: id.to_string(),
                next_id: next_id.to_string(),
                changes: vec![WireChange {
                    op,
                    resource: res.to_string(),
                    payload: payload.to_string(),
                }],
            }
        }
        let rid_wire = block_id_to_wire(OWNER);
        // 缺 resource_id（上层归属必填）
        assert!(wire("", "100", "200", 1, "150", "aGVsbG8=").into_domain().is_err());
        // 非法区间
        assert!(wire(&rid_wire, "200", "100", 1, "150", "aGVsbG8=").into_domain().is_err());
        // 非法 op
        assert!(wire(&rid_wire, "100", "200", 9, "150", "aGVsbG8=").into_domain().is_err());
        // 非法 payload base64
        assert!(wire(&rid_wire, "100", "200", 1, "150", "!!!").into_domain().is_err());
        // 全量包十进制 "0" 作起点可解
        assert!(wire(&rid_wire, "0", "200", 1, "150", "aGVsbG8=").into_domain().is_ok());
    }

    #[test]
    fn test_wire_change_delete_has_op_and_positive_id() {
        let rid = ResourceId::new(DefaultId::from_raw(150));
        let change = RawChange { op: crate::model::ChangeOp::Delete, resource: rid, payload: vec![] };
        assert_eq!(change.op, crate::model::ChangeOp::Delete);
        // id 恒为正，操作由 op 给出
        assert_eq!(change.resource.as_i64(), 150);
        assert!(change.payload.is_empty());
    }

    #[test]
    fn test_wire_changes_carries_op() {
        let start = TimeId::new(100).to_id(IdKind::Delta);
        let next = TimeId::new(200).to_id(IdKind::Delta);
        let changes = normalize_changes(vec![
            RawChange {
                op: crate::model::ChangeOp::Insert,
                resource: ResourceId::new(DefaultId::from_raw(150)),
                payload: b"a".to_vec(),
            },
            RawChange {
                op: crate::model::ChangeOp::Delete,
                resource: ResourceId::new(DefaultId::from_raw(160)),
                payload: vec![],
            },
        ]);
        let cs = Delta::from_value(rid(OWNER), start, next, &changes).unwrap();
        let wire = WireDelta::from_domain(&cs).unwrap();
        assert_eq!(wire.resource_id, block_id_to_wire(OWNER));
        assert_eq!(wire.changes[0].op, 1);
        assert_eq!(wire.changes[1].op, 3);
        assert_eq!(wire.changes[1].resource, block_id_to_wire(160));
    }
}
