//! 实体聚合与线上视图
//!
//! 领域实体（User / Group / Terminal / Relation）定义在 `principal`，
//! 这里给出消息实体与「A11服务 → 前端」的会话视图。
//!
//! # 线上 id 为什么是字符串
//!
//! 领域 Id 是 i64 位编码，最大值约 4.6×10^18，超过 JS `Number` 的安全整数
//! （2^53）。因此线上 JSON 用字符串承载。
//!
//! ## 两类 id 承载（12/05 定稿，12/13 升级，见知识库《IT资源库与服务器身份设计定稿说明》6.6）
//!
//! - **领域 `Id` 的线上 serde**（`Id` 自身）：统一 **base64**
//!   （8 字节小端），Web 世界所有 i64 一律 base64，前端不做数值解读。
//!   编解码原语在 `id::{wire_encode, wire_decode}`，`Id` 的 Serialize/Deserialize
//!   与本文件的 `block_id_to_wire` / `block_id_from_wire` 共用该口径。
//! - **反序列化现场切换**：`Id` 的 Deserialize 与 `block_id_from_wire` 同时接受
//!   base64 串、纯十进制串与裸 i64 数字，前端可在两种口径间现场切换。
//! - **工号 / 身份标识**（`Login.id` / `UserView.id` 等）：仍走十进制
//!   `id_string` / `parse_id` / `to_wire` / `to_raw`，方便人工输入核对；
//!   这是**录入路径**，与 `Id` 的线上 serde 是两回事、互不干扰。

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::id::{wire_decode, wire_encode, Id};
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
// 增量协议专用 id 承载（base64；与全站十进制 id_string/parse_id 隔离）
// ============================================================

/// 增量协议 id（i64）→ 线上 base64 字符串。
///
/// 用于 `Delta` 线上形状的 `id/next_id`：这些是内部句柄，
/// 前端当不透明串回传、不做数值解读。工号等身份标识不走这里。
pub fn block_id_to_wire(raw: i64) -> String {
    wire_encode(raw)
}

/// 裸字节 → base64 串（标准字母表带 padding）。
///
/// **当前全仓无调用点**：A11桌面走 HTTPS + `ClientMsg` JSON（与 web 端同一协议），
/// payload 同样是 UTF-8 文本、不需要 base64，原样透传见 `sync::Delta`。
/// 只有 `id`/`next_id`/`resource_id` 三个句柄走 base64（见 `block_id_to_wire`），
/// 目的是绕开 JS `Number` 精度，与 payload 无关。
pub fn payload_to_wire(bytes: &[u8]) -> String {
    b64().encode(bytes)
}

/// 线上增量 id 字符串 → i64。
///
/// 优先按 base64 解（新协议，8 字节小端）；若为**纯十进制串**则按十进制解——
/// 兼容全量包哨兵 `"0"`（不编码直接传）与历史库里已存的十进制增量。
/// 两种都失败返回 None。
pub fn block_id_from_wire(s: &str) -> Option<i64> {
    wire_decode(s)
}

/// 消息实体。线上的 id / conv_id / sender_id 均为十进制字符串。
///
/// `state` 表达消息自身的命运（消息是会话资源的增量内容，增量不可变，撤回只能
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
    /// 部门公告的签收倒计数（普通聊天消息为 None，序列化时省略，不影响线上旧形状）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<NoticeMeta>,
}

/// 部门公告的签收统计：服务器在流程单上递减 `pending` 后逐次推送。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoticeMeta {
    /// 开单时部门直接成员总数（固定分母）
    pub ack_total: usize,
    /// 剩余未签收人数（确认一个少一个）
    pub ack_pending: usize,
    /// 是否已收齐 / 拥有者提前终结
    pub ack_done: bool,
}

/// A11服务下发的会话视图。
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
        // 兼容裸十进制（全量包 "0" 与历史十进制增量）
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
