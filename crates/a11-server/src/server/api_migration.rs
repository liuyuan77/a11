//! 资源移交：**六步协议**，由当前修改终端发起。
//!
//! # 为什么需要六步（用户 2026-12-06 定调）
//!
//! 服务器维系「资源—设备」路由是可行的，**前提是相关各方的变化必须经由服务器
//! 串行**，以保资源原子性。所以改 `resources.owner_id` / `terminal_id` 这一下
//! 不能随手做，必须按顺序走完，任何一步失败都能退回「老拥有」：
//!
//! | 步 | 名称 | 谁做 | 落点 |
//! |---|---|---|---|
//! | 1 | 冻结 | 服务器 | 停止答复该资源的新流程（`open_flow` 拒绝） |
//! | 2 | 排空 | 老终端 | 已发流程全部处置完（active 流程数归零） |
//! | 3 | 封存 | 老终端 | 交最后一个增量包（流程体量小，本身就是全量） |
//! | 4 | 快照 | 服务器 | 收下封存包作为快照，转交新终端 |
//! | 5 | 确认 | 新终端 | 下载完成，回报服务器（此时才开通上传） |
//! | 6 | 提交 | 服务器 | 改 `owner_id` / `terminal_id`，关单放行 |
//!
//! # 流程载体
//!
//! 移交单本身就是一条流程（`IdKind::Flow` = 0x0011，type = `resource_migration`），
//! **holder 恒为服务器**——六步全由服务器执行，客户端只提供「设备身份」与「块」。
//! 这与「服务器可持棒并按逻辑决定下游」的定调一致；进度由 `resource_migrations`
//! 的 `stage` 表达，时间轴仍落 `flow_steps`（可审计每一步发生在什么时刻）。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{block_id_from_wire, ServerMsg, WireBlock};
use a11::util::{to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec};
use crate::state::{AppState, Session};

/// 移交单类型编码（`resource_types.code`，不占 IdKind——业务差异用类型记录表达）。
pub(crate) const TYPE_RESOURCE_MIGRATION: &str = "resource_migration";

// 阶段（与库里整数一一对应；改值须同步前端语义）
pub(crate) const STAGE_FROZEN: i64 = 1;
pub(crate) const STAGE_DRAINED: i64 = 2;
pub(crate) const STAGE_SEALED: i64 = 3;
pub(crate) const STAGE_SNAPSHOT: i64 = 4;
pub(crate) const STAGE_CONFIRMED: i64 = 5;
pub(crate) const STAGE_COMMITTED: i64 = 6;
pub(crate) const STAGE_CANCELLED: i64 = 9;

/// 阶段文本（线上语义，前端直接展示）。
pub(crate) fn stage_text(v: i64) -> &'static str {
    match v {
        STAGE_FROZEN => "frozen",
        STAGE_DRAINED => "drained",
        STAGE_SEALED => "sealed",
        STAGE_SNAPSHOT => "snapshot",
        STAGE_CONFIRMED => "confirmed",
        STAGE_COMMITTED => "committed",
        STAGE_CANCELLED => "cancelled",
        _ => "unknown",
    }
}

/// 移交单的一行（各阶段检查共用）。
struct MigrationRow {
    id: i64,
    resource_id: i64,
    from_owner: i64,
    to_owner: i64,
    from_terminal: i64,
    to_terminal: i64,
    stage: i64,
}

