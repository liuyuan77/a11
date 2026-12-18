//! 通讯录、会话与消息：用户列表、建会话、发消息、历史分页、增量。
//!
//! 权限约定：私聊（2 人）任何登录用户可建；群聊（≥3 人）仅管理员可建；
//! 拉历史 / 发消息必须是会话成员。
//!
//! # 聊天 = 流程单即正文（批次2 · 2026-12-18，取代旧的"会话资源+送达游标"）
//!
//! 服务器无聊天库：`a11_message.db`、`messages`、`msg_cursors` 全部废除。
//! 聊天正文就是 `chat_message` 流程单 payload 里的 content（§三·补二 / §八）：
//! - 发送 = 上行即闭环，正文存进流程单，服务器收到即"安全发出"；
//! - 历史 / 增量 = 从流程单还原，不靠送达游标（§七）；
//! - 撤回 = 同一张单追加回程，按窗口判定，把 payload 内消息 state 标 2。
//!
//! 长期留存是女娲桌面落地时的客户端本地库（消息=发送者/流程 id/流程 payload），
//! 服务器只在途保留、闭环即清。当前 demo 前端的历史/增量仍从流程单读取以维持可用。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{
    Delta, Id, IdKind, Message, ServerConversation as Conversation, ServerMsg,
    SystemTimeId,
};

use crate::flow_engine::{self, FlowSpec, FLOW_CLOSED, FLOW_REJECTED, TYPE_CHAT_RECALL};
use crate::query::{conversations_snapshot, create_conv, users_snapshot};
use crate::state::{send_to, AppState, Session};
use crate::util::{datetime_of_id, now, to_raw, to_wire};

/// 消息 id 的低 48 位是「自 2000-03-01 起的毫秒」，与 `datetime_i64()` 同基准，
/// 撤回窗口可直接相减。这里写死掩码，避免为取一个常量而多引一层模块。
const TIME_MASK_48: i64 = (1i64 << 48) - 1;

/// 消息状态：0 正常 / 2 已撤回（作废）。与 `Message.state` 同口径。
const MSG_OK: i64 = 0;
const MSG_RECALLED: i64 = 2;

/// 校验聊天所依赖的组织表结构就绪（**只校验、不建表**）。
///
/// 会话库 a11_message.db 已于 2026-12-18 废除：正文随流程单在途流转、闭环即清；
/// 群=部门、好友=员工，principal 直接走中心库 departments/department_members/users，
/// 不设独立组表。服务端不再 ALTER/CREATE，缺结构直接报错要求重建库。
pub(crate) fn ensure_chat_tables(state: &AppState) -> Result<()> {
    let mut ready = state.chat_ready.lock().unwrap();
    if *ready {
        return Ok(());
    }
    let db = state.db.lock().unwrap();
    for table in ["departments", "department_members"] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name=?1",
            params![table],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!("中心库缺少组织表 main.{table}；请用盘古工具重建库"));
        }
    }
    *ready = true;
    Ok(())
}

/// 会话显示名（群=部门，取 departments.name；私聊部门名为空，前端按成员名拼）。
fn conv_name_of(state: &AppState, conv_raw: i64) -> Result<String> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT name FROM departments WHERE id=?1",
            params![conv_raw],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// 全量用户列表（前端通讯录）。
pub(crate) fn list_users(state: &AppState) -> Result<Vec<ServerMsg>> {
    Ok(vec![ServerMsg::Users {
        users: users_snapshot(state)?,
    }])
}

/// 当前用户参与的会话列表。
pub(crate) fn list_conversations(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let uid = session.current_uid()?;
    Ok(vec![ServerMsg::Conversations {
        conversations: conversations_snapshot(state, &uid)?,
    }])
}

