//! 同工号单会话协商（用户 2026-12-30 定调）。
//!
//! # 规则
//!
//! 一个工号仍仅允许同时在线 1 次，但从「直接抢占」改为「先提示、再裁定」：
//!
//! 1. 第二台登录时，在线设备收到 `other_device_login`（20 秒倒计时 +「退出登录」/
//!    「不退出」）；发起方收到 `login_waiting`（等待对方下线）。
//! 2. 在线设备点「退出登录」或 20 秒倒计时结束 → 在线会话退出，发起方获得登录态
//!    （`ready`）。
//! 3. 在线设备点「不退出」→ 按设备优先级裁决：
//!    在线方优先级 ≥ 发起方 → 维持原登录，发起方收到 `login_refused` 与「重新登录」
//!    入口；在线方优先级更低 → 高优先级优先，在线方被强制下线，发起方登录成功。
//! 4. 倒计时与裁决都在服务端完成（借 150ms 事件轮询推进 `tick`），前端倒计时
//!    只作展示，改不了结果。
//!
//! # 四档设备优先级（2026-12-30 定调）
//!
//! 4 = 主设备（用户默认拥有的电脑，owner 名下首个真实终端）
//! 3 = 其它自有设备（owner=登录人的其它已确认终端）
//! 2 = 借用设备（他人设备授权本人只读使用）
//! 1 = 网页或未认证设备（Terminal:0 / Pending / 无设备）

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};

use a11::model::ServerMsg;

use crate::api_sync::owner_primary_terminal;
use crate::state::{AppState, DeviceCtx, DeviceRole, Session};
use crate::util::to_wire;

/// 被退出设备的倒计时秒数（服务端权威）。
pub(crate) const TAKEOVER_COUNTDOWN_SECS: u32 = 20;

/// 一条待裁定的同工号登录协商单。
pub(crate) struct PendingLogin {
    pub(crate) request_id: String,
    pub(crate) uid_raw: i64,
    pub(crate) uid: String,
    pub(crate) my_name: String,
    pub(crate) my_phone: String,
    pub(crate) my_email: String,
    /// 第二台（登录发起方）会话 token 与对象
    pub(crate) token: String,
    pub(crate) session: Arc<Session>,
    pub(crate) device: Option<DeviceCtx>,
    pub(crate) candidate_priority: u8,
    pub(crate) candidate_label: String,
    /// 第一台（当前在线方）会话 token 与对象
    pub(crate) incumbent_token: String,
    pub(crate) incumbent_session: Arc<Session>,
    pub(crate) incumbent_priority: u8,
    pub(crate) incumbent_label: String,
    /// 服务端倒计时截止时刻
    pub(crate) deadline: Instant,
    pub(crate) peer_ip: String,
}

/// 设备优先级与界面描述。
/// 1 网页/未认证 < 2 借用设备 < 3 其它自有设备 < 4 主设备。
pub(crate) fn device_priority(
    state: &AppState,
    uid_raw: i64,
    device: Option<&DeviceCtx>,
) -> (u8, String) {
    let d = match device {
        Some(d) => d,
        None => return (1, "无设备通道".to_string()),
    };
    match d.role {
        DeviceRole::Owner if d.owner == uid_raw => {
            let primary = {
                let db = state.db.lock().unwrap();
                owner_primary_terminal(&db, uid_raw).unwrap_or(None)
            };
            let tid = to_wire(d.terminal_id);
            if primary == Some(d.terminal_id) {
                (4, format!("主设备（Terminal:{tid}）"))
            } else {
                (3, format!("自有设备（Terminal:{tid}）"))
            }
        }
        DeviceRole::Owner => (2, format!("借用设备（Terminal:{}）", to_wire(d.terminal_id))),
        DeviceRole::Granted => (2, format!("借用设备（Terminal:{}）", to_wire(d.terminal_id))),
        DeviceRole::Pending => (1, "网页或未认证设备（Terminal:0）".to_string()),
    }
}

fn priority_name(p: u8) -> &'static str {
    match p {
        4 => "主设备",
        3 => "自有设备",
        2 => "借用设备",
        _ => "网页或未认证设备",
    }
}

