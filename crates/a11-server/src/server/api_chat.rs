//! 通讯录、会话与消息：用户列表、建会话、发消息、历史分页、增量块。
//!
//! 权限约定：私聊（2 人）任何登录用户可建；群聊（≥3 人）仅管理员可建；
//! 拉历史 / 发消息必须是会话成员。
//!
//! # 聊天 = 两段（用户 2026-12-06 定调，取代"一条流程贯穿到回执"）
//!
//! | 段 | 发起者 | 起始持有者 | 终态 | 回流 |
//! |---|---|---|---|---|
//! | 上行 | 客户端 | 客户端设备 | 服务器收到 → 闭环（**安全发出**） | 不回流 |
//! | 下行 | 服务器 | 服务器 | 写成**会话资源**的块 | 成员按 read 权限拉取 |
//!
//! 下行**不是流程**：不建 n 条流程实例、不需要 correlation 聚合 n 条，
//! 而是把内容写成一份**会话资源**（owner = `Server:id`），目标集合用读权限
//! 表达——上游可写、下游只读。送达的唯一真相是 `msg_cursors`，登录补发按游标差集取。
//!
//! 撤回是**第二轮流程**：发起人 → 服务器持棒 → 按送达事实判定三种结局
//! （认可 / 部分接收 / 全盘否定）→ 回起点。块不可变，撤回只追加"作废"事实。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{
    normalize_changes, Delta, Id, IdKind, Message, RawChange, ResourceId,
    ServerConversation as Conversation, ServerMsg, TimeId, WireDelta,
};

use crate::flow_engine::{
    self, FlowSpec, FLOW_CLOSED, FLOW_REJECTED, TYPE_CHAT_MESSAGE, TYPE_CHAT_RECALL,
};
use crate::query::{conversations_snapshot, create_conv, users_snapshot};
use crate::state::{send_to, AppState, Session};
use crate::util::{datetime_of_id, now, row_to_message, to_raw, to_wire};

/// 消息 id 的低 48 位是「自 2000-03-01 起的毫秒」，与 `datetime_i64()` 同基准，
/// 撤回窗口可直接相减。这里写死掩码，避免为取一个常量而多引一层模块。
const TIME_MASK_48: i64 = (1i64 << 48) - 1;

/// 消息状态：0 正常 / 2 已撤回（作废）。与 `Message.state` 同口径。
const MSG_OK: i64 = 0;
const MSG_RECALLED: i64 = 2;

/// 校验聊天侧表结构就绪（**只校验、不建表**）。
///
/// `messages.state` 与 `msg_cursors` 都已写进 `a11::db` 的 `MESSAGE_SCHEMA`，
/// 由盘古建库：服务端不再 ALTER、不再 `CREATE IF NOT EXISTS`，缺结构直接报错
/// 要求重建库（2026-12-06 统一建表权）。进程内缓存标记避免每次请求都查 PRAGMA。
pub(crate) fn ensure_chat_tables(state: &AppState) -> Result<()> {
    let mut ready = state.chat_ready.lock().unwrap();
    if *ready {
        return Ok(());
    }
    let db = state.db.lock().unwrap();
    for table in ["messages", "msg_cursors"] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM msg.sqlite_master WHERE type='table' AND name=?1",
            params![table],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!("会话库缺少表 msg.{table}；请用盘古工具重建库"));
        }
    }
    let cols: Vec<String> = {
        let mut stmt = db.prepare("PRAGMA msg.table_info(messages)")?;
        stmt.query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    if !cols.iter().any(|c| c == "state") {
        return Err(anyhow!("会话库 messages 缺少 state 列；请用盘古工具重建库"));
    }
    *ready = true;
    Ok(())
}

/// 推进某用户在某会话的已读/已送达游标（只增不减）。
fn touch_cursor(state: &AppState, user_raw: i64, conv_raw: i64, last_id: i64) -> Result<()> {
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO msg.msg_cursors (user_id,conv_id,last_id,updated_at) VALUES (?1,?2,?3,?4) \
         ON CONFLICT(user_id,conv_id) DO UPDATE SET \
             last_id=MAX(last_id, excluded.last_id), updated_at=excluded.updated_at",
        params![user_raw, conv_raw, last_id, a11::util::datetime_i64()],
    )?;
    Ok(())
}

