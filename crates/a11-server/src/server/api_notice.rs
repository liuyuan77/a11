//! 部门公告：一张流程单 + 同层级扇形签收（2026-12-25 用户定调）。
//!
//! # 语义
//! - `owner_id` = 拥有者（实际流程发起人，默认 PANGU 11），`to_id` = 组织部门 id；
//! - `payload.content` = `NoticePayload`（正文 + 递减的 `pending: Vec<user_id>` + 已签名单）；
//! - `pending` 在开单瞬间按 `department_members` 原样展开本层直接成员（不穿透子部门、
//!   不做去重加工），服务器对 `pending ∪ {拥有者}` 统一下发同一份内容，不区分只读/可签收；
//! - 每 ack 一个从 `pending` 删一个，消息旁未读倒计数随之递减；
//! - `pending` 空 → 清正文、删单、给拥有者回签收结果；拥有者可提前终结（回执附未签名单）。
//! - 不派生子流程、不建树、不新增表列：全部落在独立流程库 `flow.flows` 一张表。

use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use a11::model::{IdKind, Message, NoticeMeta, ServerMsg};
use a11::util::{to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec, FLOW_ACTIVE};
use crate::state::{send_to, AppState, Session};

/// 公告流程类型编码（只加 `resource_types` 一行，不占 IdKind）。
pub(crate) const TYPE_DEPT_NOTICE: &str = "dept_notice";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoticePayload {
    message: Message,
    /// 待签收名单：每 ack 一个删一个，空即闭环
    pending: Vec<i64>,
    /// 开单时固定分母
    total: usize,
    /// 已签收名单（回执给拥有者用）
    signed: Vec<i64>,
}

impl NoticePayload {
    fn decode(content: &str) -> Result<Self> {
        serde_json::from_str(content).map_err(|e| anyhow!("公告流程内容解码失败：{e}"))
    }

    fn meta(&self, done: bool) -> NoticeMeta {
        NoticeMeta {
            ack_total: self.total,
            ack_pending: self.pending.len(),
            ack_done: done,
        }
    }
}

/// 校验目标是组织部门（`IdKind::Department` 且 `kind=0`）。
fn require_org_dept(state: &AppState, dept_raw: i64) -> Result<String> {
    if ((dept_raw >> 48) & 0x3FFF) as u16 != IdKind::Department.to_u16() {
        bail!("公告目标必须是组织部门");
    }
    let db = state.db.lock().unwrap();
    let row: Option<(String, i64)> = db
        .query_row(
            "SELECT name, kind FROM main.departments WHERE id=?1",
            params![dept_raw],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match row {
        Some((name, 0)) => Ok(name),
        _ => bail!("组织部门不存在：{}", to_wire(dept_raw)),
    }
}

/// 本层直接成员原样展开：主部门 + 兼任，不穿透子部门、不去重加工。
fn dept_members(state: &AppState, dept_raw: i64) -> Result<Vec<i64>> {
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT user_id FROM main.department_members WHERE dept_id=?1 ORDER BY user_id",
    )?;
    Ok(stmt.query_map(params![dept_raw], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 拥有者发起部门公告：开单 + 服务器统一下发给成员与拥有者。
pub(crate) fn send_notice(
    state: &AppState,
    session: &Arc<Session>,
    dept_id: &str,
    content: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let dept_raw = to_raw(dept_id)?;
    let content = content.trim().to_string();
    if content.is_empty() {
        bail!("公告内容不能为空");
    }
    require_org_dept(state, dept_raw)?;
    let pending = dept_members(state, dept_raw)?;
    if pending.is_empty() {
        bail!("该部门没有可签收的成员");
    }

    let sender_name: String = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT name FROM main.users WHERE id=?1",
            params![me_raw],
            |r| r.get(0),
        )
        .unwrap_or_default()
    };
    let mut msg = Message {
        id: String::new(),
        conv_id: dept_id.to_string(),
        sender_id: me.clone(),
        sender_name,
        content,
        created_at: a11::util::now(),
        state: 0,
        notice: Some(NoticeMeta {
            ack_total: pending.len(),
            ack_pending: pending.len(),
            ack_done: false,
        }),
    };
    let notice = NoticePayload {
        message: msg.clone(),
        total: pending.len(),
        pending: pending.clone(),
        signed: Vec::new(),
    };
    let fid = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_DEPT_NOTICE.to_string(),
            type_name: "部门公告".to_string(),
            initiator: me_raw,
            holder: dept_raw,
            resource_id: 0,
            correlation_id: 0,
            payload: serde_json::to_string(&notice)?,
            action: "notice".to_string(),
            note: "服务器下发".to_string(),
        },
    )?;
    // 消息 id 即流程单 id：签收与终结按 id O(1) 定位。
    msg.id = to_wire(fid);
    let mut notice = notice;
    notice.message = msg.clone();
    flow_engine::save_flow_content(state, fid, dept_raw, FLOW_ACTIVE, &serde_json::to_string(&notice)?)?;

    // 统一下发：成员 ∪ 拥有者，同一份内容，不区分只读/可签收。
    let mut audience = pending;
    if !audience.contains(&me_raw) {
        audience.push(me_raw);
    }
    for uid in audience {
        send_to(state, &to_wire(uid), ServerMsg::Message { message: msg.clone() });
    }
    state.audit(
        "dept_notice_send",
        &me,
        &format!("flow={} dept={} total={}", to_wire(fid), dept_id, notice.total),
    );
    Ok(vec![ServerMsg::MessageAck {
        message_id: msg.id,
        flow_id: to_wire(fid),
    }])
}