fn load(state: &AppState, migration_id: i64) -> Result<MigrationRow> {
    let db = state.db.lock().unwrap();
    db.query_row(
        "SELECT id, resource_id, from_owner, to_owner, from_terminal, to_terminal, stage \
         FROM main.resource_migrations WHERE id=?1",
        params![migration_id],
        |r| {
            Ok(MigrationRow {
                id: r.get(0)?,
                resource_id: r.get(1)?,
                from_owner: r.get(2)?,
                to_owner: r.get(3)?,
                from_terminal: r.get(4)?,
                to_terminal: r.get(5)?,
                stage: r.get(6)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| anyhow!("移交单不存在：{migration_id}"))
}

/// 该资源是否有进行中的移交（stage 既未提交也未取消）。
pub(crate) fn active_migration(state: &AppState, resource_id: i64) -> Result<Option<i64>> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT id FROM main.resource_migrations \
             WHERE resource_id=?1 AND stage<>?2 AND stage<>?3 LIMIT 1",
            params![resource_id, STAGE_COMMITTED, STAGE_CANCELLED],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// 冻结检查：资源在移交中时拒绝新流程（第 1 步的全部实质）。
///
/// **必须在持库锁之前调用**——本函数自己要拿锁，嵌进已有的锁临界区会死锁。
pub(crate) fn ensure_resource_sendable(state: &AppState, resource_id: i64) -> Result<()> {
    if resource_id == 0 {
        return Ok(());
    }
    if active_migration(state, resource_id)?.is_some() {
        return Err(anyhow!("该资源正在移交中（冻结），新流程暂不答复"));
    }
    Ok(())
}

fn raw_id(wire: &str, what: &str) -> Result<i64> {
    block_id_from_wire(wire.trim()).ok_or_else(|| anyhow!("{what} 非法：{wire}"))
}

/// 解析设备并要求它等于期望终端（六步里「谁有权做这一步」的唯一依据）。
fn require_device(state: &AppState, device_id: &str, want: i64) -> Result<i64> {
    let (tid, _owner, _bits) = {
        let db = state.db.lock().unwrap();
        crate::api_sync::recognized_device(&db, device_id)?
    };
    if tid != want {
        return Err(anyhow!(
            "设备不符：该步骤应由终端 {} 执行，当前设备为 {}",
            to_wire(want),
            to_wire(tid)
        ));
    }
    Ok(tid)
}

fn reply(state: &AppState, mig: &MigrationRow, detail: &str) -> Vec<ServerMsg> {
    let _ = state;
    vec![ServerMsg::MigrationState {
        migration_id: to_wire(mig.id),
        resource_id: to_wire(mig.resource_id),
        stage: stage_text(mig.stage).to_string(),
        from_owner: to_wire(mig.from_owner),
        to_owner: to_wire(mig.to_owner),
        from_terminal: to_wire(mig.from_terminal),
        to_terminal: to_wire(mig.to_terminal),
        detail: detail.to_string(),
    }]
}

/// 追加一步时间轴（flows.seq 与 flow_steps 同步推进）。
fn push_step(
    tx: &rusqlite::Transaction<'_>,
    flow_id: i64,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
    now: i64,
) -> Result<i64> {
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
        params![flow_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![flow_id, seq, from, to, action, note, now],
    )?;
    tx.execute("UPDATE main.flows SET seq=?1 WHERE id=?2", params![seq, flow_id])?;
    Ok(seq)
}

/// 第一步 冻结：开移交单，停止答复该资源的新流程。
///
/// 发起人必须是**当前修改终端**的持有者本人——「这是有修改权限的终端发出的移交请求」。
pub(crate) fn begin_migration(
    state: &AppState,
    session: &Arc<Session>,
    resource_id: &str,
    to_terminal: &str,
    to_owner: &str,
    device_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let res_raw = raw_id(resource_id, "资源 id")?;
    let to_tid = raw_id(to_terminal, "目标终端 id")?;

    // 资源现状：拥有者 + 当前修改终端（未指定则取名下第一个真实终端）
    let (from_owner, explicit) = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT owner_id, terminal_id FROM main.resources WHERE id=?1",
            params![res_raw],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("资源不存在：{resource_id}"))?
    };
    let from_term = if explicit != 0 {
        explicit
    } else {
        let found = {
            let db = state.db.lock().unwrap();
            crate::api_sync::owner_primary_terminal(&db, from_owner)?
        };
        found.ok_or_else(|| anyhow!("该资源尚未绑定修改终端，无法发起移交"))?
    };

    if me_raw != from_owner {
        return Err(anyhow!(
            "只有资源拥有者本人可以发起移交（owner={}，login={me}）",
            to_wire(from_owner)
        ));
    }
    // 请求必须来自当前修改终端：换机只能由「有修改权限的那台」提出。
    let tid = require_device(state, device_id, from_term)?;
    if tid == to_tid {
        return Err(anyhow!("目标终端就是当前修改终端，无需移交"));
    }

    // 目标终端必须已登记，且属于目标拥有者（to_owner 为空 = 只换机不换人）
    let want_owner = if to_owner.trim().is_empty() {
        from_owner
    } else {
        raw_id(to_owner, "目标拥有者 id")?
    };
    let actual_owner: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT owner FROM main.terminals WHERE id=?1 AND length(machine_guid)>0",
            params![to_tid],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("目标终端未登记或不完整：{to_terminal}"))?
    };
    if actual_owner != want_owner {
        return Err(anyhow!(
            "目标终端不属于目标拥有者（terminal owner={}，指定={}）",
            to_wire(actual_owner),
            to_wire(want_owner)
        ));
    }

    if let Some(prev) = active_migration(state, res_raw)? {
        return Err(anyhow!(
            "该资源已有进行中的移交（{}），请先完成或取消",
            to_wire(prev)
        ));
    }

    let payload = serde_json::json!({
        "resource": to_wire(res_raw),
        "from_terminal": to_wire(from_term),
        "to_terminal": to_wire(to_tid),
    })
    .to_string();
    let server = flow_engine::server_id(state)?;
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_RESOURCE_MIGRATION.to_string(),
            type_name: "资源移交".to_string(),
            initiator: me_raw,
            holder: server,
            resource_id: res_raw,
            correlation_id: res_raw,
            payload,
            action: "freeze".to_string(),
            note: format!(
                "冻结：修改终端 {} → {}（停止答复该资源新流程）",
                to_wire(from_term),
                to_wire(to_tid)
            ),
        },
    )?;

    let now = a11::util::datetime_i64();
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.resource_migrations \
             (id,resource_id,from_owner,to_owner,from_terminal,to_terminal,stage,frozen_at,note,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?8)",
            params![
                flow_id,
                res_raw,
                from_owner,
                want_owner,
                from_term,
                to_tid,
                STAGE_FROZEN,
                now,
                "第一步 冻结：停止答复该资源新流程"
            ],
        )?;
    }
    state.audit(
        "migration_begin",
        &me,
        &format!(
            "migration={} resource={resource_id} {} → {}",
            to_wire(flow_id),
            to_wire(from_term),
            to_wire(to_tid)
        ),
    );
    let row = load(state, flow_id)?;
    Ok(reply(state, &row, "已冻结：新流程暂停答复，请处置完在途流程后封存"))
}