/// 会话显示名（群用 groups.name，私聊留空由前端按成员名拼）。
fn conv_name_of(state: &AppState, conv_raw: i64) -> Result<String> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row("SELECT name FROM groups WHERE id=?1", params![conv_raw], |r| {
            r.get::<_, String>(0)
        })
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
                "SELECT g.id, g.name FROM groups g
                 WHERE (SELECT COUNT(*) FROM relations r WHERE r.parent=g.id)=2
                   AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?1)
                   AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?2)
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
/// 随后走下行：消息写进**会话资源**的块（owner = `Server:id`），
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
                "SELECT 1 FROM relations WHERE parent=?1 AND id=?2",
                params![conv_raw, me_raw],
                |r| r.get(0),
            )
            .optional()?;
        if in_conv.is_none() {
            return Err(anyhow!("你不是该会话成员"));
        }
        let mut stmt = db.prepare("SELECT id FROM relations WHERE parent=?1")?;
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
    let id_raw = to_raw(&id)?;
    let msg = Message {
        id: id.clone(),
        conv_id: conv_id.to_string(),
        sender_id: me.clone(),
        sender_name,
        content,
        created_at: now(),
        state: MSG_OK,
    };

    // 会话资源：一个群一份，服务器拥有（源在这份会话）。
    let server = flow_engine::server_id(state)?;
    let conv_res = flow_engine::ensure_conv_resource(state, conv_raw, &conv_name_of(state, conv_raw)?)?;

    // 上行流程：客户端发起 → 服务器持棒；服务器收到即闭环。
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_CHAT_MESSAGE.to_string(),
            type_name: "消息上行".to_string(),
            initiator: me_raw,
            holder: server,
            resource_id: conv_res,
            correlation_id: id_raw,
            payload: format!("{{\"conv\":\"{conv_id}\",\"message\":\"{id}\"}}"),
            action: "send".to_string(),
            note: "客户端上行".to_string(),
        },
    )?;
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

    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO messages (id,conv_id,sender_id,sender_name,content,created_at,state)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                id_raw,
                conv_raw,
                to_raw(&msg.sender_id)?,
                msg.sender_name,
                msg.content,
                msg.created_at,
                MSG_OK
            ],
        )?;
    }

    // 实时推送：只对**在线**会话推一次，**不入队**。
    // 送达的唯一真相是 `msg_cursors`：离线者在登录时按游标差集补发，
    // 无需「发送瞬间记一张名单、登录推完即删」（2026-12-06 统一，offline_queue 已删）。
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

/// 撤回消息 = **第二轮流程**：发起人 → 服务器持棒 → 判定 → 回起点。
///
/// 为什么这一棒必须交给服务器：只有它知道"这条消息已送达哪些设备"。
/// 服务器持有送达事实（`msg_cursors`），按它动态决定结局，这正是
/// "接棒人可用逻辑判断动态决定下一棒"的实例。
///
/// 三种结局（回发起人）：
/// - 认可 `recalled`：窗口内且无人拉到 → 干净撤回；
/// - 部分接收 `partial`：窗口内但已有人拉到 → 块不可变，只能语义撤回；
/// - 全盘否定 `rejected`：超过撤回窗口 → 拒绝，第一轮历史不改。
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

    let (sender_raw, msg_state) = {
        let db = state.db.lock().unwrap();
        let row: Option<(i64, i64)> = db
            .query_row(
                "SELECT sender_id, COALESCE(state,0) FROM messages WHERE id=?1 AND conv_id=?2",
                params![msg_raw, conv_raw],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        row.ok_or_else(|| anyhow!("消息不存在"))?
    };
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
            note: "发起撤回，交由服务器判定送达范围".to_string(),
        },
    )?;

    // 服务器持棒判定：窗口 + 已送达人数（除发送者外，游标已过的成员）。
    let elapsed_ms = a11::util::datetime_i64() - (msg_raw & TIME_MASK_48);
    let delivered: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM msg.msg_cursors \
             WHERE conv_id=?1 AND user_id<>?2 AND last_id>=?3",
            params![conv_raw, me_raw, msg_raw],
            |r| r.get(0),
        )?
    };
    let detail;
    let (verdict, outcome, flow_state) = if elapsed_ms > flow_engine::RECALL_WINDOW_SECS * 1000 {
        detail = format!(
            "超过撤回窗口（{} 秒），块可能已被拉走，无法回收",
            flow_engine::RECALL_WINDOW_SECS
        );
        ("rejected", "全盘否定：超时窗口已过", FLOW_REJECTED)
    } else if delivered > 0 {
        detail = format!("{delivered} 人已拉到该消息，只能语义撤回");
        ("partial", "部分接收：已送达不可物理回收", FLOW_CLOSED)
    } else {
        detail = "无人拉到，干净撤回".to_string();
        ("recalled", "认可：干净撤回", FLOW_CLOSED)
    };

    let action = if verdict == "rejected" { "reject" } else { "back" };
    flow_engine::close_flow(
        state, flow_id, flow_state, outcome, server, me_raw, action, &detail,
    )?;
    if verdict != "rejected" {
        // 块不可变：不删行，只把作废事实落到 blocks 内容（拉块者据此显示"已撤回"）。
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE messages SET state=?1 WHERE id=?2 AND conv_id=?3",
            params![MSG_RECALLED, msg_raw, conv_raw],
        )?;
    }

    // 广播给其他在线成员（自己拿命令回执，避免同一事件到达两次）。
    let members: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT id FROM relations WHERE parent=?1")?;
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
            "SELECT 1 FROM relations WHERE parent=?1 AND id=?2",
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
    let cap = limit.clamp(1, 200);
    let take = (cap + 1) as i64; // 多取一条判断 has_more
    let (mut rows, has_more) = {
        let db = state.db.lock().unwrap();
        // before 缺省时用 i64::MAX 作上界（所有 id 都小于它），统一占位符避免参数数量不一致
        let upper = before_raw.unwrap_or(i64::MAX);
        let mut stmt = db.prepare(
            "SELECT id,conv_id,sender_id,sender_name,content,created_at,COALESCE(state,0)
             FROM messages WHERE conv_id=?1 AND id<?2
             ORDER BY id DESC LIMIT ?3",
        )?;
        let collected = stmt
            .query_map(params![conv_raw, upper, take], row_to_message)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = collected.len() > cap;
        let page = collected.into_iter().take(cap).collect::<Vec<_>>();
        (page, more)
    };
    rows.reverse(); // 按 id 升序下发，前端直接追加到顶部
    // 看到即送达：推进本人游标（只增不减），撤回判定据此算"送到了哪"。
    if let Some(last) = rows.last() {
        if let Ok(raw) = to_raw(&last.id) {
            let _ = touch_cursor(state, me_raw, conv_raw, raw);
        }
    }
    Ok(vec![ServerMsg::Messages {
        conv_id: conv_id.to_string(),
        messages: rows,
        has_more,
    }])
}

