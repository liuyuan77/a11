//! 实体聚合与线上视图
//!
//! 领域实体（User / Group / Terminal / Relation）定义在 `principal`，
//! 这里给出消息实体与「服务端 → 前端」的会话视图。
//!
//! # 线上 id 为什么是字符串
//!
//! 领域 Id 是 i64 位编码，最大值约 4.6×10^18，超过 JS `Number` 的安全整数
//! （2^53）。因此线上 JSON 用 id 的十进制字符串承载，前端无需改动；
//! 在服务端收发边界用 `id_string()` / `parse_id()` 做转换。

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::id::Id;
use crate::time::Timezone;

/// 线上 payload 使用的 base64 引擎（标准字母表，带 padding）。
fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// 领域 Id → 线上字符串
pub fn id_string(id: Id<{ Timezone::BEIJING }>) -> String {
    id.as_i64().to_string()
}

/// 线上字符串 → 领域 Id（非法串返回 None）
pub fn parse_id(s: &str) -> Option<Id<{ Timezone::BEIJING }>> {
    s.parse::<i64>().ok().map(Id::from_raw)
}

/// 消息实体。线上的 id / conv_id / sender_id 均为十进制字符串。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub conv_id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub content: String,
    pub created_at: String,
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
/// - `op`：操作类型数字（1 增 / 2 改 / 3 删 / 4 修改标记），见 `sync::ChangeOp`。
/// - `resource`：资源 id 十进制字符串（恒为正，不再靠负数表示删除），避免 JS 精度丢失。
/// - `payload`：base64 编码的原始字节，内容由资源类型决定（消息场景为序列化的 Message JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChange {
    pub op: u8,
    pub resource: String,
    pub payload: String,
}

/// 线上数据块：领域 `sync::Block` 的传输视图，结构与领域一致（id/end/changes）。
///
/// `id`、`end` 为完整资源 id 的十进制字符串，`[id, end)` 左闭右开；
/// 服务端构造领域块时以完整 id 作为区间坐标（id 天然单调，数值比较自洽），
/// 因此这里直接取 `TimeId` 的 i64 值即可作为前端可对照、可回传的游标。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireBlock {
    pub id: String,
    pub end: String,
    pub changes: Vec<WireChange>,
}

impl WireBlock {
    /// 领域块 → 线上块。所有 id 以十进制字符串承载，payload 转 base64。
    pub fn from_domain(block: &crate::sync::BeijingBlock) -> Self {
        Self {
            id: block.id.as_i64().to_string(),
            end: block.end.as_i64().to_string(),
            changes: block
                .changes
                .iter()
                .map(|c| WireChange {
                    op: c.op.as_u8(),
                    resource: c.resource.time_id.as_i64().to_string(),
                    payload: b64().encode(&c.payload),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::{IdKind, TimeId};
    use crate::resource::ResourceId;
    use crate::sync::{Block, Changes, RawChange};

    #[test]
    fn test_id_roundtrip() {
        let id = TimeId::<{ Timezone::BEIJING }>::new(12345).to_id(IdKind::Group);
        let s = id_string(id);
        assert_eq!(parse_id(&s), Some(id));
        assert_eq!(parse_id("not-a-number"), None);
    }

    #[test]
    fn test_wire_block_from_domain() {
        use crate::time::BEIJING_OFFSET_MS as U;
        let start = TimeId::<U>::new(100);
        let end = TimeId::<U>::new(200);
        let rid = ResourceId::new(TimeId::<U>::new(150));
        let changes = Changes::from_vec(vec![RawChange::alive(rid, b"hello".to_vec())]);
        let block = Block::new(start, end, changes);

        let wire = WireBlock::from_domain(&block);
        assert_eq!(wire.id, "100");
        assert_eq!(wire.end, "200");
        assert_eq!(wire.changes.len(), 1);
        assert_eq!(wire.changes[0].resource, "150");
        assert_eq!(b64().decode(&wire.changes[0].payload).unwrap(), b"hello");
    }

    #[test]
    fn test_wire_change_delete_has_op_and_positive_id() {
        use crate::time::BEIJING_OFFSET_MS as U;
        let rid = ResourceId::new(TimeId::<U>::new(150));
        let change = RawChange::delete(rid);
        assert_eq!(change.op, crate::sync::ChangeOp::Delete);
        // id 恒为正，操作由 op 给出
        assert_eq!(change.resource.time_id.as_i64(), 150);
        assert!(change.payload.is_empty());
    }

    #[test]
    fn test_wire_block_carries_op() {
        use crate::time::BEIJING_OFFSET_MS as U;
        let start = TimeId::<U>::new(100);
        let end = TimeId::<U>::new(200);
        let changes = Changes::from_vec(vec![
            RawChange::insert(ResourceId::new(TimeId::<U>::new(150)), b"a".to_vec()),
            RawChange::delete(ResourceId::new(TimeId::<U>::new(160))),
        ]);
        let wire = WireBlock::from_domain(&Block::new(start, end, changes));
        assert_eq!(wire.changes[0].op, 1);
        assert_eq!(wire.changes[1].op, 3);
        assert_eq!(wire.changes[1].resource, "160");
    }
}