/// 广播一次签收进度（成员 ∪ 拥有者，在线者）。
fn broadcast_progress(state: &AppState, notice: &NoticePayload, owner_id: i64, fid: i64, done: bool) {
    let mut audience = notice.pending.clone();
    audience.extend(notice.signed.iter().copied());
    if !audience.contains(&owner_id) {
        audience.push(owner_id);
    }
    let evt = ServerMsg::NoticeAck {
        message_id: to_wire(fid),
        ack_total: notice.total,
        ack_pending: notice.pending.len(),
        ack_done: done,
    };
    for uid in audience {
        send_to(state, &to_wire(uid), evt.clone());
    }
}

/// 成员签收：从 `pending` 删一个；空则清正文、删单并给拥有者回结果。
pub(crate) fn ack_notice(
    state: &AppState,
    session: &Arc<Session>,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let fid = to_raw(message_id)?;
    let Some((owner_id, to_id, st, content)) = flow_engine::load_flow_content(state, fid)? else {
        bail!("公告不存在或已闭环");
    };
    if st != FLOW_ACTIVE {
        bail!("公告已闭环");
    }
    let mut notice = NoticePayload::decode(&content)?;
    if !notice.pending.contains(&me_raw) {
        bail!("你不在该公告的签收名单中");
    }
    notice.pending.retain(|x| *x != me_raw);
    notice.signed.push(me_raw);
    let done = notice.pending.is_empty();
    if done {
        // 清除内容并删单（终局）；正文不留在服务器。
        flow_engine::delete_flow(state, fid)?;
    } else {
        notice.message.notice = Some(notice.meta(false));
        flow_engine::save_flow_content(
            state,
            fid,
            to_id,
            st,
            &serde_json::to_string(&notice)?,
        )?;
    }
    broadcast_progress(state, &notice, owner_id, fid, done);
    if done {
        send_to(
            state,
            &to_wire(owner_id),
            ServerMsg::NoticeResult {
                message_id: to_wire(fid),
                ack_total: notice.total,
                ack_signed: notice.total,
                unread_ids: Vec::new(),
                closed_by_owner: false,
            },
        );
    }
    state.audit("dept_notice_ack", &me, &format!("flow={}", to_wire(fid)));
    Ok(vec![])
}