/// 增量包：**一个群（含 2 人私聊）一份会话资源**，下行按会话资源分块。
///
/// 每块自带块级 `resource_id` = 该群的会话资源 id（`ensure_conv_resource` 登记），
/// 服务器据此分发、终端据此验身份；`cursors` 按该 id 分别记 `next_id`，
/// 不同会话的区间各走各的，绝不混用（否则就是"张三的货给了李四"）。
/// 送达的唯一真相仍是 `msg_cursors`：块拉走即按会话推进本人游标。
pub(crate) fn pull_blocks(
    state: &AppState,
    session: &Arc<Session>,
    cursors: &std::collections::HashMap<String, String>,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let per = limit.clamp(1, 200);

    // 当前用户可见的会话（成员走 relations；会话资源走 kind_id/ref_id）。
    let conversations: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT parent FROM relations WHERE id=?1")?;
        stmt.query_map(params![me_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    let mut blocks: Vec<WireDelta> = Vec::new();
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

        let collected: Vec<Message> = {
            let db = state.db.lock().unwrap();
            let mut stmt = db.prepare(
                "SELECT m.id,m.conv_id,m.sender_id,m.sender_name,m.content,m.created_at,
                        COALESCE(m.state,0)
                 FROM messages m
                 WHERE m.conv_id=?1 AND m.id>?2
                 ORDER BY m.id ASC LIMIT ?3",
            )?;
            stmt.query_map(
                params![conv_raw, since_raw, (per + 1) as i64],
                row_to_message,
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        if collected.is_empty() {
            continue;
        }
        if collected.len() > per {
            has_more = true;
        }
        let page = &collected[..collected.len().min(per)];

        // 拉走即送达：按会话推进本人游标（msg_cursors 是送达唯一真相）。
        if let Some(last) = page.last() {
            if let Ok(mid) = to_raw(&last.id) {
                let _ = touch_cursor(state, me_raw, conv_raw, mid);
            }
        }

        let start = TimeId::new(since_raw).to_id(IdKind::Delta);
        let end = TimeId::new(to_raw(&page.last().unwrap().id)?).to_id(IdKind::Delta);
        let changes = normalize_changes(
            page.iter()
                .map(|m| {
                    let raw = to_raw(&m.id)?;
                    let rid = ResourceId::new(Id::from_raw(raw));
                    let payload = serde_json::to_vec(m)?;
                    Ok(RawChange::alive(rid, payload))
                })
                .collect::<Result<Vec<_>>>()?,
        );
        // 块级归属 = 会话资源（一群一资源）；下层 change 仍指向具体消息实体。
        let owner = ResourceId::new(Id::from_raw(conv_res));
        let cs = Delta::from_value(owner, start, end, &changes)
            .map_err(|e| anyhow!("聊天载荷编码失败：{e}"))?;
        blocks.push(WireDelta::from_domain(&cs).map_err(|e| anyhow!(e))?);
    }
    Ok(vec![ServerMsg::Blocks { blocks, has_more }])
}