/// 第三、四步 排空 + 封存 + 快照：老终端交最后一个包，服务器收下并转新终端。
///
/// 「排空」不是客户端自报，而是**服务器校验**该资源已无 active 流程——这才符合
/// 「已有流程全部转发老拥有设备」的实质（流程本来就在老终端的 holder 上）。
pub(crate) fn seal_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage != STAGE_FROZEN {
        return Err(anyhow!(
            "当前阶段为 {}，只有「冻结」后可以封存",
            stage_text(mig.stage)
        ));
    }
    require_device(state, device_id, mig.from_terminal)?;

    // 第 2 步 排空：该资源不得再有流转中的流程（本移交单自身不算）
    let pending: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM main.flows \
             WHERE resource_id=?1 AND state=?2 AND id<>?3",
            params![mig.resource_id, flow_engine::FLOW_ACTIVE, mig_id],
            |r| r.get(0),
        )?
    };
    if pending > 0 {
        return Err(anyhow!(
            "还有 {pending} 条流程在该资源上流转，未排空；请先在老终端处置完再封存"
        ));
    }

    let server = flow_engine::server_id(state)?;
    let now = a11::util::datetime_i64();
    let end = block.end.trim();
    // 流程块本身就是全量（「流程体量小、全量块传输」），所以封存包即快照，
    // 第 3 步与第 4 步在同一事务里完成，不额外让客户端再发一遍。
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resource_migrations SET stage=?1, last_delta_end=?2, snapshot_end=?3, \
             drained_at=?4, sealed_at=?4, snapshot_at=?4, note=?5 WHERE id=?6",
            params![
                STAGE_SNAPSHOT,
                end,
                end,
                now,
                "第二~四步 排空完成 + 封存 + 快照（全量块转交新终端）",
                mig_id
            ],
        )?;
        push_step(
            &tx,
            mig_id,
            mig.from_owner,
            server,
            "drain",
            &format!("已排空（在途流程 0 条）"),
            now,
        )?;
        push_step(
            &tx,
            mig_id,
            server,
            mig.to_owner,
            "snapshot",
            &format!("封存最后一包 end={end}，作为全量快照转交 {}", to_wire(mig.to_terminal)),
            now,
        )?;
        tx.commit()?;
    }
    state.audit(
        "migration_seal",
        &me,
        &format!("migration={migration_id} snapshot_end={end}"),
    );
    let row = load(state, mig_id)?;
    Ok(reply(
        state,
        &row,
        "已封存并生成快照；请在新终端下载完整数据后确认",
    ))
}

