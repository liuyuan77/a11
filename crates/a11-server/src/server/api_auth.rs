//! 账号：注册、登录、登出。
//!
//! 登录标识由 [`crate::db::find_login`] 解析（工号 = 用户 id 本身），
//! 本模块只负责校验密码、绑定会话、组装 Ready 与离线消息补发。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{IdKind, Message, ServerMsg, UserInfo};

use crate::db::{find_login, must_change_pwd, role_of, PANGU_USERNAME};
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
///
/// 登录标识 = 号码（id 本身，2026-11-28 定稿）；纯数字输入走主键直查，
/// 四类旧标识（姓名/邮箱/手机/身份证）保留作过渡兼容，窗口期后关闭。
///
/// 限流双层挂号码（键全局生效，与 IP 无关）：
/// - 0 号（PANGU）从严：`pangu_login_max_fail`（默认 3）次失败即锁
/// - 普通号：`login_max_fail`（默认 5）次
/// - IP 层全局：`ip_login_max_fail`（默认 20）次，防换号扫号
/// 旧标识登录沿用原 "ip|标识" 键。PANGU 登录写审计加醒目标记。
pub(crate) fn login(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    username: &str,
    password: &str,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    use a11::db::{parse_login_number, NUMBER_LIMIT};

    let input = username.trim();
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
    let (id_raw, real_username, hash, my_name, my_dept, my_phone, my_email) = match found {
        Ok(row) => row,
        Err(_) => {
            for (key, _) in &fail_keys {
                state.note_login_failure(key);
            }
            state.audit("login_fail", peer_ip, &format!("登录失败（工号不存在）：{input}"));
            return Err(anyhow!("工号或密码错误"));
        }
    };
    let is_pangu_account = id_raw == 0;
    if !verify_password(password, &hash) {
        for (key, _) in &fail_keys {
            state.note_login_failure(key);
        }
        state.audit(
            "login_fail",
            peer_ip,
            &format!("登录失败：{input}（{}）", if is_pangu_account { "PANGU" } else { real_username.as_str() }),
        );
        return Err(anyhow!("工号或密码错误"));
    }
    for (key, _) in &fail_keys {
        state.clear_login_failure(key);
    }
    // PANGU（号码 0）登录写醒目审计：创世期它是最值钱账号
    if is_pangu_account {
        state.audit(
            "login_ok",
            peer_ip,
            "★★ 登录成功：PANGU（创世种子，号码 0）★★",
        );
    } else {
        state.audit("login_ok", peer_ip, &format!("登录成功：{real_username}"));
    }
    let (role, must_change) = {
        let db = state.db.lock().unwrap();
        (role_of(&db, id_raw)?, must_change_pwd(&db, id_raw)?)
    };
    let id = to_wire(id_raw);

    state.bind_session(token, session, id.clone());

    let users = users_snapshot(state)?;
    let conversations = conversations_snapshot(state, &id)?;
    // PANGU 特殊公民：服务端仅 PANGU 一个用户时，引导网页进入单人信息录入界面
    // （Excel 花名册导入只属于 pangu 本地工具，网页端没有导入界面）
    let needs_enroll = real_username == PANGU_USERNAME && users.len() < 2;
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
        needs_enroll,
        must_change_password: must_change,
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
    let who = session.current_uid().unwrap_or_else(|_| "?".to_string());
    state.unbind_session(token, session);
    state.audit("logout", &who, "退出登录");
    broadcast_users(state);
    Ok(vec![ServerMsg::Ok {
        message: "已退出登录".to_string(),
    }])
}

/// 修改当前用户密码：须校验当前密码，新密码至少 6 位且不得与旧密码相同。
///
/// 成功后清除 `must_change_pwd` 标志（创世账号 PANGU 首登强制改密）。
/// 哈希操作放在数据库锁外执行，避免 Argon2 期间阻塞其他请求。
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
            "SELECT password_hash FROM users WHERE id=?1",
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
            "UPDATE users SET password_hash=?1, must_change_pwd=0 WHERE id=?2",
            params![new_hash, uid_raw],
        )?;
    }
    state.audit("password_change", &uid, "修改密码成功");
    Ok(vec![ServerMsg::Ok {
        message: "密码已修改，请妥善保管".to_string(),
    }])
}
