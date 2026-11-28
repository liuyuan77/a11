//! 通讯录、会话与消息：用户列表、建会话、发消息、历史分页、增量块。
//!
//! 权限约定：私聊（2 人）任何登录用户可建；群聊（≥3 人）仅管理员可建；
//! 拉历史 / 发消息必须是会话成员。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{
    BeijingTimeId, Block, Changes, IdKind, Message, RawChange, ResourceId,
    ServerConversation as Conversation, ServerMsg, WireBlock,
};

use crate::db::{is_admin, role_of};
use crate::query::{conversations_snapshot, create_conv, users_snapshot};
use crate::state::{send_to, AppState, Session};
use crate::util::{now, row_to_message, to_raw, to_wire};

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
        if members_raw.len() > 2 && !is_admin(&role_of(&db, me_raw)?) {
            return Err(anyhow!("仅管理员可创建群聊（3 人及以上）"));
        }
    }

    let conv = if members_raw.len() == 2 {
        let existing: Option<(i64, String, String)> = {
            let db = state.db.lock().unwrap();
            let other = others_raw[0];
            db.query_row(
                "SELECT g.id, g.name, g.created_at FROM groups g
                 WHERE (SELECT COUNT(*) FROM relations r WHERE r.parent=g.id)=2
                   AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?1)
                   AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?2)
                 LIMIT 1",
                params![me_raw, other],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
        };
        if let Some((id_raw, cname, created)) = existing {
            Conversation {
                id: to_wire(id_raw),
                name: cname,
                members: members_raw.iter().map(|&m| to_wire(m)).collect(),
                created_at: created,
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

/// 发消息：在线成员直接推事件，离线成员进 offline_queue 等下次登录补发。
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
        id,
        conv_id: conv_id.to_string(),
        sender_id: me,
        sender_name,
        content,
        created_at: now(),
    };
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO messages (id,conv_id,sender_id,sender_name,content,created_at)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![id_raw, conv_raw, to_raw(&msg.sender_id)?, msg.sender_name, msg.content, msg.created_at],
        )?;
    }

    let mut offline = Vec::new();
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
                continue;
            }
        }
        offline.push(mid);
    }
    if !offline.is_empty() {
        let db = state.db.lock().unwrap();
        for uid in offline {
            db.execute(
                "INSERT OR IGNORE INTO offline_queue (user_id,message_id) VALUES (?1,?2)",
                params![to_raw(&uid)?, id_raw],
            )?;
        }
    }
    Ok(Vec::new())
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
            "SELECT id,conv_id,sender_id,sender_name,content,created_at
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
    Ok(vec![ServerMsg::Messages {
        conv_id: conv_id.to_string(),
        messages: rows,
        has_more,
    }])
}

/// 增量块：取当前用户可见会话中 id > since 的消息，打包成一个 `Block` 下发。
pub(crate) fn pull_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let since_raw: i64 = if since.is_empty() {
        0
    } else {
        to_raw(since)?
    };
    let take = (limit.clamp(1, 200) + 1) as i64;
    // 取当前用户可见的所有会话中、id 在 (since, +∞) 的消息
    let collected: Vec<Message> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT m.id,m.conv_id,m.sender_id,m.sender_name,m.content,m.created_at
             FROM messages m
             JOIN relations r ON r.parent = m.conv_id AND r.id = ?1
             WHERE m.id > ?2
             ORDER BY m.id ASC LIMIT ?3",
        )?;
        stmt.query_map(params![me_raw, since_raw, take], row_to_message)?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = collected.len() > limit.clamp(1, 200);
    let page = collected
        .into_iter()
        .take(limit.clamp(1, 200))
        .collect::<Vec<_>>();

    let blocks: Vec<WireBlock> = if page.is_empty() {
        Vec::new()
    } else {
        let start = BeijingTimeId::new(since_raw);
        let end_raw = to_raw(&page.last().unwrap().id)?;
        let end = BeijingTimeId::new(end_raw);
        let changes = Changes::from_vec(
            page.iter()
                .map(|m| {
                    let raw = to_raw(&m.id)?;
                    let rid = ResourceId::new(BeijingTimeId::new(raw));
                    let payload = serde_json::to_vec(m)?;
                    Ok(RawChange::alive(rid, payload))
                })
                .collect::<Result<Vec<_>>>()?,
        );
        let block = Block::new(start, end, changes);
        vec![WireBlock::from_domain(&block)]
    };
    Ok(vec![ServerMsg::Blocks { blocks, has_more }])
}