/// 开启一条协商单：向在线设备推 `other_device_login`，向发起方推 `login_waiting`。
/// 已存在同工号协商单时拒绝新的登录请求，避免多方并发抢占。
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_pending(
    state: &AppState,
    request_id: String,
    uid_raw: i64,
    uid: String,
    my_name: String,
    my_phone: String,
    my_email: String,
    token: String,
    session: Arc<Session>,
    device: Option<DeviceCtx>,
    incumbent_token: String,
    incumbent_session: Arc<Session>,
    peer_ip: String,
) -> Result<Vec<ServerMsg>> {
    let (candidate_priority, candidate_label) =
        device_priority(state, uid_raw, device.as_ref());
    let incumbent_device = incumbent_session.current_device();
    let (incumbent_priority, incumbent_label) =
        device_priority(state, uid_raw, incumbent_device.as_ref());

    let pending = PendingLogin {
        request_id: request_id.clone(),
        uid_raw,
        uid,
        my_name,
        my_phone,
        my_email,
        token,
        session: session.clone(),
        device,
        candidate_priority,
        candidate_label: candidate_label.clone(),
        incumbent_token: incumbent_token.clone(),
        incumbent_session: incumbent_session.clone(),
        incumbent_priority,
        incumbent_label: incumbent_label.clone(),
        deadline: Instant::now() + Duration::from_secs(TAKEOVER_COUNTDOWN_SECS as u64),
        peer_ip,
    };
    {
        let mut map = state.pending_logins.lock().unwrap();
        if map.contains_key(&pending.uid) {
            return Err(anyhow!("已有其它设备正在等待登录，请稍后再试"));
        }
        map.insert(pending.uid.clone(), pending);
    }

    incumbent_session.push(ServerMsg::OtherDeviceLogin {
        request_id: request_id.clone(),
        from_label: candidate_label,
        from_priority: candidate_priority,
        my_priority: incumbent_priority,
        countdown_secs: TAKEOVER_COUNTDOWN_SECS,
    });
    session.push(ServerMsg::LoginWaiting {
        request_id,
        target_label: incumbent_label,
        countdown_secs: TAKEOVER_COUNTDOWN_SECS,
    });
    state.audit(
        "login_takeover_wait",
        &uid_raw.to_string(),
        &format!(
            "同工号第二台登录等待确认：发起方={candidate_priority}级，在线方={incumbent_priority}级"
        ),
    );
    Ok(Vec::new())
}

/// 结束在线方会话并让发起方完成登录（同意退出 / 倒计时到点 / 高优先级强制接管）。
fn complete_takeover(state: &AppState, p: PendingLogin, reason: String) {
    // 必须先摘在线绑定并给旧会话推结束事件，再绑定新会话：
    // bind_session 会按在线索引移除旧 token，若先绑定就收不到 SessionEnded。
    state.unbind_session(&p.incumbent_token, &p.incumbent_session);
    p.incumbent_session.push(ServerMsg::SessionEnded { reason });
    let msgs = crate::api_auth::finish_login(
        state,
        &p.token,
        &p.session,
        p.uid_raw,
        p.my_name,
        p.my_phone,
        p.my_email,
        p.device,
        &p.peer_ip,
    );
    match msgs {
        Ok(msgs) => {
            for m in msgs {
                p.session.push(m);
            }
        }
        Err(e) => {
            p.session.push(ServerMsg::Error {
                message: format!("登录失败：{e}"),
            });
        }
    }
}

/// 在线设备应答 `accept_takeover` / `reject_takeover`。
pub(crate) fn decide(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    request_id: &str,
    accept: bool,
) -> Result<Vec<ServerMsg>> {
    let uid = session.current_uid()?;
    let p = {
        let mut map = state.pending_logins.lock().unwrap();
        let matched = map
            .get(&uid)
            .map(|p| p.request_id == request_id && p.incumbent_token == token);
        if matched != Some(true) {
            return Err(anyhow!("该登录请求已过期或不属于本设备"));
        }
        map.remove(&uid).unwrap()
    };

    if accept {
        complete_takeover(
            state,
            p,
            "你已选择退出登录，同一工号的其它设备已接管".to_string(),
        );
        return Ok(vec![ServerMsg::Ok {
            message: "已退出登录".to_string(),
        }]);
    }

    // 点「不退出」：高优先级优先，平级维持当前登录状态。
    if p.incumbent_priority >= p.candidate_priority {
        p.session.push(ServerMsg::LoginRefused {
            request_id: p.request_id.clone(),
            reason: format!(
                "当前登录设备（{}，{}）选择不退出，优先级不低于本设备（{}），本次登录未成功",
                p.incumbent_label,
                priority_name(p.incumbent_priority),
                priority_name(p.candidate_priority)
            ),
        });
        state.audit(
            "login_takeover_refused",
            &p.uid_raw.to_string(),
            &format!("在线方拒绝退出且优先级不低：在线={}，发起={}", p.incumbent_label, p.candidate_label),
        );
        Ok(vec![ServerMsg::Ok {
            message: "已拒绝其它设备登录，保持当前登录".to_string(),
        }])
    } else {
        let reason = format!(
            "{}（{}）坚持登录且优先级更高，本设备已退出登录",
            p.candidate_label,
            priority_name(p.candidate_priority)
        );
        state.audit(
            "login_takeover_forced",
            &p.uid_raw.to_string(),
            &reason,
        );
        complete_takeover(state, p, reason);
        Ok(vec![ServerMsg::Ok {
            message: "对方设备优先级更高，本设备已退出登录".to_string(),
        }])
    }
}

