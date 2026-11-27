//! 读模型：用户快照、会话快照、建会话。
//!
//! 快照是「一次性把当前全量状态读出来」的查询，供 Ready / Users / Conversations 事件使用；
//! 与写操作的加锁粒度保持一致（短锁 + 立即释放），避免阻塞其它请求。

use anyhow::Result;
use rusqlite::params;

use a11::model::{
    IdKind, ServerConversation as Conversation, UserInfo,
};

use crate::state::AppState;
use crate::util::{now, to_raw, to_wire};

/// 全量用户列表（含在线标记），按登录名排序。
pub(crate) fn users_snapshot(state: &AppState) -> Result<Vec<UserInfo>> {
    let db = state.db.lock().unwrap();
    let online = state.online.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT id, username, role, name, dept, phone, email FROM users ORDER BY username",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, username, role_s, name, dept, phone, email) = row?;
        let id = to_wire(id_raw);
        out.push(UserInfo {
            online: online.contains_key(&id),
            id,
            username,
            name,
            dept,
            phone,
            email,
            role: role_s,
        });
    }
    Ok(out)
}

/// 某用户参与的全部会话（含成员列表），按创建时间倒序。
pub(crate) fn conversations_snapshot(state: &AppState, uid: &str) -> Result<Vec<Conversation>> {
    let uid_raw = to_raw(uid)?;
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT g.id, g.name, g.created_at FROM groups g
         JOIN relations r ON r.parent = g.id
         WHERE r.id = ?1 ORDER BY g.created_at DESC",
    )?;
    let rows = stmt.query_map(params![uid_raw], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, name, created_at) = row?;
        let mut mstmt = db.prepare("SELECT id FROM relations WHERE parent=?1 ORDER BY id")?;
        let members = mstmt
            .query_map(params![id_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(to_wire)
            .collect();
        out.push(Conversation {
            id: to_wire(id_raw),
            name,
            members,
            created_at,
        });
    }
    Ok(out)
}

/// 新建一个组（会话），写入 groups + relations。
pub(crate) fn create_conv(state: &AppState, name: &str, members: &[i64]) -> Result<Conversation> {
    let id = state.new_id(IdKind::Group);
    let id_raw = to_raw(&id)?;
    let created = now();
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO groups (id,name,created_at) VALUES (?1,?2,?3)",
        params![id_raw, name, created],
    )?;
    for &m in members {
        db.execute(
            "INSERT OR IGNORE INTO relations (id,parent) VALUES (?1,?2)",
            params![m, id_raw],
        )?;
    }
    Ok(Conversation {
        id,
        name: name.to_string(),
        members: members.iter().map(|&m| to_wire(m)).collect(),
        created_at: created,
    })
}
