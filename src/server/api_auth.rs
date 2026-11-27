//! 账号：注册、登录、登出。
//!
//! 登录标识由 [`crate::db::find_login`] 解析（姓名 / 企业邮箱 / 手机号 / 身份证 / 用户名），
//! 本模块只负责校验密码、绑定会话、组装 Ready 与离线消息补发。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{IdKind, Message, ServerMsg, UserInfo};

use crate::db::{find_login, role_of, PANGU_USERNAME};
use crate::query::{conversations_snapshot, users_snapshot};
use crate::state::{broadcast_users, AppState, Session};
use crate::util::{hash_password, now, row_to_message, to_raw, to_wire, verify_password};

/// 注册新账号（默认 user 角色，登录名即展示名）。
pub(crate) fn register(
    state: &AppState,
    username: &str,
    password: &str,
) -> Result<Vec<ServerMsg>> {
    let username = username.trim().to_string();
    if username.is_empty() || username.len() > 24 || username.contains(' ') {
        return Err(anyhow!("用户名不能为空、不能含空格且不超过 24 字节"));
    }
    if username.eq_ignore_ascii_case(PANGU_USERNAME) {
        return Err(anyhow!("用户名 PANGU 为系统保留（创世种子），不可注册"));
    }
    if password.len() < 6 {
        return Err(anyhow!("密码至少 6 位"));
    }
    let hash = hash_password(password)?;
    let id = state.new_id(IdKind::User);
    let id_raw = to_raw(&id)?;
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO users (id,username,password_hash,role,created_at,name) VALUES (?1,?2,?3,?4,?5,?6)",
        params![id_raw, username, hash, "user", now(), username],
    )
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            anyhow!("用户名已存在")
        } else {
            anyhow!("注册失败: {e}")
        }
    })?;
    Ok(vec![ServerMsg::Ok {
        message: "注册成功，请登录".to_string(),
    }])
}

/// 登录：校验密码 → 绑定会话 → 下发 Ready（含用户/会话快照）+ 离线消息。
pub(crate) fn login(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    username: &str,
    password: &str,
) -> Result<Vec<ServerMsg>> {
    let mut out = Vec::new();
    let (id_raw, real_username, hash, my_name, my_dept, my_phone, my_email) = {
        let db = state.db.lock().unwrap();
        find_login(&db, username)?
    };
    if !verify_password(password, &hash) {
        return Err(anyhow!("用户名或密码错误"));
    }
    let role = {
        let db = state.db.lock().unwrap();
        role_of(&db, id_raw)?
    };
    let id = to_wire(id_raw);

    state.bind_session(token, session, id.clone());

    let users = users_snapshot(state)?;
    let conversations = conversations_snapshot(state, &id)?;
    // PANGU 特殊公民：服务端仅 PANGU 一个用户时，引导网页进入花名册导入界面
    let needs_import = real_username == PANGU_USERNAME && users.len() < 2;
    out.push(ServerMsg::Ready {
        me: UserInfo {
            id: id.clone(),
            username: real_username,
            name: my_name,
            dept: my_dept,
            phone: my_phone,
            email: my_email,
            role,
            online: true,
        },
        users,
        conversations,
        needs_import,
    });

    // 离线消息补发：作为登录响应直接返回
    let pending: Vec<Message> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT m.id, m.conv_id, m.sender_id, m.sender_name, m.content, m.created_at
             FROM offline_queue q JOIN messages m ON m.id = q.message_id
             WHERE q.user_id = ?1 ORDER BY m.created_at",
        )?;
        let rows = stmt.query_map(params![id_raw], row_to_message)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for m in &pending {
        out.push(ServerMsg::Message { message: m.clone() });
    }
    if !pending.is_empty() {
        let db = state.db.lock().unwrap();
        db.execute("DELETE FROM offline_queue WHERE user_id=?1", params![id_raw])?;
    }
    out.push(ServerMsg::OfflineDelivered {
        count: pending.len(),
    });

    broadcast_users(state);
    Ok(out)
}

/// 登出：解除会话绑定并广播在线状态变化。
pub(crate) fn logout(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    state.unbind_session(token, session);
    broadcast_users(state);
    Ok(vec![ServerMsg::Ok {
        message: "已退出登录".to_string(),
    }])
}