/// 建会话：2 人为私聊（同对用户间复用已有会话），≥3 人为群聊（仅管理员）。
pub(crate) fn create_conversation(
    state: &AppState,
    session: &Arc<Session>,
    name: &str,
    member_ids: Vec<String>,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let mut others: Vec<String> = member_ids;
    others.sort();
    others.dedup();
    others.retain(|m| m != &me);
    if others.is_empty() {
        return Err(anyhow!("请选择成员"));
    }
    let mut others_raw: Vec<i64> = others
        .iter()
        .map(|m| to_raw(m))
        .collect::<Result<Vec<_>>>()?;
    others_raw.sort_unstable();
    others_raw.dedup();

    let mut members_raw = others_raw.clone();
    members_raw.push(me_raw);
    members_raw.sort_unstable();

    {
        let db = state.db.lock().unwrap();
        for m in &members_raw {
            let exists: Option<i64> = db
                .query_row("SELECT 1 FROM users WHERE id=?1", params![m], |r| r.get(0))
                .optional()?;
            if exists.is_none() {
                return Err(anyhow!("成员不存在"));
            }
        }
    }

    let conv = if members_raw.len() == 2 {
        let existing: Option<(i64, String)> = {
            let db = state.db.lock().unwrap();
            let other = others_raw[0];
            db.query_row(
                "SELECT d.id, d.name FROM departments d
                 WHERE (SELECT COUNT(*) FROM department_members m WHERE m.dept_id=d.id)=2
                   AND EXISTS (SELECT 1 FROM department_members m WHERE m.dept_id=d.id AND m.user_id=?1)
                   AND EXISTS (SELECT 1 FROM department_members m WHERE m.dept_id=d.id AND m.user_id=?2)
                 LIMIT 1",
                params![me_raw, other],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        if let Some((id_raw, cname)) = existing {
            Conversation {
                id: to_wire(id_raw),
                name: cname,
                members: members_raw.iter().map(|&m| to_wire(m)).collect(),
                created_at: datetime_of_id(id_raw),
            }
        } else {
            create_conv(state, "", &members_raw)?
        }
    } else {
        create_conv(state, name, &members_raw)?
    };

    for m in &conv.members {
        send_to(
            state,
            m,
            ServerMsg::ConversationCreated {
                conversation: conv.clone(),
            },
        );
    }
    Ok(Vec::new())
}

/// 发消息 = **上行流程**（客户端 → 服务器）。
///
/// 服务器一收到即闭环，这一刻就是"安全发出"，与对方读没读无关。
/// 随后走下行：消息写进**会话资源**的增量（owner = `Server:id`），
/// 成员按读权限拉取——服务器是会话资源的 owner，写权免设备比对。
pub(crate) fn send_message(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    content: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    let content = content.trim().to_string();
    if content.is_empty() {
        return Err(anyhow!("消息不能为空"));
    }
    ensure_chat_tables(state)?;
    let (members_raw, sender_name) = {
        let db = state.db.lock().unwrap();
        let in_conv: Option<i64> = db
            .query_row(
                "SELECT 1 FROM department_members WHERE dept_id=?1 AND user_id=?2",
                params![conv_raw, me_raw],
                |r| r.get(0),
            )
            .optional()?;
        if in_conv.is_none() {
            return Err(anyhow!("你不是该会话成员"));
        }
        let mut stmt = db.prepare("SELECT user_id FROM department_members WHERE dept_id=?1")?;
        let members = stmt
            .query_map(params![conv_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let sender_name: String = db.query_row(
            "SELECT name FROM users WHERE id=?1",
            params![me_raw],
            |r| r.get(0),
        )?;
        (members, sender_name)
    };

    let id = state.new_id(IdKind::Resource);
    let msg = Message {
        id: id.clone(),
        conv_id: conv_id.to_string(),
        sender_id: me.clone(),
        sender_name,
        content,
        created_at: now(),
        state: MSG_OK,
    };

    // 上行即闭环：聊天正文存进 `chat_message` 流程单 payload（服务器不留独立正文表）。
    // 服务器收到即闭环，这一刻就是"安全发出"，与对方读没读无关。
    let flow_id = flow_engine::store_chat_message(state, &msg)?;
    let server = flow_engine::server_id(state)?;
    flow_engine::close_flow(
        state,
        flow_id,
        FLOW_CLOSED,
        "sent",
        server,
        server,
        "ack",
        "服务器收到即安全发出",
    )?;

    // 实时推送：只对**在线**会话推一次，离线者由客户端本地库/后续增量承载。
    // 服务器无送达游标（§七），这里只做在线即时投送，不记任何送达事实。
    for &m in &members_raw {
        let mid = to_wire(m);
        let token_of = {
            let online = state.online.lock().unwrap();
            online.get(&mid).cloned()
        };
        if let Some(t) = token_of {
            let target = {
                let sessions = state.sessions.lock().unwrap();
                sessions.get(&t).cloned()
            };
            if let Some(s) = target {
                s.push(ServerMsg::Message { message: msg.clone() });
            }
        }
    }
    state.audit(
        "chat_upstream_closed",
        &me,
        &format!("message={id} flow={} conv={conv_id}", to_wire(flow_id)),
    );
    Ok(vec![ServerMsg::MessageAck {
        message_id: id,
        flow_id: to_wire(flow_id),
    }])
}

/// 撤回消息 = **同一张流程单上追加回程**（批次2 定调，§三·补二 / §八）。
///
/// 服务器不再持有送达游标（`msg_cursors` 已随聊天库废除）——"已送达哪些设备"
/// 本就不是服务器该留的事实（§七）。撤回只按时间窗口判定：
/// - 认可 `recalled`：窗口内 → 在同一张单 payload 把消息 state 标 2（语义撤回）；
/// - 全盘否定 `rejected`：超过撤回窗口 → 拒绝，正文不改。
///
/// 撤回动作本身仍开一条 `chat_recall` 流程单记录回程（发起人 → 服务器 → 回起点），
/// 保持"所有流程都有回程"的一致语义。
pub(crate) fn recall_message(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    let msg_raw = to_raw(message_id)?;
    ensure_chat_tables(state)?;

    let (sender_raw, msg_state) =
        flow_engine::find_chat_message(state, msg_raw)?.ok_or_else(|| anyhow!("消息不存在"))?;
    if sender_raw != me_raw {
        return Err(anyhow!("只能撤回自己发的消息"));
    }
    if msg_state == MSG_RECALLED {
        return Err(anyhow!("消息已撤回"));
    }

    let server = flow_engine::server_id(state)?;
    let conv_res =
        flow_engine::ensure_conv_resource(state, conv_raw, &conv_name_of(state, conv_raw)?)?;
    // 第二轮：发起人发起，第一棒交给服务器。
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_CHAT_RECALL.to_string(),
            type_name: "消息撤回".to_string(),
            initiator: me_raw,
            holder: server,
            resource_id: conv_res,
            correlation_id: msg_raw,
            payload: format!("{{\"conv\":\"{conv_id}\",\"message\":\"{message_id}\"}}"),
            action: "recall".to_string(),
            note: "发起撤回".to_string(),
        },
    )?;

    // 服务器持棒判定：只按时间窗口（服务器不留送达事实，§七）。
    let elapsed_ms = a11::util::datetime_i64() - (msg_raw & TIME_MASK_48);
    let detail;
    let (verdict, outcome, flow_state) = if elapsed_ms > flow_engine::RECALL_WINDOW_SECS * 1000 {
        detail = format!(
            "超过撤回窗口（{} 秒），不可撤回",
            flow_engine::RECALL_WINDOW_SECS
        );
        ("rejected", "全盘否定：超时窗口已过", FLOW_REJECTED)
    } else {
        detail = "窗口内，语义撤回".to_string();
        ("recalled", "认可：同一张单追加撤回回程", FLOW_CLOSED)
    };

    let action = if verdict == "rejected" { "reject" } else { "back" };
    flow_engine::close_flow(
        state, flow_id, flow_state, outcome, server, me_raw, action, &detail,
    )?;
    if verdict == "recalled" {
        // 回程写回同一张单的 payload：把上行 chat_message 单里的消息 state 标 2。
        flow_engine::mark_chat_message_recalled(state, msg_raw)?;
    }

    // 广播给其他在线成员（自己拿命令回执，避免同一事件到达两次）。
    let members: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT user_id FROM department_members WHERE dept_id=?1")?;
        stmt.query_map(params![conv_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let notice = ServerMsg::MessageRecalled {
        conv_id: conv_id.to_string(),
        message_id: message_id.to_string(),
        state: verdict.to_string(),
        detail: detail.clone(),
    };
    for m in &members {
        if *m == me_raw {
            continue;
        }
        send_to(state, &to_wire(*m), notice.clone());
    }
    state.audit(
        "chat_recall",
        &me,
        &format!("message={message_id} verdict={verdict} flow={}", to_wire(flow_id)),
    );
    Ok(vec![notice])
}

/// 流程时间轴：按聚合键（消息 id）或全量拉取，供核对与后续 UI 接入。
pub(crate) fn list_flows(
    state: &AppState,
    correlation_id: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let corr = if correlation_id.trim().is_empty() {
        None
    } else {
        Some(to_raw(correlation_id.trim())?)
    };
    let (flows, has_more) = flow_engine::list_flows(state, corr, limit)?;
    Ok(vec![ServerMsg::FlowList { flows, has_more }])
}

/// 历史消息分页：按 id 倒序取 `limit` 条，多取一条判断 has_more，回正序下发。
pub(crate) fn list_messages(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    before: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    // 必须是会话成员才能拉历史
    let in_conv: Option<i64> = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT 1 FROM department_members WHERE dept_id=?1 AND user_id=?2",
            params![conv_raw, me_raw],
            |r| r.get(0),
        )
        .optional()?
    };
    if in_conv.is_none() {
        return Err(anyhow!("你不是该会话成员"));
    }
    let before_raw: Option<i64> = if before.is_empty() {
        None
    } else {
        Some(to_raw(before)?)
    };
    // 历史从 chat_message 流程单还原（服务器不留独立正文表）；已回 id 升序。
    let (rows, has_more) =
        flow_engine::list_chat_messages(state, conv_raw, before_raw, limit)?;
    Ok(vec![ServerMsg::Messages {
        conv_id: conv_id.to_string(),
        messages: rows,
        has_more,
    }])
}

/// 增量：**一个群（含 2 人私聊）一份会话资源**，下行按会话资源分增量。
///
/// 每条增量自带包级 `resource_id` = 该群的会话资源 id（`ensure_conv_resource` 登记），
/// 服务器据此分发、终端据此验身份；客户端 `cursors` 按该 id 记 `next_id` 作为
/// **客户端本地留存进度**（非服务器送达真相，§七）。消息正文从流程单还原，
/// 服务器不推进任何送达游标。
pub(crate) fn pull_blocks(
    state: &AppState,
    session: &Arc<Session>,
    cursors: &std::collections::HashMap<String, String>,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let per = limit.clamp(1, 200);

    // 当前用户可见的会话（群=部门，成员走 department_members；会话资源走 kind_id/ref_id）。
    let conversations: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT dept_id FROM department_members WHERE user_id=?1")?;
        stmt.query_map(params![me_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    let mut blocks: Vec<Delta> = Vec::new();
    let mut has_more = false;
    for conv_raw in conversations {
        // 会话资源尚未登记（该群还没发过消息）则跳过——没有内容可同步。
        let conv_res = match flow_engine::find_conv_resource(state, conv_raw)? {
            Some(id) => id,
            None => continue,
        };
        let res_wire = a11::model::block_id_to_wire(conv_res);
        let since_raw: i64 = cursors
            .get(&res_wire)
            .map(|s| to_raw(s))
            .transpose()?
            .unwrap_or(0);

        // 从流程单还原增量消息（服务器不留送达游标）。
        let collected: Vec<Message> =
            flow_engine::chat_messages_since(state, conv_raw, since_raw, per + 1)?;
        if collected.is_empty() {
            continue;
        }
        if collected.len() > per {
            has_more = true;
        }
        let page = &collected[..collected.len().min(per)];

        let start = SystemTimeId::new(since_raw).to_id(IdKind::Delta);
        let end = SystemTimeId::new(to_raw(&page.last().unwrap().id)?).to_id(IdKind::Delta);
        // payload 直接是消息 JSON 数组（不套 RawChange、不展开 changes）。
        // 发方与收方按此约定：收方 JSON.parse(payload) 即得 Vec<Message>。
        let owner = Id::from_raw(conv_res);
        let cs = Delta::from_value(owner, start, end, page)
            .map_err(|e| anyhow!("聊天负载编码失败：{e}"))?;
        blocks.push(cs);
    }
    Ok(vec![ServerMsg::Deltas { deltas: blocks, has_more }])
}
