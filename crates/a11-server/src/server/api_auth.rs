//! 账号：登录、登出、改密。
//!
//! 登录标识由 [`crate::db::find_login`] 解析（工号 = 用户 id 本身），
//! 本模块只负责校验密码、绑定会话、组装 Ready 与离线消息补发。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{Message, ServerMsg, UserInfo};

use crate::db::find_login;
use crate::query::{conversations_snapshot, departments_snapshot, users_snapshot};
use crate::state::{broadcast_users, AppState, Session};
use crate::util::{hash_password, row_to_message, to_raw, to_wire, verify_password};

/// 登录：校验密码 → 绑定会话 → 下发 Ready（含用户/会话快照）+ 离线消息。
///
/// 登录标识 = 工号（用户 id 本身），纯数字输入走主键直查；无其他登录标识。
///
/// 限流双层挂号码（键全局生效，与 IP 无关）：
/// - 0 号（PANGU）从严：`pangu_login_max_fail`（默认 3）次失败即锁
/// - 普通号：`login_max_fail`（默认 5）次
/// - IP 层全局：`ip_login_max_fail`（默认 20）次，防换号扫号
pub(crate) fn login(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    id: &str,
    password: &str,
    device_id: &str,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    use a11::db::{parse_login_number, NUMBER_LIMIT};

    // 登录会读 messages.state 补发离线消息：老库缺列先补齐，否则登录直接报错。
    crate::api_chat::ensure_chat_tables(state)?;

    let input = id.trim();
    let number = parse_login_number(input);

    // 限流键清单：(key, 失败阈值)
    let mut fail_keys: Vec<(String, usize)> = vec![(
        format!("{peer_ip}|{input}"),
        state.config.login_max_fail,
    )];
    if let Some(n) = number {
        if n < NUMBER_LIMIT {
            let per_num_max = if n == 0 {
                state.config.pangu_login_max_fail
            } else {
                state.config.login_max_fail
            };
            fail_keys.push((format!("num:{n}"), per_num_max));
        }
    }
    // IP 层全局阈值：所有键里最严的一个，防扫号
    fail_keys.push((
        format!("ip:{peer_ip}"),
        state.config.ip_login_max_fail,
    ));

    for (key, max) in &fail_keys {
        if let Err(e) = state.check_login_allowed_max(key, *max) {
            state.audit("login_blocked", peer_ip, &format!("尝试登录 {input}：{e}"));
            return Err(e);
        }
    }

    let mut out = Vec::new();
    // 用户不存在也计一次失败并给出与密码错误相同的提示，避免号码枚举；
    // 越界号码在 find_login 内直接拒绝，不进入 argon2。
    let found = {
        let db = state.db.lock().unwrap();
        find_login(&db, input)
    };
    let (id_raw, hash, my_name, my_phone, my_email) = match found {
        Ok(row) => row,
        Err(_) => {
            for (key, _) in &fail_keys {
                state.note_login_failure(key);
            }
            state.audit("login_fail", peer_ip, &format!("登录失败（工号不存在）：{input}"));
            return Err(anyhow!("工号或密码错误"));
        }
    };
    if !verify_password(password, &hash) {
        for (key, _) in &fail_keys {
            state.note_login_failure(key);
        }
        state.audit("login_fail", peer_ip, &format!("登录失败：工号 {input}"));
        return Err(anyhow!("工号或密码错误"));
    }
    for (key, _) in &fail_keys {
        state.clear_login_failure(key);
    }
    // 设备身份是登录的必要条件（用户 2026-12-07 定调）：拥有人完整权限、
    // 被授权人只读（写权不随授权转移）、未确认设备只放行「提交确认」。1 号仅保留 asset 匿名通道。
    let device = match crate::api_device::resolve_device(state, id_raw, device_id) {
        Ok(d) => d,
        Err(e) => {
            state.audit(
                "login_device_denied",
                peer_ip,
                &format!("登录被拒（设备）：工号 {input}：{e}"),
            );
            return Err(e);
        }
    };
    state.audit("login_ok", peer_ip, &format!("登录成功：工号 {input}"));
    let id = to_wire(id_raw);

    // 换人登录时先丢掉上一次的设备身份，再按本次解析结果重新绑定。
    session.clear_device();
    if let Some(d) = &device {
        session.bind_device(d.clone());
    }
    state.bind_session(token, session, id.clone());
    let device_info = device
        .as_ref()
        .map(|d| crate::api_device::device_info(state, d));
    // 权限分工（用户 2026-12-07 定调，当日澄清）：以「设备用于人的权限」为蓝本，副本只 1 份。
    // 这里下发**登录人自己**的可读范围，只用于「展示 / 编辑入口」这一段；
    // 「装载」（拉增量包落本地）那一段按 `device.resource_ids`，不随登录人变化。
    // 两段各管一段，交集自然成立（展示 ⊆ 本机副本 ⊆ 设备），服务器不据此拒人。
    let read_resources = crate::api_device::readable_resources(state, id_raw).unwrap_or_default();

    let users = users_snapshot(state)?;
    let conversations = conversations_snapshot(state, &id)?;
    let departments = departments_snapshot(state)?;
    out.push(ServerMsg::Ready {
        me: UserInfo {
            id: id.clone(),
            name: my_name,
            phone: my_phone,
            email: my_email,
            online: true,
        },
        users,
        departments,
        conversations,
        device: device_info,
        read_resources,
    });

    // 未读补发：按**游标差集**取（不再有离线队列）。
    // 判据只有一条：该会话里 id 大于我的已读游标、且不是我发的消息。
    // 不删任何东西——补发只是把「你还没拉到」的东西先给你一份，
    // 你渲染后推进游标，下次登录自然不会再拿到（送达真相 = msg_cursors）。
    crate::api_chat::ensure_chat_tables(state)?;
    let pending: Vec<Message> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT m.id, m.conv_id, m.sender_id, m.sender_name, m.content, m.created_at,
                    COALESCE(m.state,0)
             FROM msg.messages m
             JOIN msg.relations r ON r.parent = m.conv_id AND r.id = ?1
             LEFT JOIN msg.msg_cursors c ON c.user_id = ?1 AND c.conv_id = m.conv_id
             WHERE m.sender_id <> ?1 AND m.id > COALESCE(c.last_id,0)
             ORDER BY m.id LIMIT 200",
        )?;
        let rows = stmt.query_map(params![id_raw], row_to_message)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    for m in &pending {
        out.push(ServerMsg::Message { message: m.clone() });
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
    let who = session.current_uid().unwrap_or_else(|_| "?".to_string());
    state.unbind_session(token, session);
    state.audit("logout", &who, "退出登录");
    broadcast_users(state);
    Ok(vec![ServerMsg::Ok {
        message: "已退出登录".to_string(),
    }])
}