/// 拥有者提前终结（离线挂单出口）：清正文、删单，回执附未签名单。
pub(crate) fn close_notice(
    state: &AppState,
    session: &Arc<Session>,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let fid = to_raw(message_id)?;
    let Some((owner_id, _, st, content)) = flow_engine::load_flow_content(state, fid)? else {
        bail!("公告不存在或已闭环");
    };
    if me_raw != owner_id {
        bail!("只有拥有者可以结束公告");
    }
    if st != FLOW_ACTIVE {
        bail!("公告已闭环");
    }
    let notice = NoticePayload::decode(&content)?;
    let unread_ids = notice.pending.iter().map(|x| to_wire(*x)).collect();
    let ack_signed = notice.signed.len();
    let ack_total = notice.total;
    flow_engine::delete_flow(state, fid)?;
    // 终结即无待签收项：广播进度时清空 pending，避免 ack_done=true 却仍报未读数。
    let mut progress = notice.clone();
    progress.pending.clear();
    broadcast_progress(state, &progress, owner_id, fid, true);
    send_to(
        state,
        &to_wire(owner_id),
        ServerMsg::NoticeResult {
            message_id: to_wire(fid),
            ack_total,
            ack_signed,
            unread_ids,
            closed_by_owner: true,
        },
    );
    state.audit("dept_notice_close", &me, &format!("flow={}", to_wire(fid)));
    Ok(vec![])
}

