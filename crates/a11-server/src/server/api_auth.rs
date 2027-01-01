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
use crate::state::{broadcast_users, AppState, DeviceCtx, DeviceRole, Session};
use crate::util::{hash_password, to_raw, to_wire, verify_password};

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
    machine_guid: &a11::I128,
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
    // 登录通道 3 改 2（用户 2026-12-29 定调）：命中已确认设备的拥有人/被授权人 →
    // 真实设备；其余（网页直连、未握手、暂存待确认、异常、未授权）统一以 Terminal:0
    // 保底身份登录（Pending，只读 + 仅可提交确认），不再拒绝登录。1 号仅保留 collector 匿名通道。
    let device = match crate::api_device::resolve_device(state, id_raw, machine_guid) {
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
    let id = to_wire(id_raw);

    // 单会话协商（用户 2026-12-30 定调）：该工号已在别处在线时，不直接抢占，
    // 先向在线设备发 20 秒提示，同时让本端进入「等待对方下线」。
    // 只有无在线会话（或就是本会话重登）才直接完成登录。
    let incumbent = {
        let online = state.online.lock().unwrap();
        online.get(&id).cloned()
    };
    if let Some(old_token) = incumbent {
        if old_token != token {
            let inc_session = {
                let sessions = state.sessions.lock().unwrap();
                sessions.get(&old_token).cloned()
            };
            if let Some(inc_session) = inc_session.filter(|s| s.is_logged_in()) {
                let request_id = state.new_id(a11::model::IdKind::Resource);
                return crate::api_session::start_pending(
                    state,
                    request_id,
                    id_raw,
                    id,
                    my_name,
                    my_phone,
                    my_email,
                    token.to_string(),
                    session.clone(),
                    device,
                    old_token,
                    inc_session,
                    peer_ip.to_string(),
                );
            }
        }
    }

    finish_login(
        state,
        token,
        session,
        id_raw,
        my_name,
        my_phone,
        my_email,
        device,
        peer_ip,
    )
}

/// 完成一次登录绑定并组装 Ready（直接登录与协商通过共用同一路径）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_login(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    id_raw: i64,
    my_name: String,
    my_phone: String,
    my_email: String,
    device: Option<DeviceCtx>,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    let mut out = Vec::new();
    let fallback = device.as_ref().map(|d| d.role == DeviceRole::Pending).unwrap_or(false);
    state.audit(
        if fallback { "login_fallback" } else { "login_ok" },
        peer_ip,
        &format!("登录成功：工号 {id_raw}（{}）", if fallback { "Terminal:0 保底" } else { "已确认设备" }),
    );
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
    // 权限取公共部分（用户 2026-12-29 定调）：服务器认设备权限，客户端仅展示/实现登录人权限。
    // `can_read_resource` 以刚绑定的设备为准；这里把登录人可读清单与设备可读取交集下发，
    // Terminal:0 / Pending 因此得到空清单（IT 等按钮不显示，后端也全拒）。
    let read_resources: Vec<i64> = crate::api_device::readable_resources(state, id_raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|rid| crate::api_device::can_read_resource(state, session, *rid).unwrap_or(false))
        .collect();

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
        server_now_ms: state.now_ms(),
        read_resources,
    });

    // 离线补发：会话库 a11_message.db 已废除（2026-12-18），正文不再存服务器。
    // 已读/回程语义改由流程库在途流转、回程签收、闭环即清（批次3重写）。
    // 中间态不补发历史正文，仅上报 0 条，保证登录链路可用。
    crate::api_chat::ensure_chat_tables(state)?;
    let pending: Vec<Message> = Vec::new();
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