/// 修改当前用户密码：须校验当前密码，新密码至少 6 位且不得与旧密码相同。
/// 由用户主动触发（无强制改密标志）；哈希操作放在数据库锁外执行，避免 Argon2 期间阻塞其他请求。
pub(crate) fn change_password(
    state: &AppState,
    session: &Arc<Session>,
    old_password: &str,
    new_password: &str,
) -> Result<Vec<ServerMsg>> {
    let uid = session.current_uid()?;
    let uid_raw = to_raw(&uid)?;
    if new_password.len() < 6 {
        return Err(anyhow!("新密码至少 6 位"));
    }
    if new_password == old_password {
        return Err(anyhow!("新密码不能与当前密码相同"));
    }
    let current_hash: String = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT password FROM users WHERE id=?1",
            params![uid_raw],
            |r| r.get(0),
        )?
    };
    if !verify_password(old_password, &current_hash) {
        state.audit("password_change_fail", &uid, "当前密码错误");
        return Err(anyhow!("当前密码错误"));
    }
    let new_hash = hash_password(new_password)?;
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE users SET password=?1 WHERE id=?2",
            params![new_hash, uid_raw],
        )?;
    }
    state.audit("password_change", &uid, "修改密码成功");
    Ok(vec![ServerMsg::Ok {
        message: "密码已修改，请妥善保管".to_string(),
    }])
}