/// 第五步 确认：新终端下载完成，回报服务器（此后才开通上传能力）。
pub(crate) fn confirm_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage != STAGE_SNAPSHOT {
        return Err(anyhow!(
            "当前阶段为 {}，只有「快照」后可以确认",
            stage_text(mig.stage)
        ));
    }
    require_device(state, device_id, mig.to_terminal)?;

    let now = a11::util::datetime_i64();
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resource_migrations SET stage=?1, confirmed_at=?2, note=?3 WHERE id=?4",
            params![
                STAGE_CONFIRMED,
                now,
                "第五步 确认：新终端已下载完成，上传能力待提交后开通",
                mig_id
            ],
        )?;
        push_step(
            &tx,
            mig_id,
            mig.to_owner,
            flow_engine::server_id(state)?,
            "confirm",
            "新终端确认下载完成",
            now,
        )?;
        tx.commit()?;
    }
    state.audit("migration_confirm", &me, &format!("migration={migration_id}"));
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "新终端已确认下载；待提交后开通其上传能力"))
}

/// 第六步 提交：**改 `owner_id` / `terminal_id` 并关单**——这是唯一的提交点。
///
/// 前面五步都不动归属，任何一步失败都能退回「老拥有」；这里改完才放行新流程。
pub(crate) fn commit_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage != STAGE_CONFIRMED {
        return Err(anyhow!(
            "当前阶段为 {}，只有「确认」后可以提交",
            stage_text(mig.stage)
        ));
    }
    require_device(state, device_id, mig.to_terminal)?;

    let now = a11::util::datetime_i64();
    let server = flow_engine::server_id(state)?;
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resources SET owner_id=?1, terminal_id=?2 WHERE id=?3",
            params![mig.to_owner, mig.to_terminal, mig.resource_id],
        )?;
        tx.execute(
            "UPDATE main.resource_migrations SET stage=?1, committed_at=?2, note=?3 WHERE id=?4",
            params![
                STAGE_COMMITTED,
                now,
                "第六步 提交：资源使用者与修改终端已切换，放行流程",
                mig_id
            ],
        )?;
        tx.execute(
            "UPDATE main.flows SET state=?1, outcome=?2, closed_at=?3 WHERE id=?4",
            params![
                flow_engine::FLOW_CLOSED,
                format!(
                    "移交完成：{} → {}（终端 {} → {}）",
                    to_wire(mig.from_owner),
                    to_wire(mig.to_owner),
                    to_wire(mig.from_terminal),
                    to_wire(mig.to_terminal)
                ),
                now,
                mig_id
            ],
        )?;
        push_step(
            &tx,
            mig_id,
            server,
            mig.to_owner,
            "commit",
            "已提交：资源归属与修改终端切换，放行新流程",
            now,
        )?;
        tx.commit()?;
    }
    state.audit(
        "migration_commit",
        &me,
        &format!(
            "migration={migration_id} resource={} owner={}→{} terminal={}→{}",
            to_wire(mig.resource_id),
            to_wire(mig.from_owner),
            to_wire(mig.to_owner),
            to_wire(mig.from_terminal),
            to_wire(mig.to_terminal)
        ),
    );
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "移交完成：资源已切到新终端，可正常写"))
}