/// 第二台主动取消等待：撤销协商单，在线设备维持登录（关掉提示弹层）。
pub(crate) fn cancel(state: &AppState, session: &Arc<Session>, request_id: &str) -> Result<Vec<ServerMsg>> {
    let p = {
        let mut map = state.pending_logins.lock().unwrap();
        // 候选会话此时尚未绑定 uid，按 request_id + Arc 身份定位唯一协商单
        let key = map
            .iter()
            .find(|(_, p)| p.request_id == request_id && Arc::ptr_eq(&p.session, session))
            .map(|(k, _)| k.clone());
        match key {
            Some(k) => map.remove(&k).unwrap(),
            None => return Err(anyhow!("该等待已结束")),
        }
    };
    p.incumbent_session.push(ServerMsg::TakeoverCancelled {});
    Ok(vec![ServerMsg::Ok {
        message: "已取消本次登录等待".to_string(),
    }])
}

/// 推进 20 秒倒计时：到点的协商单自动让在线方退出、发起方登录。
/// 借 `session_for`（事件轮询与命令入口）触发，不额外起后台线程。
pub(crate) fn tick(state: &AppState) {
    let due: Vec<PendingLogin> = {
        let mut map = state.pending_logins.lock().unwrap();
        if map.is_empty() {
            return;
        }
        let now = Instant::now();
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, p)| {
                // 发起方已关闭页面/停止轮询超过 8 秒：视为放弃本次登录，
                // 不再在倒计时到点时白白踢掉在线设备。
                if p.session.idle_duration() > Duration::from_secs(8) {
                    return true;
                }
                now >= p.deadline
            })
            .map(|(k, _)| k.clone())
            .collect();
        keys.iter()
            .filter_map(|k| map.remove(k))
            .filter(|p| Instant::now() >= p.deadline)
            .collect()
    };
    for p in due {
        state.audit(
            "login_takeover_timeout",
            &p.uid_raw.to_string(),
            "20 秒倒计时结束，在线设备自动退出登录",
        );
        complete_takeover(
            state,
            p,
            "20 秒倒计时结束，已自动退出登录，同一工号的其它设备已接管".to_string(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_device::{fallback_device, resolve_device};
    use crate::config::SecurityConfig;
    use a11::model::SystemTimeId;
    use rusqlite::params;

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_sess_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
        let mut ids = SystemTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        let cfg = SecurityConfig {
            tls: false,
            tls_cert: String::new(),
            tls_key: String::new(),
            public_https: false,
            allowed_origins: Vec::new(),
            session_ttl: Duration::from_secs(3600),
            login_max_fail: 5,
            pangu_login_max_fail: 3,
            ip_login_max_fail: 20,
            login_lock: Duration::from_secs(60),
            audit_log: String::new(),
        };
        (AppState::new(conn, ids, cfg, None), dir)
    }

    fn add_user(state: &AppState, id: i64, name: &str) {
        state
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO main.users (id,password,name,phone,email) VALUES (?1,'x',?2,'','')",
                params![id, name],
            )
            .unwrap();
    }

    fn add_terminal(state: &AppState, id: i64, owner: i64, guid: a11::I128) {
        state
            .db
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO main.terminals \
                 (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
                 VALUES (?1,?2,x'',0,?3,'',0,0,0,'[]')",
                params![id, guid.to_sql(), owner],
            )
            .unwrap();
    }

    fn pending_pair(
        state: &AppState,
        incumbent_device: Option<DeviceCtx>,
        candidate_device: Option<DeviceCtx>,
    ) -> (Arc<Session>, Arc<Session>, String) {
        let inc = Arc::new(Session::default());
        let cand = Arc::new(Session::default());
        state.bind_session("t-inc", &inc, "100".to_string());
        if let Some(d) = incumbent_device {
            inc.bind_device(d);
        }
        let req = "req-1".to_string();
        start_pending(
            state,
            req.clone(),
            100,
            "100".to_string(),
            "张三".to_string(),
            String::new(),
            String::new(),
            "t-cand".to_string(),
            cand.clone(),
            candidate_device,
            "t-inc".to_string(),
            inc.clone(),
            "127.0.0.1".to_string(),
        )
        .unwrap();
        (inc, cand, req)
    }

    #[test]
    fn priority_four_tiers() {
        let (st, dir) = test_state("prio");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        let g1 = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        let g2 = a11::I128::from_hex("22222222-3333-4444-5555-666666666666");
        let g3 = a11::I128::from_hex("33333333-4444-5555-6666-777777777777");
        // Terminal id 本身已含 Terminal kind 高位，按升序取首个真实终端
        let t1 = (a11::model::IdKind::Terminal as i64) << 48 | 1001;
        let t2 = (a11::model::IdKind::Terminal as i64) << 48 | 1002;
        let t3 = (a11::model::IdKind::Terminal as i64) << 48 | 1003;
        add_terminal(&st, t1, 100, g1);
        add_terminal(&st, t2, 100, g2);
        add_terminal(&st, t3, 200, g3);
        st.db.lock().unwrap().execute(
            "INSERT INTO main.device_users (terminal_id,user_id,granted_by,granted_at,state) VALUES (?1,100,200,0,0)",
            params![t3],
        ).unwrap();

        let d1 = resolve_device(&st, 100, &g1).unwrap().unwrap();
        let d2 = resolve_device(&st, 100, &g2).unwrap().unwrap();
        let d3 = resolve_device(&st, 100, &g3).unwrap().unwrap();
        assert_eq!(device_priority(&st, 100, Some(&d1)).0, 4);
        assert_eq!(device_priority(&st, 100, Some(&d2)).0, 3);
        assert_eq!(device_priority(&st, 100, Some(&d3)).0, 2);
        assert_eq!(device_priority(&st, 100, Some(&fallback_device())).0, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accept_takeover_hands_over_session() {
        let (st, dir) = test_state("accept");
        add_user(&st, 100, "张三");
        let (inc, cand, req) = pending_pair(&st, None, None);
        assert_eq!(
            inc.drain().iter().filter(|m| matches!(m, ServerMsg::OtherDeviceLogin { countdown_secs: 20, .. })).count(),
            1
        );
        assert_eq!(
            cand.drain().iter().filter(|m| matches!(m, ServerMsg::LoginWaiting { countdown_secs: 20, .. })).count(),
            1
        );
        decide(&st, "t-inc", &inc, &req, true).unwrap();
        assert!(inc.drain().iter().any(|m| matches!(m, ServerMsg::SessionEnded { .. })));
        assert!(cand.drain().iter().any(|m| matches!(m, ServerMsg::Ready { .. })));
        assert_eq!(st.online.lock().unwrap().get("100").map(String::as_str), Some("t-cand"));
        assert!(st.pending_logins.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuse_same_or_higher_keeps_incumbent() {
        let (st, dir) = test_state("refuse");
        add_user(&st, 100, "张三");
        let (inc, cand, req) = pending_pair(&st, None, None); // 平级 1 vs 1
        decide(&st, "t-inc", &inc, &req, false).unwrap();
        assert!(cand.drain().iter().any(|m| matches!(m, ServerMsg::LoginRefused { .. })));
        assert_eq!(st.online.lock().unwrap().get("100").map(String::as_str), Some("t-inc"));
        assert!(st.pending_logins.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuse_lower_priority_forced_takeover() {
        let (st, dir) = test_state("forced");
        add_user(&st, 100, "张三");
        let primary = (a11::model::IdKind::Terminal as i64) << 48 | 1001;
        let g = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        add_terminal(&st, primary, 100, g);
        let high = resolve_device(&st, 100, &g).unwrap().unwrap(); // 4 级主设备
        let (inc, cand, req) = pending_pair(&st, Some(fallback_device()), Some(high));
        decide(&st, "t-inc", &inc, &req, false).unwrap();
        assert!(inc.drain().iter().any(|m| matches!(m, ServerMsg::SessionEnded { .. })));
        assert!(cand.drain().iter().any(|m| matches!(m, ServerMsg::Ready { .. })));
        assert_eq!(st.online.lock().unwrap().get("100").map(String::as_str), Some("t-cand"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancel_wait_keeps_incumbent() {
        let (st, dir) = test_state("cancel");
        add_user(&st, 100, "张三");
        let (inc, cand, req) = pending_pair(&st, None, None);
        cancel(&st, &cand, &req).unwrap();
        assert!(inc.drain().iter().any(|m| matches!(m, ServerMsg::TakeoverCancelled {})));
        assert_eq!(st.online.lock().unwrap().get("100").map(String::as_str), Some("t-inc"));
        assert!(st.pending_logins.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_auto_logout() {
        let (st, dir) = test_state("timeout");
        add_user(&st, 100, "张三");
        let (inc, cand, _) = pending_pair(&st, None, None);
        st.pending_logins.lock().unwrap().get_mut("100").unwrap().deadline =
            Instant::now() - Duration::from_secs(1);
        tick(&st);
        assert!(inc.drain().iter().any(|m| matches!(m, ServerMsg::SessionEnded { .. })));
        assert!(cand.drain().iter().any(|m| matches!(m, ServerMsg::Ready { .. })));
        assert_eq!(st.online.lock().unwrap().get("100").map(String::as_str), Some("t-cand"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
