//! 部门公告：一张流程单 + 同层级并行回单 + 回程独立成表。
//!
//! # 语义（2026-12-27 定稿）
//! - 完整流程 id = `(owner_id, id)`，线上形态 `owner_id:id`；`owner_id` 是流程 id 的组成部分。
//! - `flows` 5 列：`owner_id / id / type_id / logic / payload`；`logic` 标记汇聚逻辑：
//!   `any` = 回 1 就过（首份回单定局，不需要第二人）；`all` = 都过才过（收齐才过）。
//!   `payload` 只放要原样转发的公告消息，服务器不从中判读状态。
//! - `flow_targets(owner_id, id, to_id)`：本层名单集合（开单时按 `department_members` 原样展开一层、
//!   不穿透子部门），过一个少一个；集合空即本层完。下一层看 `to_id`。
//! - `flow_returns`：回程表（返发起人的消息独立成表），参考 `chain.deltas` 的全量包语义——
//!   每次变化写一份 0 全量包（`id='0'`、`next_id`=变化时刻 wire、`payload`=当前结果快照整包），
//!   同一流程只留最新一份；**不再逐份推送 `NoticeReply` / `NoticeResult`**，发起人上线
//!   `PullReturns` 拉一份当前结果快照，终局快照（完成 / 提前结束）拉取后即消费清除。
//! - 拥有者可提前终结（`CloseNotice`，未回名单随回程快照）。

use std::sync::Arc;

use anyhow::{bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use a11::model::{IdKind, Message, NoticeMeta, ServerMsg};
use a11::util::{to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec, LOGIC_ALL, LOGIC_ANY, STORAGE_FULL};
use crate::state::{send_to, AppState, Session};

/// 公告流程类型编码（只加 `resource_types` 一行，不占 IdKind）。
pub(crate) const TYPE_DEPT_NOTICE: &str = "dept_notice";

/// 公告 payload：只承载要原样转发的公告消息；状态全部在 `logic` + `flow_targets` + `flow_returns`。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct NoticePayload {
    message: Message,
}

/// 回程快照（`flow.flow_returns.payload` 整包 JSON）：发起人当前结果视图。
///
/// 每次变化整包替换（Delta 0 全量包语义），旧稿不留；`replied_ids` 从上一份快照累积。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct NoticeSnapshot {
    /// 完整流程 id（owner_id:id）
    pub message_id: String,
    /// 汇聚逻辑：any / all
    pub logic: String,
    /// 固定分母（开单时本层人数）
    pub ack_total: usize,
    /// 当前剩余未回人数
    pub ack_pending: usize,
    /// 当前未回名单
    pub unread_ids: Vec<String>,
    /// 已回名单（从上一份快照累积）
    #[serde(default)]
    pub replied_ids: Vec<String>,
    /// 本层是否已完成（any 首单 / all 收齐）
    pub ack_done: bool,
    /// 是否由拥有者提前结束
    pub closed_by_owner: bool,
}

