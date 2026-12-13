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
//! - **块协议内部句柄**（Web 增量包 `WebDelta` 的 id/end/resource、块游标）：统一 **base64**
//!   字符串，作为不透明句柄回传，前端不做数值解读。编解码用本文件专有的
//!   `block_id_to_wire` / `block_id_from_wire`，**不影响全局 `id_string` / `parse_id`**。
//! - **工号 / 身份标识**（`Login.id` / `UserView.id` 等）：保持**十进制**，
//!   走全站共用的 `id_string` / `parse_id` / `to_wire` / `to_raw`，方便人工输入核对。
//!
//! 两者按用途判定、互不混用：改块的承载不动工号，改工号不动块。

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::id::Id;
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
/// 用于 `WebDelta.id/next_id`（即 `Delta` 线上形状）：这些是内部句柄，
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
/// - `payload`：base64 编码的原始字节，内容由资源类型决定（消息场景为序列化的 Message JSON）；
///   行资源 id 已内嵌在 payload 的 `__rid`，不单列传输字段。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireChange {
    pub op: u8,
    pub payload: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::IdKind;

    #[test]
    fn test_id_roundtrip() {
        let id = DefaultId::from_raw(((IdKind::Group as i64) << 48) | 12345);
        let s = id_string(id);
        assert_eq!(parse_id(&s), Some(id));
        assert_eq!(parse_id("not-a-number"), None);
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
    fn test_wire_change_delete_has_op_and_rid() {
        let change = crate::sync::RawChange::new(crate::model::ChangeOp::Delete, 150, vec![]);
        assert_eq!(change.op, crate::model::ChangeOp::Delete);
        // 删除行也带 rid，操作由 op 给出
        assert_eq!(change.resource_id(), Some(150));
    }
}