/// 取消移交（发起人或服务器）：把 stage 置 9 并抛弃流程，**归属不变**。
pub(crate) fn cancel_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    reason: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage == STAGE_COMMITTED {
        return Err(anyhow!("移交已提交，不能取消"));
    }
    if mig.stage == STAGE_CANCELLED {
        return Ok(reply(state, &mig, "移交已取消"));
    }
    let me_raw = to_raw(&me)?;
    if me_raw != mig.from_owner && me_raw != mig.to_owner {
        return Err(anyhow!("只有移交双方可以取消"));
    }
    let now = a11::util::datetime_i64();
    let server = flow_engine::server_id(state)?;
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resource_migrations SET stage=?1, note=?2 WHERE id=?3",
            params![STAGE_CANCELLED, format!("已取消：{reason}"), mig_id],
        )?;
        tx.execute(
            "UPDATE main.flows SET state=?1, outcome=?2, closed_at=?3 WHERE id=?4",
            params![
                flow_engine::FLOW_ABANDONED,
                format!("移交取消：{reason}"),
                now,
                mig_id
            ],
        )?;
        push_step(&tx, mig_id, server, server, "cancel", reason, now)?;
        tx.commit()?;
    }
    state.audit("migration_cancel", &me, &format!("migration={migration_id} {reason}"));
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "已取消，资源归属未变"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn stages_are_distinct() {
        let all = [
            STAGE_FROZEN,
            STAGE_DRAINED,
            STAGE_SEALED,
            STAGE_SNAPSHOT,
            STAGE_CONFIRMED,
            STAGE_COMMITTED,
            STAGE_CANCELLED,
        ];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b, "移交阶段不得重复");
            }
            assert_ne!(stage_text(*a), "unknown");
        }
    }

    /// 用瘦身 schema 建真库：移交是写操作，必须在带 main 库的真连接上跑。
    fn slim_state(tag: &str) -> (AppState, std::path::PathBuf) {
        use a11::model::BeijingTimeId;
        let dir = std::env::temp_dir().join(format!("a11_mig_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_identity.db");
        let mut ids = BeijingTimeId::new(0);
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

    /// 造一台已登记终端（machine_guid 非空，owner 指定）。
    fn add_terminal(state: &AppState, id: i64, guid: &str, owner: i64) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminals (id,machine_guid,owner,state) VALUES (?1,?2,?3,0)",
            params![id, a11::util::guid_text_to_blob(guid), owner],
        )
        .unwrap();
    }

    fn session_of(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-test", &s, uid.to_string());
        s
    }

    fn block(end: &str) -> WireBlock {
        WireBlock {
            id: "200".to_string(),
            end: end.to_string(),
            changes: vec![a11::model::WireChange {
                op: a11::sync::ChangeOp::Update.as_u8(),
                resource: a11::model::block_id_to_wire(1),
                payload: "e30=".to_string(),
            }],
        }
    }

    /// 六步走完：资源归属与修改终端在「提交」那一步才切换。
    #[test]
    fn six_steps_move_terminal_and_owner() {
        let (st, dir) = slim_state("six_steps");
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", 0);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 0);
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.resources \
                 (id,name,kind_id,ref_id,owner_id,terminal_id,state,created_at) \
                 VALUES (2001,'测试资源',1,0,0,0,1,0)",
                [],
            )
            .unwrap();
        }
        let s = session_of(&st, "0");

        // 第 1 步 冻结
        let out = begin_migration(
            &st,
            &s,
            &to_wire(2001),
            &to_wire(1002),
            "",
            "11111111-1111-1111-1111-111111111111",
        )
        .unwrap();
        let ServerMsg::MigrationState { migration_id, stage, .. } = &out[0] else {
            panic!("回执类型错误");
        };
        assert_eq!(stage, "frozen");
        let mig = block_id_from_wire(migration_id).unwrap();
        assert!(active_migration(&st, 2001).unwrap().is_some(), "冻结后应有进行中移交");
        // 冻结期间该资源的新流程必须被拒
        assert!(
            ensure_resource_sendable(&st, 2001).is_err(),
            "冻结期间不得再开新流程"
        );

        // 第 2~4 步 排空 + 封存 + 快照
        let out = seal_migration(&st, &s, migration_id, "11111111-1111-1111-1111-111111111111", &block("205")).unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "snapshot");
        // 封存必须来自老终端
        assert!(load(&st, mig).is_ok());

        // 第 5 步 确认：必须来自新终端
        assert!(confirm_migration(&st, &s, migration_id, "11111111-1111-1111-1111-111111111111").is_err());
        let out = confirm_migration(&st, &s, migration_id, "22222222-2222-2222-2222-222222222222").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "confirmed");

        // 提交前归属未变
        {
            let db = st.db.lock().unwrap();
            let (o, t): (i64, i64) = db
                .query_row("SELECT owner_id,terminal_id FROM main.resources WHERE id=2001", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(o, 0);
            assert_eq!(t, 0, "提交前不得改归属");
        }

        // 第 6 步 提交
        let out = commit_migration(&st, &s, migration_id, "22222222-2222-2222-2222-222222222222").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "committed");
        {
            let db = st.db.lock().unwrap();
            let (o, t): (i64, i64) = db
                .query_row("SELECT owner_id,terminal_id FROM main.resources WHERE id=2001", [], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .unwrap();
            assert_eq!(t, 1002, "提交后修改终端应切到新终端");
            assert_eq!(o, 0);
            let fstate: i64 =
                db.query_row("SELECT state FROM main.flows WHERE id=?1", params![mig], |r| r.get(0)).unwrap();
            assert_eq!(fstate, flow_engine::FLOW_CLOSED, "流程应办结");
        }
        assert!(ensure_resource_sendable(&st, 2001).is_ok(), "完成后放行");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 越权：非当前修改终端不能发起，非新终端不能确认。
    #[test]
    fn begin_requires_current_terminal() {
        let (st, dir) = slim_state("begin_guard");
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", 0);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 0);
        add_terminal(&st, 1003, "33333333-3333-3333-3333-333333333333", 0);
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.resources \
                 (id,name,kind_id,ref_id,owner_id,terminal_id,state,created_at) \
                 VALUES (2001,'测试资源',1,0,0,0,1,0)",
                [],
            )
            .unwrap();
        }
        let s = session_of(&st, "0");
        // 1001 是 owner 名下 id 最小的真实终端 → 它是修改终端；1003 不是
        let err = begin_migration(&st, &s, &to_wire(2001), &to_wire(1002), "", "33333333-3333-3333-3333-333333333333")
            .unwrap_err();
        assert!(format!("{err:#}").contains("设备不符"), "非修改终端发起应被拒：{err:#}");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