/// 登录后补发在途公告：凡 `pending` 含我或我是拥有者，都能看到当前内容与进度。
pub(crate) fn pull_notices(state: &AppState, session: &Arc<Session>) -> Result<Vec<ServerMsg>> {
    let me_raw = to_raw(&session.current_uid()?)?;
    for (fid, owner_id, _, content) in flow_engine::active_flow_contents(state, TYPE_DEPT_NOTICE)? {
        let notice = NoticePayload::decode(&content)?;
        if owner_id != me_raw && !notice.pending.contains(&me_raw) {
            continue;
        }
        send_to(
            state,
            &to_wire(me_raw),
            ServerMsg::Message {
                message: notice.message.clone(),
            },
        );
        send_to(
            state,
            &to_wire(me_raw),
            ServerMsg::NoticeAck {
                message_id: to_wire(fid),
                ack_total: notice.total,
                ack_pending: notice.pending.len(),
                ack_done: false,
            },
        );
    }
    Ok(vec![])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use a11::model::{DEPARTMENT_ROOT_ID, SystemTimeId};
    use crate::state::Session;

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_notice_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
        let mut ids = SystemTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        let cfg = crate::config::SecurityConfig {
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

    fn session(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        let token = format!("t-notice-{uid}");
        state.sessions.lock().unwrap().insert(token.clone(), s.clone());
        state.bind_session(&token, &s, uid.to_string());
        s
    }

    fn dept_with_members(state: &AppState, dept: i64, members: &[i64]) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR REPLACE INTO main.departments (id,name,parent_id,kind) VALUES (?1,'公告部',?2,0)",
            params![dept, DEPARTMENT_ROOT_ID],
        )
        .unwrap();
        for &uid in members {
            db.execute(
                "INSERT OR REPLACE INTO main.users (id,password,name,primary_dept) VALUES (?1,'x',?2,?3)",
                params![uid, format!("u{uid}"), dept],
            )
            .unwrap();
        }
    }

    fn mid_of(events: &[ServerMsg]) -> String {
        events
            .iter()
            .find_map(|e| match e {
                ServerMsg::Message { message } => Some(message.id.clone()),
                _ => None,
            })
            .unwrap()
    }

    /// 扇形开单 → 统一下发 → ack 递减 → 归零删单并给拥有者回结果。
    #[test]
    fn notice_fanout_ack_decrements_and_closes_on_zero() {
        let (st, dir) = test_state("fanout");
        let dept = (IdKind::Department as i64) << 48 | 9001;
        dept_with_members(&st, dept, &[100, 200, 300]);
        let owner = session(&st, "11");
        let s100 = session(&st, "100");
        let s200 = session(&st, "200");
        let s300 = session(&st, "300");
        let _ = owner.drain();

        let sent = send_notice(&st, &owner, &to_wire(dept), "本周值班表").unwrap();
        assert!(sent.iter().any(|e| matches!(e, ServerMsg::MessageAck { .. })));
        let started = owner.drain();
        let mid = mid_of(&started);
        for s in [&s100, &s200, &s300] {
            let got = s.drain();
            let msg = got.iter().find_map(|e| match e {
                ServerMsg::Message { message } => Some(message.clone()),
                _ => None,
            }).unwrap();
            assert_eq!(msg.content, "本周值班表");
            assert_eq!(msg.notice.as_ref().unwrap().ack_total, 3);
            assert_eq!(msg.notice.as_ref().unwrap().ack_pending, 3);
        }
        // 拥有者不在部门成员表，也收到同一份服务器下发内容
        assert!(started.iter().any(|e| matches!(e, ServerMsg::Message { message } if message.id == mid)));

        ack_notice(&st, &s100, &mid).unwrap();
        let p = s200.drain().into_iter().find_map(|e| match e {
            ServerMsg::NoticeAck { ack_pending, .. } => Some(ack_pending),
            _ => None,
        }).unwrap();
        assert_eq!(p, 2);
        ack_notice(&st, &s200, &mid).unwrap();
        ack_notice(&st, &s300, &mid).unwrap();
        let done = owner.drain().into_iter().any(|e| matches!(e,
            ServerMsg::NoticeResult { ack_total, ack_signed, unread_ids, closed_by_owner: false, .. }
            if ack_total == 3 && ack_signed == 3 && unread_ids.is_empty()
        ));
        assert!(done, "归零应给拥有者回结果");
        assert_eq!(flow_engine::load_flow_content(&st, to_raw(&mid).unwrap()).unwrap(), None);
        assert!(ack_notice(&st, &s100, &mid).is_err(), "闭环后再签收应被拒");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 拥有者提前终结：清正文并把未签名单回给拥有者。
    #[test]
    fn notice_owner_close_returns_unread_ids() {
        let (st, dir) = test_state("close");
        let dept = (IdKind::Department as i64) << 48 | 9002;
        dept_with_members(&st, dept, &[100, 200, 300]);
        let owner = session(&st, "11");
        let s100 = session(&st, "100");
        let _ = owner.drain();
        send_notice(&st, &owner, &to_wire(dept), "临时通知").unwrap();
        let mid = mid_of(&owner.drain());
        ack_notice(&st, &s100, &mid).unwrap();
        let _ = s100.drain();

        close_notice(&st, &owner, &mid).unwrap();
        let got = owner.drain().into_iter().any(|e| matches!(e,
            ServerMsg::NoticeResult { ack_total, ack_signed, unread_ids, closed_by_owner: true, .. }
            if ack_total == 3 && ack_signed == 1 && unread_ids.len() == 2
        ));
        assert!(got);
        assert_eq!(flow_engine::load_flow_content(&st, to_raw(&mid).unwrap()).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 拥有者本人也在部门成员表时，同一份内容只下发一次且可正常签收。
    #[test]
    fn notice_owner_in_members_is_single_delivery_and_can_ack() {
        let (st, dir) = test_state("owner-in");
        let dept = (IdKind::Department as i64) << 48 | 9003;
        dept_with_members(&st, dept, &[11, 100]);
        let owner = session(&st, "11");
        let _ = owner.drain();
        send_notice(&st, &owner, &to_wire(dept), "部门内部通知").unwrap();
        let started = owner.drain();
        assert_eq!(started.iter().filter(|e| matches!(e, ServerMsg::Message { .. })).count(), 1);
        let mid = mid_of(&started);
        ack_notice(&st, &owner, &mid).unwrap();
        assert!(owner.drain().iter().any(|e| matches!(e,
            ServerMsg::NoticeAck { ack_pending: 1, .. }
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