/// 事务内读该流程当前回程快照（无则 None）。
fn read_snapshot_in(conn: &Connection, owner_id: i64, flow_id: i64) -> Option<NoticeSnapshot> {
    conn.query_row(
        "SELECT payload FROM flow.flow_returns WHERE owner_id=?1 AND flow_id=?2",
        params![owner_id, flow_id],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .and_then(|raw| serde_json::from_str::<NoticeSnapshot>(&raw).ok())
}

/// 汇聚逻辑归一：空缺省 = `all`（都过才过）。
fn normalize_logic(raw: &str) -> Result<&'static str> {
    match raw.trim() {
        "" | LOGIC_ALL => Ok(LOGIC_ALL),
        LOGIC_ANY => Ok(LOGIC_ANY),
        other => bail!("logic 只能是 any / all（收到：{other}）"),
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
    Ok(stmt
        .query_map(params![dept_raw], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

fn notice_type_id(state: &AppState) -> Result<i64> {
    flow_engine::type_id(state, TYPE_DEPT_NOTICE, "部门公告", STORAGE_FULL)
}

/// 拥有者发起部门公告：开单（写 `logic` + `flow_targets` 本层名单）+ 写首份回程快照
/// + 对组成员统一下发同一份消息。
pub(crate) fn send_notice(
    state: &AppState,
    session: &Arc<Session>,
    dept_id: &str,
    content: &str,
    logic: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let dept_raw = to_raw(dept_id)?;
    let content = content.trim().to_string();
    if content.is_empty() {
        bail!("公告内容不能为空");
    }
    let logic = normalize_logic(logic)?;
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
    let initial_payload = serde_json::to_string(&NoticePayload {
        message: msg.clone(),
    })?;
    let fid = flow_engine::open_flow_ex(
        state,
        &FlowSpec {
            type_code: TYPE_DEPT_NOTICE.to_string(),
            type_name: "部门公告".to_string(),
            initiator: me_raw,
            holder: dept_raw,
            resource_id: 0,
            correlation_id: 0,
            payload: initial_payload,
            action: "notice".to_string(),
            note: "服务器下发".to_string(),
        },
        logic,
        &pending,
    )?;
    let full_id = flow_engine::full_flow_id(me_raw, fid);
    // 消息 id 即完整流程 id（owner_id:id）：回单与终结按完整 id 定位。
    msg.id = full_id.clone();
    let payload = serde_json::to_string(&NoticePayload {
        message: msg.clone(),
    })?;
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE flow.flows SET payload=?1 WHERE owner_id=?2 AND id=?3",
            params![payload, me_raw, fid],
        )?;
    }

    // 回程表首份快照（0 全量包）：全员未回、无人已回。
    let snap = NoticeSnapshot {
        message_id: full_id.clone(),
        logic: logic.to_string(),
        ack_total: pending.len(),
        ack_pending: pending.len(),
        unread_ids: pending.iter().map(|x| to_wire(*x)).collect(),
        replied_ids: Vec::new(),
        ack_done: false,
        closed_by_owner: false,
    };
    flow_engine::write_return_snapshot(state, me_raw, fid, &serde_json::to_string(&snap)?)?;

    // 统一下发：只按本层名单（flow_targets）发同一份消息，不区分只读/可签收。
    for uid in &pending {
        send_to(state, &to_wire(*uid), ServerMsg::Message { message: msg.clone() });
    }
    state.audit(
        "dept_notice_send",
        &me,
        &format!(
            "flow={} dept={} logic={} total={}",
            full_id,
            to_wire(dept_raw),
            logic,
            pending.len()
        ),
    );
    Ok(vec![ServerMsg::MessageAck {
        message_id: full_id.clone(),
        flow_id: full_id,
    }])
}

/// 已回单后给组内广播一次进度（剩余未回人数；`ack_done` 说明本层是否已过）。
fn broadcast_progress(
    state: &AppState,
    message_id: &str,
    audience: &[i64],
    ack_pending: usize,
    done: bool,
) {
    let evt = ServerMsg::NoticeAck {
        message_id: message_id.to_string(),
        ack_pending,
        ack_done: done,
    };
    for uid in audience {
        send_to(state, &to_wire(*uid), evt.clone());
    }
}

/// 成员回单：从本层 `flow_targets` 删掉自己这一行（过一个少一个），
/// 并在回程表写一份新的 0 全量包（当前结果快照，返发起人）。
///
/// - `logic = any`：首份回单即定局（不需要第二人），本层完成；
/// - `logic = all`：集合删空才完成。
/// - 完成 → 删单（回程快照独立成表、保留待发起人上线拉取）。
pub(crate) fn ack_notice(
    state: &AppState,
    session: &Arc<Session>,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let (owner_id, fid) = flow_engine::parse_full_flow_id(message_id)?;
    flow_engine::ensure_tables(state)?;
    let kind = notice_type_id(state)?;
    let now = a11::util::datetime_i64();

    let (done, remaining) = {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT logic, type_id FROM flow.flows WHERE owner_id=?1 AND id=?2",
                params![owner_id, fid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((logic, type_id)) = row else {
            bail!("公告不存在或已闭环");
        };
        if type_id != kind {
            bail!("公告不存在或已闭环");
        }
        let in_list: i64 = tx.query_row(
            "SELECT COUNT(*) FROM flow.flow_targets WHERE owner_id=?1 AND id=?2 AND to_id=?3",
            params![owner_id, fid, me_raw],
            |r| r.get(0),
        )?;
        if in_list == 0 {
            bail!("你不在该公告的签收名单中");
        }
        tx.execute(
            "DELETE FROM flow.flow_targets WHERE owner_id=?1 AND id=?2 AND to_id=?3",
            params![owner_id, fid, me_raw],
        )?;
        let remaining = flow_engine::targets_in(&tx, owner_id, fid)?;
        let done = logic == LOGIC_ANY || remaining.is_empty();

        // 回程：每次变化写一份 0 全量包（整包替换上一份，只留当前结果）。
        let prev = read_snapshot_in(&tx, owner_id, fid);
        let ack_total = prev
            .as_ref()
            .map(|p| p.ack_total)
            .unwrap_or(remaining.len() + 1)
            .max(remaining.len() + 1);
        let mut replied_ids = prev.map(|p| p.replied_ids).unwrap_or_default();
        if !replied_ids.iter().any(|x| x == &me) {
            replied_ids.push(me.clone());
        }
        let snap = NoticeSnapshot {
            message_id: message_id.to_string(),
            logic: logic.clone(),
            ack_total,
            ack_pending: remaining.len(),
            unread_ids: remaining.iter().map(|x| to_wire(*x)).collect(),
            replied_ids,
            ack_done: done,
            closed_by_owner: false,
        };
        flow_engine::write_return_snapshot_in(
            &tx,
            owner_id,
            fid,
            &serde_json::to_string(&snap)?,
            now,
        )?;

        if done {
            // 本层完成（any 首单即定；all 集合空）：删单；终局快照留在 flow_returns 等发起人拉取。
            tx.execute(
                "DELETE FROM flow.flow_targets WHERE owner_id=?1 AND id=?2",
                params![owner_id, fid],
            )?;
            tx.execute(
                "DELETE FROM flow.flows WHERE owner_id=?1 AND id=?2",
                params![owner_id, fid],
            )?;
        }
        tx.commit()?;
        (done, remaining)
    };

    let mut audience = remaining.clone();
    audience.push(me_raw);
    broadcast_progress(state, message_id, &audience, remaining.len(), done);
    state.audit(
        "dept_notice_ack",
        &me,
        &format!("flow={message_id} done={done}"),
    );
    Ok(vec![])
}

/// 拥有者提前终结（离线挂单出口）：写终局回程快照（未回名单随快照）、删单。
pub(crate) fn close_notice(
    state: &AppState,
    session: &Arc<Session>,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let (owner_id, fid) = flow_engine::parse_full_flow_id(message_id)?;
    flow_engine::ensure_tables(state)?;
    let kind = notice_type_id(state)?;
    let now = a11::util::datetime_i64();
    let unread: Vec<i64> = {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        let row: Option<(i64, i64)> = tx
            .query_row(
                "SELECT owner_id, type_id FROM flow.flows WHERE owner_id=?1 AND id=?2",
                params![owner_id, fid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((row_owner, type_id)) = row else {
            bail!("公告不存在或已闭环");
        };
        if type_id != kind {
            bail!("公告不存在或已闭环");
        }
        if me_raw != row_owner {
            bail!("只有拥有者可以结束公告");
        }
        let unread = flow_engine::targets_in(&tx, owner_id, fid)?;
        let prev = read_snapshot_in(&tx, owner_id, fid);
        let (logic, ack_total, replied_ids) = match prev {
            Some(p) => (p.logic, p.ack_total.max(unread.len()), p.replied_ids),
            None => (LOGIC_ALL.to_string(), unread.len(), Vec::new()),
        };
        let snap = NoticeSnapshot {
            message_id: message_id.to_string(),
            logic,
            ack_total,
            ack_pending: unread.len(),
            unread_ids: unread.iter().map(|x| to_wire(*x)).collect(),
            replied_ids,
            ack_done: true,
            closed_by_owner: true,
        };
        flow_engine::write_return_snapshot_in(
            &tx,
            owner_id,
            fid,
            &serde_json::to_string(&snap)?,
            now,
        )?;
        tx.execute(
            "DELETE FROM flow.flow_targets WHERE owner_id=?1 AND id=?2",
            params![owner_id, fid],
        )?;
        tx.execute(
            "DELETE FROM flow.flows WHERE owner_id=?1 AND id=?2",
            params![owner_id, fid],
        )?;
        tx.commit()?;
        unread
    };
    broadcast_progress(state, message_id, &unread, unread.len(), true);
    state.audit("dept_notice_close", &me, &format!("flow={message_id}"));
    Ok(vec![])
}

/// 发起人上线拉取回程快照（`flow_returns`）：每个流程一条当前结果。
///
/// 终局快照（`ack_done` / `closed_by_owner`）送达即消费清除；在途快照保留、随每次变化覆盖。
pub(crate) fn pull_returns(state: &AppState, session: &Arc<Session>) -> Result<Vec<ServerMsg>> {
    let me_raw = to_raw(&session.current_uid()?)?;
    flow_engine::ensure_tables(state)?;
    let rows = flow_engine::return_snapshots_for_owner(state, me_raw)?;
    let mut items = Vec::new();
    let mut consumed: Vec<i64> = Vec::new();
    for row in rows {
        let terminal = serde_json::from_str::<NoticeSnapshot>(&row.payload)
            .map(|s| s.ack_done || s.closed_by_owner)
            .unwrap_or(false);
        if terminal {
            consumed.push(row.flow_id);
        }
        items.push(a11::model::FlowReturnView {
            seq: row.seq,
            flow_id: flow_engine::full_flow_id(row.owner_id, row.flow_id),
            id: row.id,
            next_id: row.next_id,
            payload: row.payload,
            created_at: row.created_at,
        });
    }
    for fid in consumed {
        flow_engine::delete_return_snapshot(state, me_raw, fid)?;
    }
    if items.is_empty() {
        return Ok(vec![]);
    }
    Ok(vec![ServerMsg::Returns { items }])
}

/// 登录后补发在途公告：按 `flow_targets` 里还有我这一行的单补发（离线上线也能看到并回单）。
pub(crate) fn pull_notices(state: &AppState, session: &Arc<Session>) -> Result<Vec<ServerMsg>> {
    let me_raw = to_raw(&session.current_uid()?)?;
    flow_engine::ensure_tables(state)?;
    let kind = notice_type_id(state)?;
    let rows: Vec<(i64, i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.owner_id, f.id, f.payload FROM flow.flows f \
             JOIN flow.flow_targets t ON t.owner_id=f.owner_id AND t.id=f.id \
             WHERE f.type_id=?1 AND t.to_id=?2",
        )?;
        stmt.query_map(params![kind, me_raw], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    for (owner_id, fid, payload) in rows {
        let notice = match serde_json::from_str::<NoticePayload>(&payload) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let remaining = {
            let db = state.db.lock().unwrap();
            flow_engine::targets_in(&db, owner_id, fid)?.len()
        };
        let mut msg = notice.message.clone();
        let total = msg.notice.as_ref().map(|n| n.ack_total).unwrap_or(remaining);
        msg.notice = Some(NoticeMeta {
            ack_total: total.max(remaining),
            ack_pending: remaining,
            ack_done: false,
        });
        send_to(state, &to_wire(me_raw), ServerMsg::Message { message: msg });
        send_to(
            state,
            &to_wire(me_raw),
            ServerMsg::NoticeAck {
                message_id: flow_engine::full_flow_id(owner_id, fid),
                ack_pending: remaining,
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

    fn flow_gone(st: &AppState, full_id: &str) -> bool {
        let (owner, id) = flow_engine::parse_full_flow_id(full_id).unwrap();
        !flow_engine::flow_exists(st, owner, id).unwrap()
    }

    /// 读当前回程快照（`flow_returns` 一行）。
    fn return_snapshot(st: &AppState, full_id: &str) -> Option<NoticeSnapshot> {
        let (owner, id) = flow_engine::parse_full_flow_id(full_id).unwrap();
        let db = st.db.lock().unwrap();
        let raw: Option<String> = db
            .query_row(
                "SELECT payload FROM flow.flow_returns WHERE owner_id=?1 AND flow_id=?2",
                params![owner, id],
                |r| r.get(0),
            )
            .optional()
            .unwrap();
        raw.and_then(|r| serde_json::from_str(&r).ok())
    }

    /// 回程表原始行：(seq, id, next_id, payload)。
    fn return_row(st: &AppState, full_id: &str) -> Option<(i64, String, String, String)> {
        let (owner, id) = flow_engine::parse_full_flow_id(full_id).unwrap();
        let db = st.db.lock().unwrap();
        db.query_row(
            "SELECT seq, id, next_id, payload FROM flow.flow_returns WHERE owner_id=?1 AND flow_id=?2",
            params![owner, id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .unwrap()
    }

    fn return_rows_count(st: &AppState, full_id: &str) -> i64 {
        let (owner, id) = flow_engine::parse_full_flow_id(full_id).unwrap();
        let db = st.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM flow.flow_returns WHERE owner_id=?1 AND flow_id=?2",
            params![owner, id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// 发起人拉取回程快照（`PullReturns`）。
    fn pull(st: &AppState, owner: &Arc<Session>) -> Vec<a11::model::FlowReturnView> {
        pull_returns(st, owner)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                ServerMsg::Returns { items } => Some(items),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// 同层级并行开单 → 统一下发 → ack 递减写回程快照 → 归零删单（快照仍留）→ 发起人拉取消费。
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

        let sent = send_notice(&st, &owner, &to_wire(dept), "本周值班表", "all").unwrap();
        assert!(sent.iter().any(|e| matches!(e, ServerMsg::MessageAck { .. })));
        let started = owner.drain();
        assert!(!started.iter().any(|e| matches!(e, ServerMsg::Message { .. })),
            "拥有者不在组内，不额外下发公告内容");
        let mut mid = String::new();
        for s in [&s100, &s200, &s300] {
            let got = s.drain();
            let msg = got.iter().find_map(|e| match e {
                ServerMsg::Message { message } => Some(message.clone()),
                _ => None,
            }).unwrap();
            assert_eq!(msg.content, "本周值班表");
            assert_eq!(msg.notice.as_ref().unwrap().ack_total, 3);
            assert_eq!(msg.notice.as_ref().unwrap().ack_pending, 3);
            mid = msg.id;
        }
        assert!(mid.contains(':'), "公告消息 id 应为完整流程 id(owner:id)");
        // 开单即写首份回程快照（0 全量包，全员未回）。
        let init = return_snapshot(&st, &mid).unwrap();
        assert_eq!(init.ack_total, 3);
        assert_eq!(init.ack_pending, 3);
        assert_eq!(init.unread_ids.len(), 3);
        assert!(!init.ack_done && !init.closed_by_owner);

        ack_notice(&st, &s100, &mid).unwrap();
        let p = s200.drain().into_iter().find_map(|e| match e {
            ServerMsg::NoticeAck { ack_pending, ack_done, .. } => Some((ack_pending, ack_done)),
            _ => None,
        }).unwrap();
        assert_eq!(p, (2, false));
        assert!(owner.drain().is_empty(), "不再逐份推送 NoticeReply 给发起人");
        let snap1 = return_snapshot(&st, &mid).unwrap();
        assert_eq!(snap1.ack_pending, 2);
        assert_eq!(snap1.unread_ids, vec!["200".to_string(), "300".to_string()]);
        assert_eq!(snap1.replied_ids, vec!["100".to_string()]);
        assert!(!snap1.ack_done);
        assert!(!flow_gone(&st, &mid), "未收齐单仍在");

        ack_notice(&st, &s200, &mid).unwrap();
        ack_notice(&st, &s300, &mid).unwrap();
        let done = return_snapshot(&st, &mid).unwrap();
        assert!(done.ack_done, "归零后回程快照应标记完成");
        assert!(done.unread_ids.is_empty());
        assert_eq!(done.replied_ids.len(), 3);
        assert!(flow_gone(&st, &mid), "归零删单");
        assert!(ack_notice(&st, &s100, &mid).is_err(), "闭环后再签收应被拒");
        assert_eq!(return_rows_count(&st, &mid), 1, "终局快照独立成表、留待发起人拉取");

        let got = pull(&st, &owner);
        assert_eq!(got.len(), 1, "发起人上线拉到一份当前结果快照");
        assert_eq!(got[0].flow_id, mid);
        assert_eq!(got[0].id, "0", "0 全量包");
        assert_eq!(return_rows_count(&st, &mid), 0, "终局快照拉取后消费清除");
        assert!(pull(&st, &owner).is_empty(), "再次拉取不再有终局快照");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `logic=any`：首份回单即定局（1 人回单即可，不需要第二人）。
    #[test]
    fn notice_any_logic_closes_on_first_reply() {
        let (st, dir) = test_state("any");
        let dept = (IdKind::Department as i64) << 48 | 9005;
        dept_with_members(&st, dept, &[100, 200, 300]);
        let owner = session(&st, "11");
        let s100 = session(&st, "100");
        let s200 = session(&st, "200");
        let _ = owner.drain();
        send_notice(&st, &owner, &to_wire(dept), "任一回复即可", "any").unwrap();
        let _ = owner.drain();
        let mid = mid_of(&s100.drain());
        let _ = s200.drain();

        ack_notice(&st, &s100, &mid).unwrap();
        assert!(owner.drain().is_empty(), "不再逐份推送 NoticeReply/NoticeResult");
        let done = return_snapshot(&st, &mid).unwrap();
        assert!(done.ack_done, "any：首份回单即完成");
        assert_eq!(done.unread_ids, vec!["200".to_string(), "300".to_string()]);
        assert_eq!(done.replied_ids, vec!["100".to_string()]);
        assert!(!done.closed_by_owner);
        assert!(flow_gone(&st, &mid));
        assert!(ack_notice(&st, &s200, &mid).is_err(), "any 完成后第二人不得再回单");

        let got = pull(&st, &owner);
        assert_eq!(got.len(), 1);
        let snap: NoticeSnapshot = serde_json::from_str(&got[0].payload).unwrap();
        assert!(snap.ack_done);
        assert_eq!(snap.unread_ids.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 拥有者提前终结：终局快照带未签名单，删单；发起人拉取消费。
    #[test]
    fn notice_owner_close_returns_unread_ids() {
        let (st, dir) = test_state("close");
        let dept = (IdKind::Department as i64) << 48 | 9002;
        dept_with_members(&st, dept, &[100, 200, 300]);
        let owner = session(&st, "11");
        let s100 = session(&st, "100");
        let _ = owner.drain();
        send_notice(&st, &owner, &to_wire(dept), "临时通知", "all").unwrap();
        let _ = owner.drain();
        let mid = mid_of(&s100.drain());
        ack_notice(&st, &s100, &mid).unwrap();
        let _ = s100.drain();

        close_notice(&st, &owner, &mid).unwrap();
        assert!(owner.drain().is_empty(), "终结结果走回程表、不推送");
        let snap = return_snapshot(&st, &mid).unwrap();
        assert!(snap.closed_by_owner && snap.ack_done);
        assert_eq!(snap.unread_ids.len(), 2);
        assert_eq!(snap.replied_ids, vec!["100".to_string()]);
        assert_eq!(snap.ack_pending, 2);
        assert!(flow_gone(&st, &mid));

        let got = pull(&st, &owner);
        assert_eq!(got.len(), 1);
        let parsed: NoticeSnapshot = serde_json::from_str(&got[0].payload).unwrap();
        assert!(parsed.closed_by_owner);
        assert_eq!(parsed.unread_ids.len(), 2);
        assert_eq!(return_rows_count(&st, &mid), 0);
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
        send_notice(&st, &owner, &to_wire(dept), "部门内部通知", "all").unwrap();
        let started = owner.drain();
        assert_eq!(started.iter().filter(|e| matches!(e, ServerMsg::Message { .. })).count(), 1);
        let mid = mid_of(&started);
        ack_notice(&st, &owner, &mid).unwrap();
        assert!(owner.drain().iter().any(|e| matches!(e,
            ServerMsg::NoticeAck { ack_pending: 1, .. }
        )));
        let snap = return_snapshot(&st, &mid).unwrap();
        assert_eq!(snap.ack_pending, 1);
        assert_eq!(snap.replied_ids, vec!["11".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 每人回复都更新回程快照（0 全量包覆盖，不留历史）；回程表 seq 递增、next_id 为变化时刻。
    #[test]
    fn notice_each_reply_overwrites_return_snapshot_as_full_packet() {
        let (st, dir) = test_state("each-reply");
        let dept = (IdKind::Department as i64) << 48 | 9004;
        dept_with_members(&st, dept, &[100, 200, 300]);
        let owner = session(&st, "11");
        let s100 = session(&st, "100");
        let s200 = session(&st, "200");
        let _ = owner.drain();
        send_notice(&st, &owner, &to_wire(dept), "每人返还", "all").unwrap();
        let _ = owner.drain();
        let mid = mid_of(&s100.drain());
        let _ = s200.drain();

        let (seq0, id0, next0, _) = return_row(&st, &mid).unwrap();
        assert_eq!(id0, "0", "全量包起点恒 0");
        let next_raw = a11::model::block_id_from_wire(&next0).unwrap();
        assert!(next_raw > 0, "next_id 应为变化时刻 wire");

        ack_notice(&st, &s100, &mid).unwrap();
        let snap1 = return_snapshot(&st, &mid).unwrap();
        assert_eq!(snap1.ack_pending, 2);
        assert_eq!(snap1.replied_ids, vec!["100".to_string()]);
        assert_eq!(snap1.unread_ids, vec!["200".to_string(), "300".to_string()]);
        assert!(owner.drain().is_empty(), "未收齐时不再推送 NoticeReply");

        ack_notice(&st, &s200, &mid).unwrap();
        let snap2 = return_snapshot(&st, &mid).unwrap();
        assert_eq!(snap2.ack_pending, 1);
        assert_eq!(snap2.replied_ids, vec!["100".to_string(), "200".to_string()]);
        assert_eq!(snap2.unread_ids, vec!["300".to_string()]);
        assert_eq!(return_rows_count(&st, &mid), 1, "同一流程只留最新一份快照");
        let (seq2, id2, _, _) = return_row(&st, &mid).unwrap();
        assert!(seq2 > seq0, "每次变化新全量包、链序递增");
        assert_eq!(id2, "0");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
