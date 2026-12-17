//! 资源移交：**双边六步**，用户 2026-12-07 定调。
//!
//! # 为什么是双边
//!
//! 移交不是一方的事：盘古（或资源拥有者）**选中一个接收人**，把棒交给对方；
//! 对方**确认接收**，转移条件才成立。选中即 move，对方受理前资源一点不动。
//! 拒收 = 单子作废、老拥有者继续持有；超时不受理同理。
//!
//! # 六步与双边的关系
//!
//! | 步 | 名称 | 谁做 | 落点 |
//! |---|---|---|---|
//! | 0 | 提出 | 盘古 / 拥有者 | 棒交给接收人，资源不动、不冻结 |
//! | 1 | 受理→冻结 | 接收人 | 转移条件成立，停止答复该资源新流程与写 |
//! | 2 | 排空 | 服务器校验 | 该资源无 active 流程 |
//! | 3 | 封存 | 老终端 | 交最后一条增量（流程体量小，本身就是全量） |
//! | 4 | 快照 | 服务器 | 收下封存包作为快照，转交新终端 |
//! | 5 | 确认 | 新终端 | 报告已收到的链尾，必须达到快照终点才算收全 |
//! | 6 | 提交 | 服务器 | 改 `owner_id` / `terminal_id`，关单放行 |
//!
//! # 原子与封存
//!
//! 第 1~5 步不动归属，任何一步失败都能退回「老拥有」；冻结期内该资源的**写**
//! 一律被拒（离线端可本地编辑，但服务器不接收）。提交时老拥有者与老终端记入
//! `sealed_owner / sealed_terminal / sealed_until`，数据一行不删，老拥有者留
//! 只读；保留期内若新拥有者已无可用终端，服务器可判定**复活**回老拥有者。
//!
//! # 流程载体
//!
//! 移交单本身就是一条流程（`IdKind::Flow` = 0x0011，type = `resource_migration`），
//! 提出来时 `holder` = 接收人（move 语义），受理后交给服务器执行余下各步。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{block_id_from_wire, ServerMsg, Delta};
use a11::util::{datetime_text, to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec};
use crate::state::{AppState, Session};

/// 移交单类型编码（`resource_types.code`，不占 IdKind——业务差异用类型记录表达）。
pub(crate) const TYPE_RESOURCE_MIGRATION: &str = "resource_migration";
/// 复活流程类型（服务器判定的处置记录，时间轴可查）。
pub(crate) const TYPE_RESOURCE_REVIVE: &str = "resource_revive";

// 阶段（与库里整数一一对应；改值须同步前端语义）
pub(crate) const STAGE_PROPOSED: i64 = 0; // 待接收人受理
pub(crate) const STAGE_FROZEN: i64 = 1;
pub(crate) const STAGE_DRAINED: i64 = 2;
pub(crate) const STAGE_SEALED: i64 = 3;
pub(crate) const STAGE_SNAPSHOT: i64 = 4;
pub(crate) const STAGE_CONFIRMED: i64 = 5;
pub(crate) const STAGE_COMMITTED: i64 = 6;
pub(crate) const STAGE_REJECTED: i64 = 7;
pub(crate) const STAGE_EXPIRED: i64 = 8;
pub(crate) const STAGE_CANCELLED: i64 = 9;
pub(crate) const STAGE_REVIVED: i64 = 10;

/// 提交后老拥有者的保留期（天）：期内可由服务器判定复活。
pub(crate) const SEAL_RETAIN_DAYS: i64 = 30;
/// 复活判定阈值（天）：新拥有者的已确认终端超过这么久无 hello，视为失联。
pub(crate) const REVIVE_OFFLINE_DAYS: i64 = 7;

const DAY_MS: i64 = 86_400_000;

/// 阶段文本（线上语义，前端直接展示）。
pub(crate) fn stage_text(v: i64) -> &'static str {
    match v {
        STAGE_PROPOSED => "proposed",
        STAGE_FROZEN => "frozen",
        STAGE_DRAINED => "drained",
        STAGE_SEALED => "sealed",
        STAGE_SNAPSHOT => "snapshot",
        STAGE_CONFIRMED => "confirmed",
        STAGE_COMMITTED => "committed",
        STAGE_REJECTED => "rejected",
        STAGE_EXPIRED => "expired",
        STAGE_CANCELLED => "cancelled",
        STAGE_REVIVED => "revived",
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
    snapshot_end: String,
    sealed_owner: i64,
    sealed_terminal: i64,
    sealed_until: i64,
}

fn load(state: &AppState, migration_id: i64) -> Result<MigrationRow> {
    let db = state.db.lock().unwrap();
    db.query_row(
        "SELECT id, resource_id, from_owner, to_owner, from_terminal, to_terminal, stage, \
                snapshot_end, sealed_owner, sealed_terminal, sealed_until \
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
                snapshot_end: r.get(7)?,
                sealed_owner: r.get(8)?,
                sealed_terminal: r.get(9)?,
                sealed_until: r.get(10)?,
            })
        },
    )
    .optional()?
    .ok_or_else(|| anyhow!("移交单不存在：{migration_id}"))
}

/// 该资源是否有进行中的移交（未提交、未被拒、未取消、未复活）。
pub(crate) fn active_migration(state: &AppState, resource_id: i64) -> Result<Option<i64>> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT id FROM main.resource_migrations \
             WHERE resource_id=?1 AND stage<?2 LIMIT 1",
            params![resource_id, STAGE_COMMITTED],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// 该资源是否处于**冻结**（受理后、提交前）：此间写与新流程一律拒绝。
///
/// 第 0 步「提出」不算冻结——接收人还没答应，资源照常可用。
pub(crate) fn freezing_migration(state: &AppState, resource_id: i64) -> Result<Option<i64>> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT id FROM main.resource_migrations \
             WHERE resource_id=?1 AND stage BETWEEN ?2 AND ?3 LIMIT 1",
            params![resource_id, STAGE_FROZEN, STAGE_CONFIRMED],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// 冻结检查：资源在移交中时拒绝新流程（受理后的实质）。
///
/// **必须在持库锁之前调用**——本函数自己要拿锁，嵌进已有的锁临界区会死锁。
pub(crate) fn ensure_resource_sendable(state: &AppState, resource_id: i64) -> Result<()> {
    if resource_id == 0 {
        return Ok(());
    }
    if freezing_migration(state, resource_id)?.is_some() {
        return Err(anyhow!(
            "该资源正在移交中（已受理、未提交），修改与新流程都已冻结；请等移交完成"
        ));
    }
    Ok(())
}

fn raw_id(wire: &str, what: &str) -> Result<i64> {
    block_id_from_wire(wire.trim()).ok_or_else(|| anyhow!("{what} 非法：{wire}"))
}

/// 解析设备并要求它等于期望终端（各步「谁有权做这一步」的唯一依据）。
fn require_device(state: &AppState, device_id: &str, want: i64) -> Result<i64> {
    let (tid, _owner, _bits) = {
        let db = state.db.lock().unwrap();
        crate::api_sync::recognized_device(&db, device_id)?
    };
    if want != 0 && tid != want {
        return Err(anyhow!(
            "设备不符：该步骤应由终端 {} 执行，当前设备为 {}",
            to_wire(want),
            to_wire(tid)
        ));
    }
    Ok(tid)
}

/// 该资源当前的修改终端：显式绑定优先，否则拥有者名下首个真实终端。
fn current_terminal(state: &AppState, resource_id: i64, owner: i64, explicit: i64) -> Result<i64> {
    let _ = resource_id;
    if explicit != 0 {
        return Ok(explicit);
    }
    let found = {
        let db = state.db.lock().unwrap();
        crate::api_sync::owner_primary_terminal(&db, owner)?
    };
    found.ok_or_else(|| anyhow!("该资源尚未绑定修改终端，无法移交"))
}

/// 目标必须是真实用户（0/1 是占位符），且至少有一台**已确认**的终端能接收。
fn require_receiver(state: &AppState, to_owner: i64, want_terminal: i64) -> Result<()> {
    if to_owner == a11::db::PANGU_ID || to_owner == a11::db::ASSET_ANON_ID {
        return Err(anyhow!("1 号与 PANGU（11 号）是系统占位账号，不能作为资源接收人"));
    }
    let db = state.db.lock().unwrap();
    let exists: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![to_owner],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Err(anyhow!("接收人不存在：{}", to_wire(to_owner)));
    }
    let confirmed: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.terminals \
         WHERE owner=?1 AND length(machine_guid)>0 AND (state & 1)=0",
        params![to_owner],
        |r| r.get(0),
    )?;
    if confirmed == 0 {
        return Err(anyhow!(
            "{} 还没有经 IT 确认的终端，无法接收资源；请先完成设备准入",
            to_wire(to_owner)
        ));
    }
    if want_terminal != 0 {
        let ok: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.terminals \
             WHERE id=?1 AND owner=?2 AND length(machine_guid)>0 AND (state & 1)=0",
            params![want_terminal, to_owner],
            |r| r.get(0),
        )?;
        if ok == 0 {
            return Err(anyhow!(
                "接收终端 {} 未确认或不属于 {}",
                to_wire(want_terminal),
                to_wire(to_owner)
            ));
        }
    }
    Ok(())
}

/// 资源所属广义资源的锚点 i64（去 scope 后统一用它分区读者名单）。
///
/// 按资源类型 code 映射：`res_hr`→HR、`res_it`→IT、`res_identity`→调度、`res_info`→信息。
/// 无对应锚点时返回 None（普通业务资源不挂读者名单）。
fn anchor_of_resource(state: &AppState, resource_id: i64) -> Option<i64> {
    use crate::api_resource::{RES_HR, RES_INFO, RES_IT, RES_SCHEDULE};
    let db = state.db.lock().unwrap();
    let code: Option<String> = db
        .query_row(
            "SELECT t.code FROM main.resources r JOIN main.resource_types t ON t.id=r.kind_id \
             WHERE r.id=?1",
            params![resource_id],
            |r| r.get::<_, String>(0),
        )
        .ok();
    let code = code?;
    match code.as_str() {
        "res_hr" => Some(RES_HR),
        "res_it" => Some(RES_IT),
        "res_identity" => Some(RES_SCHEDULE),
        "res_info" => Some(RES_INFO),
        _ => None,
    }
}

/// 锚点的展示名（移交回执与审计用）。
fn anchor_label(anchor: i64) -> &'static str {
    use crate::api_resource::{RES_HR, RES_INFO, RES_IT, RES_SCHEDULE};
    match anchor {
        RES_HR => "人事资源",
        RES_IT => "IT资源",
        RES_SCHEDULE => "身份库",
        RES_INFO => "信息中心",
        _ => "资源",
    }
}

fn reply(state: &AppState, mig: &MigrationRow, detail: &str) -> Vec<ServerMsg> {
    let _ = state;
    // 已提交的单子把「封存谁、封存在哪台、保留到什么时候」一并带回，前端可直显。
    // 保留期按**系统时区**（北京时间）格式化后下发：库内是内部 i64 毫秒，
    // 直接给前端会被当成 Unix 毫秒（显示成 1970 年），所以统一在服务端转成
    // `YYYY-MM-DD HH:MM:SS`——时间口径只由 `a11::system` 一处决定。
    let detail = if mig.sealed_until != 0 {
        format!(
            "{detail}（封存：{} / 终端 {}，保留至 {}）",
            to_wire(mig.sealed_owner),
            to_wire(mig.sealed_terminal),
            datetime_text(mig.sealed_until)
        )
    } else {
        detail.to_string()
    };
    vec![ServerMsg::MigrationState {
        migration_id: to_wire(mig.id),
        resource_id: to_wire(mig.resource_id),
        stage: stage_text(mig.stage).to_string(),
        from_owner: to_wire(mig.from_owner),
        to_owner: to_wire(mig.to_owner),
        from_terminal: to_wire(mig.from_terminal),
        to_terminal: to_wire(mig.to_terminal),
        sealed_until: datetime_text(mig.sealed_until),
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

/// 读者名单：own 由 `resources.owner_id` 表达（调用方已更新，不再写读者表）；
/// 老拥有者转封存只读（不销毁）。`anchor` 为广义资源锚点 i64，作分区键。
fn sync_readers(
    tx: &rusqlite::Transaction<'_>,
    anchor: i64,
    old_owner: i64,
    new_owner: i64,
) -> Result<()> {
    if old_owner == new_owner {
        return Ok(());
    }
    // 新 owner 若原本是封存只读行，升级为拥有者时先清掉 read 行（避免双身份）。
    tx.execute(
        "DELETE FROM main.block_readers WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
        params![anchor, new_owner, crate::api_resource::ROLE_READ],
    )?;
    // 老拥有者封存只读：资料还在，能读不能改。
    tx.execute(
        "INSERT OR REPLACE INTO main.block_readers (resource_id,principal_id,role) \
         VALUES (?1,?2,?3)",
        params![anchor, old_owner, crate::api_resource::ROLE_READ],
    )?;
    Ok(())
}

/// 交给服务器：自持库（身份库 / 信息中心）只有一处、就在**运行本服务端的那台机器**
/// 上（服务器可多台，但库跟随其宿主，登录哪台就是哪台的 `Server:id`）。服务器不是人、
/// 没有「确认接收」的动作，按用户定调「自己申请自己批」优化：提出即受理、即提交。
///
/// 六步时间轴照样留痕，但第 2~5 步为空——自持库数据本来就在这台机器上，没有增量
/// 要排空、没有包要封存或快照。老拥有者（0 号）转只读并留封存档，保留期内仍可按
/// 复活授权退回。HR / IT 源库不选人，必须走双边确认。
fn propose_to_server(
    state: &AppState,
    session: &Arc<Session>,
    res_raw: i64,
    anchor: Option<i64>,
    note: &str,
) -> Result<Vec<ServerMsg>> {
    use crate::api_resource::{RES_INFO, RES_SCHEDULE};
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let anchor = anchor.ok_or_else(|| anyhow!("资源未登记类型，无法移交"))?;
    // 只有自持库（身份库 / 信息中心）能交给服务器；HR / IT 源库必须选具体接收人。
    if anchor != RES_SCHEDULE && anchor != RES_INFO {
        return Err(anyhow!(
            "只有身份库与信息中心交给服务器；人事与 IT 源库必须选具体接收人（双边确认）"
        ));
    }
    let label = anchor_label(anchor);
    let (from_owner, from_term) = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT owner_id, terminal_id FROM main.resources WHERE id=?1",
            params![res_raw],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("{label}资源不存在，请先用盘古开天"))?
    };
    if me_raw != from_owner
        && ((from_owner >> 48) & 0x3FFF) as u16 != a11::model::IdKind::Server.to_u16()
    {
        return Err(anyhow!(
            "只有{label}当前拥有者可以移交给服务器（owner={}，login={me}）",
            to_wire(from_owner)
        ));
    }
    let server = flow_engine::server_id(state)?;
    if from_owner == server
        || ((from_owner >> 48) & 0x3FFF) as u16 == a11::model::IdKind::Server.to_u16()
    {
        return Err(anyhow!("{label}已由服务器持有，无需重复移交"));
    }
    if let Some(prev) = active_migration(state, res_raw)? {
        return Err(anyhow!(
            "{label}已有进行中的移交（{}），请先完成或取消",
            to_wire(prev)
        ));
    }

    let payload = serde_json::json!({
        "resource": to_wire(res_raw),
        "from_owner": to_wire(from_owner),
        "to_owner": to_wire(server),
        "auto": "server_self",
    })
    .to_string();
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
            action: "propose".to_string(),
            note: if note.trim().is_empty() {
                format!(
                    "{label}交给服务器 {}（自持库，服务器自动受理）",
                    to_wire(server)
                )
            } else {
                format!("{label}交给服务器 {}（{note}）", to_wire(server))
            },
        },
    )?;

    crate::api_resource::ensure_tables(state)?;
    let now = a11::util::datetime_i64();
    let sealed_until = now + SEAL_RETAIN_DAYS * DAY_MS;
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO main.resource_migrations \
             (id,resource_id,from_owner,to_owner,from_terminal,to_terminal,stage, \
              proposed_at,accepted_at,frozen_at,committed_at, \
              sealed_owner,sealed_terminal,sealed_until,note,created_at) \
             VALUES (?1,?2,?3,?4,?5,0,?6,?7,?7,?7,?7,?3,?5,?8,?9,?7)",
            params![
                flow_id,
                res_raw,
                from_owner,
                server,
                from_term,
                STAGE_COMMITTED,
                now,
                sealed_until,
                "服务器自持：提出即受理即提交（无增量搬运，六步时间轴留痕）"
            ],
        )?;
        tx.execute(
            "UPDATE main.resources SET owner_id=?1, terminal_id=0 WHERE id=?2",
            params![server, res_raw],
        )?;
        // 老拥有者转只读封存；身份库「读权限全体」——其余账号一律补 read 行。
        // 信息中心按包级授权收敛，不继承身份库的全体可读。
        sync_readers(&tx, anchor, from_owner, server)?;
        if anchor == crate::api_resource::RES_SCHEDULE {
            tx.execute(
                "INSERT OR IGNORE INTO main.block_readers (resource_id,principal_id,role) \
                 SELECT ?1,id,?2 FROM main.users WHERE id<>?3",
                params![anchor, crate::api_resource::ROLE_READ, server],
            )?;
        }
        tx.execute(
            "UPDATE main.flows SET state=?1, outcome=?2, closed_at=?3 WHERE id=?4",
            params![
                flow_engine::FLOW_CLOSED,
                format!(
                    "{label}移交完成：{} → 服务器 {}（自持，无搬运）",
                    to_wire(from_owner),
                    to_wire(server)
                ),
                now,
                flow_id
            ],
        )?;
        push_step(
            &tx,
            flow_id,
            from_owner,
            server,
            "propose",
            "提出移交给服务器（服务器自持，自动受理）",
            now,
        )?;
        push_step(
            &tx,
            flow_id,
            server,
            server,
            "commit",
            "已提交：自持库归属服务器，老拥有者转只读封存",
            now,
        )?;
        tx.commit()?;
    }
    state.audit(
        "migration_to_server",
        &me,
        &format!(
            "migration={} resource={} owner={}→{}",
            to_wire(flow_id),
            to_wire(res_raw),
            to_wire(from_owner),
            to_wire(server)
        ),
    );
    let row = load(state, flow_id)?;
    Ok(reply(
        state,
        &row,
        &format!("{label}已交给服务器：归属即服务端（Server:id），老拥有者保留封存只读"),
    ))
}

/// 第 0 步 提出：盘古选中接收人，棒交给对方，**资源不动、不冻结**。
///
/// 发起人必须是资源拥有者本人；两条通道——盘古（11 号 + 无设备会话，本地起源工具）
/// 或拥有者的修改终端（换机/换人不经盘古）。
pub(crate) fn propose_migration(
    state: &AppState,
    session: &Arc<Session>,
    resource_id: &str,
    to_owner: &str,
    to_terminal: &str,
    device_id: &str,
    note: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let res_raw = raw_id(resource_id, "资源 id")?;
    // 目标为空 = 交给「保存这份库的服务器」（`Server:id`）。服务器不是人、不能
    // 点确认，按「自己申请自己批」优化成一次办完（见 propose_to_server）。
    if to_owner.trim().is_empty() {
        let anchor = anchor_of_resource(state, res_raw);
        return propose_to_server(state, session, res_raw, anchor, note);
    }
    let target = raw_id(to_owner, "接收人工号")?;
    let want_term = if to_terminal.trim().is_empty() {
        0
    } else {
        raw_id(to_terminal, "接收终端 id")?
    };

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

    if me_raw != from_owner {
        return Err(anyhow!(
            "只有资源拥有者本人可以提出移交（owner={}，login={me}）",
            to_wire(from_owner)
        ));
    }
    // 盘古通道不做设备准入；客户端发起则必须来自该资源的修改终端。
    let pangu = me_raw == a11::db::PANGU_ID && session.current_device().is_none();
    // PANGU（11 号）本人没有真实终端（盘古/服务器本机）：from_terminal = 0，封存也走盘古通道。
    let from_term = match current_terminal(state, res_raw, from_owner, explicit) {
        Ok(t) => t,
        Err(_) if pangu => 0,
        Err(e) => return Err(e),
    };
    if !pangu {
        if device_id.trim().is_empty() {
            return Err(anyhow!("请先完成资源绑定，在修改终端上发起移交"));
        }
        require_device(state, device_id, from_term)?;
    }

    require_receiver(state, target, want_term)?;
    if target == from_owner {
        return Err(anyhow!("接收人就是当前拥有者，无需移交"));
    }
    if want_term != 0 && want_term == from_term {
        return Err(anyhow!("接收终端就是当前修改终端，无需移交"));
    }
    if let Some(prev) = active_migration(state, res_raw)? {
        return Err(anyhow!(
            "该资源已有进行中的移交（{}），请先完成、拒收或取消",
            to_wire(prev)
        ));
    }

    let payload = serde_json::json!({
        "resource": to_wire(res_raw),
        "from_terminal": to_wire(from_term),
        "to_owner": to_wire(target),
        "to_terminal": to_wire(want_term),
    })
    .to_string();
    // 棒交给接收人：对方不受理，资源就一直不动。
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_RESOURCE_MIGRATION.to_string(),
            type_name: "资源移交".to_string(),
            initiator: me_raw,
            holder: target,
            resource_id: res_raw,
            correlation_id: res_raw,
            payload,
            action: "propose".to_string(),
            note: if note.trim().is_empty() {
                format!(
                    "提出移交：{} 选中 {} 接收（等对方受理）",
                    to_wire(from_owner),
                    to_wire(target)
                )
            } else {
                format!(
                    "提出移交：{} 选中 {} 接收（{note}）",
                    to_wire(from_owner),
                    to_wire(target)
                )
            },
        },
    )?;

    let now = a11::util::datetime_i64();
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.resource_migrations \
             (id,resource_id,from_owner,to_owner,from_terminal,to_terminal,stage, \
              proposed_at,created_at,note) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8,?9)",
            params![
                flow_id,
                res_raw,
                from_owner,
                target,
                from_term,
                want_term,
                STAGE_PROPOSED,
                now,
                "第 0 步 提出：已把棒交给接收人，等其确认接收"
            ],
        )?;
    }
    state.audit(
        "migration_propose",
        &me,
        &format!(
            "migration={} resource={resource_id} owner={} → {}",
            to_wire(flow_id),
            to_wire(from_owner),
            to_wire(target)
        ),
    );
    let row = load(state, flow_id)?;
    Ok(reply(
        state,
        &row,
        "已提出移交给接收人；对方确认接收前资源不受影响",
    ))
}

/// 第 1 步 受理：接收人确认接收，转移条件成立 → 冻结开始，棒交给服务器。
pub(crate) fn accept_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage != STAGE_PROPOSED {
        return Err(anyhow!(
            "当前阶段为 {}，只有「待接收」可以受理",
            stage_text(mig.stage)
        ));
    }
    if me_raw != mig.to_owner {
        return Err(anyhow!(
            "只有接收人本人可以确认接收（接收人={}，login={me}）",
            to_wire(mig.to_owner)
        ));
    }
    // 受理必须发生在其**已确认**的终端上：这台机器从此就是资源的修改终端。
    let (tid, dev_owner, _bits) = {
        let db = state.db.lock().unwrap();
        crate::api_sync::recognized_device(&db, device_id)?
    };
    if dev_owner != mig.to_owner {
        return Err(anyhow!(
            "这台设备的拥有人不是接收人（device owner={}）",
            to_wire(dev_owner)
        ));
    }
    if mig.to_terminal != 0 {
        require_device(state, device_id, mig.to_terminal)?;
    }
    let to_term = if mig.to_terminal == 0 { tid } else { mig.to_terminal };

    let now = a11::util::datetime_i64();
    // 棒从接收人交给服务器：此后由服务器按阶段推进。
    flow_engine::move_flow(
        state,
        mig_id,
        mig.to_owner,
        flow_engine::server_id(state)?,
        "accept",
        &format!(
            "接收人确认接收，转移条件成立；冻结开始（终端 {}）",
            to_wire(to_term)
        ),
    )?;
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE main.resource_migrations \
             SET stage=?1, to_terminal=?2, accepted_at=?3, frozen_at=?3, note=?4 WHERE id=?5",
            params![
                STAGE_FROZEN,
                to_term,
                now,
                "第 1 步 受理：接收人确认，冻结开始（写与新流程暂停）",
                mig_id
            ],
        )?;
    }
    state.audit(
        "migration_accept",
        &me,
        &format!("migration={migration_id} terminal={}", to_wire(to_term)),
    );
    let row = load(state, mig_id)?;
    Ok(reply(
        state,
        &row,
        "已受理：资源冻结，待老终端处置完在途流程后封存",
    ))
}

/// 拒收：资源一点不动，老拥有者继续持有。
pub(crate) fn reject_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    reason: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let mig_id = raw_id(migration_id, "移交单 id")?;
    let mig = load(state, mig_id)?;
    if mig.stage != STAGE_PROPOSED {
        return Err(anyhow!(
            "当前阶段为 {}，只有「待接收」可以拒收（已受理请用取消）",
            stage_text(mig.stage)
        ));
    }
    if me_raw != mig.to_owner {
        return Err(anyhow!("只有接收人本人可以拒收"));
    }
    let why = if reason.trim().is_empty() {
        "接收人拒收".to_string()
    } else {
        format!("接收人拒收：{reason}")
    };
    let now = a11::util::datetime_i64();
    flow_engine::abandon_flow(state, mig_id, me_raw, &why)?;
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE main.resource_migrations SET stage=?1, rejected_at=?2, note=?3 WHERE id=?4",
            params![STAGE_REJECTED, now, &why, mig_id],
        )?;
        db.execute(
            "UPDATE main.flows SET outcome=?1, closed_at=?2 WHERE id=?3",
            params![&why, now, mig_id],
        )?;
    }
    state.audit(
        "migration_reject",
        &me,
        &format!("migration={migration_id} {reason}"),
    );
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "已拒收：资源归属未变，老拥有者继续持有"))
}

/// 第 2~4 步 排空 + 封存 + 快照：老终端交最后一个包，服务器收下并转新终端。
///
/// 「排空」不是客户端自报，而是**服务器校验**该资源已无 active 流程。
pub(crate) fn seal_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
    block: &Delta,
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
    // 封存的判权是「老终端」，但**盘古工具不保存终端信息**（用户 2026-12-07 定调）：
    // PANGU 从盘古通道登录、没有设备身份时一律按起源通道放行，不要求
    // `from_terminal` 命中某台设备——终端信息只作记录，不作必要条件。
    // 反过来，非盘古通道且单据没记老终端时不能瞎封存，必须补终端再走。
    let pangu = session.current_device().is_none() && to_raw(&me)? == a11::db::PANGU_ID;
    if pangu {
        crate::api_dispatch::require_pangu_channel(state, session)?;
    } else if mig.from_terminal == 0 {
        return Err(anyhow!(
            "该移交单未记录老终端，只能由盘古通道封存；请让老拥有者在其修改终端上封存"
        ));
    } else {
        require_device(state, device_id, mig.from_terminal)?;
    }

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
    // 链尾按裸时间的十进制串存（与 confirm 时 cursor 的十进制比对同口径）。
    let end = block.next_id.time_bits().to_string();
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
                "第二~四步 排空完成 + 封存 + 快照（全量包转交新终端）",
                mig_id
            ],
        )?;
        push_step(
            &tx,
            mig_id,
            mig.from_owner,
            server,
            "drain",
            "已排空（在途流程 0 条）",
            now,
        )?;
        push_step(
            &tx,
            mig_id,
            server,
            mig.to_owner,
            "snapshot",
            &format!(
                "封存最后一包 end={end}，作为全量快照转交 {}",
                to_wire(mig.to_terminal)
            ),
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
        "已封存并生成快照；请新终端拉到快照终点后确认",
    ))
}

/// 第 5 步 确认：新终端报告已收到的链尾，**达到快照终点才算收全**。
pub(crate) fn confirm_migration(
    state: &AppState,
    session: &Arc<Session>,
    migration_id: &str,
    device_id: &str,
    cursor: &str,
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

    let got: i64 = cursor.trim().parse().unwrap_or(0);
    if got == 0 {
        return Err(anyhow!(
            "请先拉到数据再确认：未报告已收到的链尾（快照终点 {}）",
            mig.snapshot_end
        ));
    }
    let want: i64 = mig.snapshot_end.trim().parse().unwrap_or(0);
    if got < want {
        return Err(anyhow!(
            "未收全：已达 {}，快照终点 {}；请继续拉取后再确认",
            got,
            want
        ));
    }

    let now = a11::util::datetime_i64();
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resource_migrations SET stage=?1, confirmed_at=?2, note=?3 WHERE id=?4",
            params![
                STAGE_CONFIRMED,
                now,
                format!("第五步 确认：新终端已收到 {got}/{want}，可提交"),
                mig_id
            ],
        )?;
        push_step(
            &tx,
            mig_id,
            mig.to_owner,
            flow_engine::server_id(state)?,
            "confirm",
            &format!("新终端确认收全（{got}/{want}）"),
            now,
        )?;
        tx.commit()?;
    }
    state.audit(
        "migration_confirm",
        &me,
        &format!("migration={migration_id} cursor={got}"),
    );
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "新终端已确认收全；可提交"))
}

/// 第 6 步 提交：**改 `owner_id` / `terminal_id` 并关单**——唯一的提交点。
///
/// 老拥有者与老终端记入封存档（数据不删），并转只读；保留期内由服务器判定复活。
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

    let anchor = anchor_of_resource(state, mig.resource_id)
        .ok_or_else(|| anyhow!("资源未登记类型，无法同步读者名单"))?;
    crate::api_resource::ensure_tables(state)?;
    let now = a11::util::datetime_i64();
    let server = flow_engine::server_id(state)?;
    let sealed_until = now + SEAL_RETAIN_DAYS * DAY_MS;
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resources SET owner_id=?1, terminal_id=?2 WHERE id=?3",
            params![mig.to_owner, mig.to_terminal, mig.resource_id],
        )?;
        tx.execute(
            "UPDATE main.resource_migrations \
             SET stage=?1, committed_at=?2, sealed_owner=?3, sealed_terminal=?4, \
                 sealed_until=?5, note=?6 WHERE id=?7",
            params![
                STAGE_COMMITTED,
                now,
                mig.from_owner,
                mig.from_terminal,
                sealed_until,
                "第六步 提交：归属与修改终端已切换，老拥有者封存只读",
                mig_id
            ],
        )?;
        sync_readers(&tx, anchor, mig.from_owner, mig.to_owner)?;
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
            "已提交：归属与修改终端切换，老拥有者封存只读",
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
    Ok(reply(
        state,
        &row,
        "移交完成：资源已切到新终端，老拥有者保留封存只读",
    ))
}

/// 取消移交（提出人、接收人或服务器）：归属不变，回到移交前状态。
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
        return Err(anyhow!("移交已提交，不能取消；如需退回请走复活授权"));
    }
    if matches!(mig.stage, STAGE_CANCELLED | STAGE_REJECTED | STAGE_REVIVED) {
        return Ok(reply(state, &mig, "移交已结束"));
    }
    let me_raw = to_raw(&me)?;
    let server = flow_engine::server_id(state)?;
    if me_raw != mig.from_owner && me_raw != mig.to_owner && me_raw != server {
        return Err(anyhow!("只有移交双方或服务器可以取消"));
    }
    let now = a11::util::datetime_i64();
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
    state.audit(
        "migration_cancel",
        &me,
        &format!("migration={migration_id} {reason}"),
    );
    let row = load(state, mig_id)?;
    Ok(reply(state, &row, "已取消，资源归属未变"))
}

/// 复活授权：把封存中的资源还给老拥有者（**服务器判定**，盘古通道申请）。
///
/// 通过条件（全部满足）：① 最近一次移交已提交；② 仍在保留期 `sealed_until` 内；
/// ③ 当前拥有者名下已无可用终端（已确认终端超过 `REVIVE_OFFLINE_DAYS` 天无 hello，
/// 或根本没有已确认终端）。判定不通过一律拒绝，不做「谁申请就还给谁」。
pub(crate) fn revive_migration(
    state: &AppState,
    session: &Arc<Session>,
    resource_id: &str,
    reason: &str,
) -> Result<Vec<ServerMsg>> {
    crate::api_dispatch::require_pangu_channel(state, session)?;
    let res_raw = raw_id(resource_id, "资源 id")?;
    let (cur_owner, old_owner, old_term, old_id, until): (i64, i64, i64, i64, i64) = {
        let db = state.db.lock().unwrap();
        let owner: i64 = db
            .query_row(
                "SELECT owner_id FROM main.resources WHERE id=?1",
                params![res_raw],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("资源不存在：{resource_id}"))?;
        let m = db
            .query_row(
                "SELECT id, sealed_owner, sealed_terminal, sealed_until \
                 FROM main.resource_migrations \
                 WHERE resource_id=?1 AND stage=?2 ORDER BY committed_at DESC LIMIT 1",
                params![res_raw, STAGE_COMMITTED],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?
            .ok_or_else(|| anyhow!("该资源没有可复活的封存记录"))?;
        (owner, m.1, m.2, m.0, m.3)
    };

    let now = a11::util::datetime_i64();
    if until == 0 || until < now {
        return Err(anyhow!(
            "封存保留期已过（{}），不再受理复活授权",
            if until == 0 {
                "无".to_string()
            } else {
                until.to_string()
            }
        ));
    }
    if old_owner == cur_owner {
        return Err(anyhow!("资源已在老拥有者名下，无需复活"));
    }
    // 判定：当前拥有者是否还有可用终端（最近 hello 在阈值内）。
    let alive: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM main.terminals \
             WHERE owner=?1 AND length(machine_guid)>0 AND (state & 1)=0 \
               AND last_hello >= ?2",
            params![cur_owner, now - REVIVE_OFFLINE_DAYS * DAY_MS],
            |r| r.get(0),
        )?
    };
    if alive > 0 {
        return Err(anyhow!(
            "当前拥有者仍有 {alive} 台在线终端，不满足复活条件（须连续 {} 天无在线）",
            REVIVE_OFFLINE_DAYS
        ));
    }

    let anchor = anchor_of_resource(state, res_raw)
        .ok_or_else(|| anyhow!("资源未登记类型，无法同步读者名单"))?;
    crate::api_resource::ensure_tables(state)?;
    let server = flow_engine::server_id(state)?;
    let why = if reason.trim().is_empty() {
        "服务器判定：新拥有者已无可用终端".to_string()
    } else {
        format!("服务器判定复活：{reason}")
    };
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE main.resources SET owner_id=?1, terminal_id=?2 WHERE id=?3",
            params![old_owner, old_term, res_raw],
        )?;
        // 复活也是一次归属变更：读者名单同样跟着走（原拥有者转封存只读）。
        sync_readers(&tx, anchor, cur_owner, old_owner)?;
        tx.execute(
            "UPDATE main.resource_migrations \
             SET stage=?1, revived_at=?2, revive_count=revive_count+1, note=?3 WHERE id=?4",
            params![STAGE_REVIVED, now, &why, old_id],
        )?;
        tx.commit()?;
    }
    // 记一条复活流程时间轴（发起者=服务器，办结即关单）。
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_RESOURCE_REVIVE.to_string(),
            type_name: "资源复活".to_string(),
            initiator: server,
            holder: server,
            resource_id: res_raw,
            correlation_id: res_raw,
            payload: serde_json::json!({
                "migration": to_wire(old_id),
                "owner": to_wire(old_owner),
                "terminal": to_wire(old_term),
            })
            .to_string(),
            action: "revive".to_string(),
            note: why.clone(),
        },
    )?;
    flow_engine::close_flow(
        state,
        flow_id,
        flow_engine::FLOW_CLOSED,
        &format!(
            "复活完成：{} → {}（终端 {}）",
            to_wire(cur_owner),
            to_wire(old_owner),
            to_wire(old_term)
        ),
        server,
        old_owner,
        "done",
        "权限已交还老拥有者，可正常写",
    )?;
    state.audit(
        "migration_revive",
        &session.current_uid()?,
        &format!(
            "resource={resource_id} migration={} {cur_owner}→{old_owner}",
            to_wire(old_id)
        ),
    );
    let row = load(state, old_id)?;
    Ok(reply(state, &row, "复活授权已生效：资源已交还老拥有者"))
}

/// 列出与我相关的移交单：我提出的 / 我被指定接收的；盘古通道看全量。
pub(crate) fn list_migrations(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    let pangu = me == a11::db::PANGU_ID && session.current_device().is_none();
    let rows: Vec<(
        i64,
        i64,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    )> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT m.id, m.resource_id, COALESCE(r.name,''), COALESCE(t.code,''), \
                    m.from_owner, m.to_owner, m.from_terminal, m.to_terminal, m.stage, \
                    m.sealed_until, COALESCE(m.committed_at, m.created_at) \
             FROM main.resource_migrations m \
             LEFT JOIN main.resources r ON r.id=m.resource_id \
             LEFT JOIN main.resource_types t ON t.id=r.kind_id \
             WHERE ?1=1 OR m.from_owner=?2 OR m.to_owner=?2 \
             ORDER BY m.id DESC LIMIT 50",
        )?;
        stmt.query_map(params![if pangu { 1i64 } else { 0i64 }, me], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let names: std::collections::HashMap<i64, String> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT id,name FROM main.users")?;
        let it = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        it.collect::<std::result::Result<std::collections::HashMap<_, _>, _>>()?
    };
    let name_of = |id: i64| {
        names
            .get(&id)
            .cloned()
            .unwrap_or_else(|| to_wire(id))
    };
    let items = rows
        .into_iter()
        .map(
            |(id, res, rname, kind, from_owner, to_owner, ft, tt, stage, until, updated)| {
                let my_role = if pangu {
                    "pangu"
                } else if me == from_owner {
                    "from"
                } else if me == to_owner {
                    "to"
                } else {
                    "other"
                };
                a11::model::MigrationView {
                    migration_id: to_wire(id),
                    resource_id: to_wire(res),
                    resource_name: rname,
                    resource_kind: kind,
                    from_owner: to_wire(from_owner),
                    from_name: name_of(from_owner),
                    to_owner: to_wire(to_owner),
                    to_name: name_of(to_owner),
                    from_terminal: to_wire(ft),
                    to_terminal: to_wire(tt),
                    stage: stage_text(stage).to_string(),
                    sealed_until: if until == 0 {
                        String::new()
                    } else {
                        until.to_string()
                    },
                    my_role: my_role.to_string(),
                    updated_at: updated.to_string(),
                }
            },
        )
        .collect();
    Ok(vec![ServerMsg::Migrations { items }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::{ChangeOp, Delta, IdKind, RawChange, SystemTimeId};
    use std::time::Duration;

    #[test]
    fn stages_are_distinct() {
        let all = [
            STAGE_PROPOSED,
            STAGE_FROZEN,
            STAGE_DRAINED,
            STAGE_SEALED,
            STAGE_SNAPSHOT,
            STAGE_CONFIRMED,
            STAGE_COMMITTED,
            STAGE_REJECTED,
            STAGE_EXPIRED,
            STAGE_CANCELLED,
            STAGE_REVIVED,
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
        use a11::model::SystemTimeId;
        let dir = std::env::temp_dir().join(format!("a11_mig_{tag}_{}", std::process::id()));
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

    fn add_user(state: &AppState, id: i64, name: &str) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO main.users (id,password,name) VALUES (?1,'x',?2)",
            params![id, name],
        )
        .unwrap();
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

    fn add_resource(state: &AppState, id: i64, kind_code: &str) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO main.resource_types (id,name,code,storage_mode) \
             VALUES (900,?1,?2,1)",
            params![kind_code, kind_code],
        )
        .unwrap();
        let kind: i64 = db
            .query_row(
                "SELECT id FROM main.resource_types WHERE code=?1",
                params![kind_code],
                |r| r.get(0),
            )
            .unwrap();
        db.execute(
            "INSERT INTO main.resources \
             (id,name,kind_id,ref_id,owner_id,terminal_id,state,created_at) \
             VALUES (?1,'测试资源',?2,0,?3,0,1,0)",
            params![id, kind, a11::db::PANGU_ID],
        )
        .unwrap();
    }

    fn session_of(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-test", &s, uid.to_string());
        s
    }

    fn block(end: &str) -> Delta {
        let end_raw = end.parse::<i64>().unwrap_or(0);
        Delta::from_value(
            a11::model::Id::from_raw(1),
            SystemTimeId::new(200).to_id(IdKind::Delta),
            SystemTimeId::new(end_raw).to_id(IdKind::Delta),
            &vec![RawChange::new(ChangeOp::Update, 1, b"{}".to_vec())],
        )
        .unwrap()
    }

    fn mig_id_of(out: &[ServerMsg]) -> i64 {
        let ServerMsg::MigrationState { migration_id, .. } = &out[0] else {
            panic!("回执类型错误");
        };
        block_id_from_wire(migration_id).unwrap()
    }

    /// 身份库交服务器：服务器不是人、没有「确认接收」，提出即受理即提交；
    /// 老拥有者转只读封存，身份库读权限全体，归属落到本机 `Server:id`。
    #[test]
    fn identity_to_server_auto_commits() {
        let (st, _dir) = slim_state("to_server");
        add_user(&st, 500, "IT管理员");
        add_resource(&st, 2002, "res_identity");
        let pangu = session_of(&st, "11");

        // to_owner 为空 = 交给保存这份库的服务器。
        let out = propose_migration(&st, &pangu, &to_wire(2002), "", "", "", "").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!("回执类型错误");
        };
        assert_eq!(stage, "committed", "服务器自持应一次办完");

        let server = flow_engine::server_id(&st).unwrap();
        {
            let db = st.db.lock().unwrap();
            let (owner, term): (i64, i64) = db
                .query_row(
                    "SELECT owner_id, terminal_id FROM main.resources WHERE id=2002",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(owner, server);
            assert_eq!(
                ((owner >> 48) & 0x3FFF) as u16,
                0x0010,
                "归属必须是 Server kind"
            );
            assert_eq!(term, 0, "服务器无终端");

            // own 由 resources.owner_id 表达（不再写读者表）；身份库读权限全体。
            let anchor = crate::api_resource::RES_SCHEDULE;
            let own_in_readers: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers \
                     WHERE resource_id=?1 AND role=?2",
                    params![anchor, crate::api_resource::ROLE_OWN],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(own_in_readers, 0, "own 由 owner_id 表达，不写读者表");
            let read: Vec<i64> = db
                .prepare(
                    "SELECT principal_id FROM main.block_readers \
                     WHERE resource_id=?1 AND role=?2 ORDER BY principal_id",
                )
                .unwrap()
                .query_map(params![anchor, crate::api_resource::ROLE_READ], |r| r.get(0))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            assert!(read.contains(&a11::db::PANGU_ID), "老拥有者 PANGU 应保留封存只读");
            assert!(read.contains(&500), "身份库读权限全体");
        }

        // 已归服务器后不能重复移交。
        let err = propose_migration(&st, &pangu, &to_wire(2002), "", "", "", "").unwrap_err();
        assert!(format!("{err:#}").contains("已由服务器持有"), "{err:#}");
    }

    /// 双边全流程：提出（不冻结）→ 受理（冻结）→ 封存 → 收全才可提交 →
    /// 提交后归属/读者切换、老拥有者封存只读且保留期内可复活。
    #[test]
    fn bilateral_six_steps() {
        let (st, dir) = slim_state("bilateral");
        add_user(&st, 500, "IT管理员");
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", a11::db::PANGU_ID);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 500);
        add_resource(&st, 2001, "res_it");
        let pangu = session_of(&st, "11");

        // 提出：盘古通道无设备；资源不动、不冻结
        let out = propose_migration(&st, &pangu, &to_wire(2001), "500", "", "", "").unwrap();
        let mig = mig_id_of(&out);
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "proposed");
        assert!(ensure_resource_sendable(&st, 2001).is_ok(), "提出阶段不得冻结");
        assert!(freezing_migration(&st, 2001).unwrap().is_none());

        // 接收人受理：冻结开始
        let receiver = session_of(&st, "500");
        let guid = "22222222-2222-2222-2222-222222222222";
        let out = accept_migration(&st, &receiver, &to_wire(mig), guid).unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "frozen");
        assert!(ensure_resource_sendable(&st, 2001).is_err(), "受理后必须冻结新流程");
        assert!(freezing_migration(&st, 2001).unwrap().is_some());

        // 老终端封存 → 快照
        let out = seal_migration(
            &st,
            &pangu,
            &to_wire(mig),
            "11111111-1111-1111-1111-111111111111",
            &block("205"),
        )
        .unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "snapshot");

        // 收不全不许确认
        let err = confirm_migration(&st, &receiver, &to_wire(mig), guid, "200").unwrap_err();
        assert!(format!("{err:#}").contains("未收全"), "{err:#}");
        assert!(confirm_migration(&st, &receiver, &to_wire(mig), guid, "").is_err());

        let out = confirm_migration(&st, &receiver, &to_wire(mig), guid, "205").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "confirmed");

        // 提交前归属未变
        {
            let db = st.db.lock().unwrap();
            let o: i64 = db
                .query_row("SELECT owner_id FROM main.resources WHERE id=2001", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(o, a11::db::PANGU_ID, "提交前不得改归属");
        }

        let out = commit_migration(&st, &receiver, &to_wire(mig), guid).unwrap();
        let ServerMsg::MigrationState {
            stage,
            sealed_until,
            ..
        } = &out[0]
        else {
            panic!()
        };
        assert_eq!(stage, "committed");
        assert!(!sealed_until.is_empty(), "提交后应有封存保留期");
        {
            let db = st.db.lock().unwrap();
            let (o, t): (i64, i64) = db
                .query_row(
                    "SELECT owner_id,terminal_id FROM main.resources WHERE id=2001",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(o, 500);
            assert_eq!(t, 1002);
            // 读者名单：own 由 owner_id 表达（上面已验 500），老拥有者转只读（封存不销毁）
            let anchor = crate::api_resource::RES_IT;
            let own_in_readers: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers \
                     WHERE resource_id=?1 AND role=?2",
                    params![anchor, crate::api_resource::ROLE_OWN],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(own_in_readers, 0, "own 由 owner_id 表达，不写读者表");
            let read: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers \
                     WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
                    params![anchor, a11::db::PANGU_ID, crate::api_resource::ROLE_READ],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(read, 1);
        }
        assert!(ensure_resource_sendable(&st, 2001).is_ok(), "完成后放行");

        // 新拥有者终端仍在线 → 不满足复活
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "UPDATE main.terminals SET last_hello=?1 WHERE id=1002",
                params![a11::util::datetime_i64()],
            )
            .unwrap();
        }
        let err = revive_migration(&st, &pangu, &to_wire(2001), "测试").unwrap_err();
        assert!(format!("{err:#}").contains("不满足复活条件"), "{err:#}");

        // 失联超过阈值 → 服务器判定复活，归属回到老拥有者
        {
            let db = st.db.lock().unwrap();
            db.execute("UPDATE main.terminals SET last_hello=?1 WHERE id=1002", params![0])
                .unwrap();
        }
        let out = revive_migration(&st, &pangu, &to_wire(2001), "设备损毁").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "revived");
        {
            let db = st.db.lock().unwrap();
            let o: i64 = db
                .query_row("SELECT owner_id FROM main.resources WHERE id=2001", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(o, a11::db::PANGU_ID, "复活后应回到老拥有者");
            let revive_count: i64 = db
                .query_row(
                    "SELECT revive_count FROM main.resource_migrations WHERE id=?1",
                    params![mig],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(revive_count, 1);
        }
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 盘古工具**不保存终端信息**（用户 2026-12-07 定调）：即使 PANGU 名下恰好
    /// 记了终端、`from_terminal` 非 0，盘古通道（无设备身份）也要能封存——
    /// 终端信息只作记录，不作封存的必要条件。
    #[test]
    fn pangu_seal_ignores_terminal_info() {
        let (st, dir) = slim_state("pangu_no_term");
        add_user(&st, 500, "IT管理员");
        // PANGU 名下登记一台终端，让 `from_terminal` 真的非 0（复现「有终端信息」的情形）。
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", a11::db::PANGU_ID);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 500);
        add_resource(&st, 2003, "res_it");
        let pangu = session_of(&st, "11");

        let out = propose_migration(&st, &pangu, &to_wire(2003), "500", "", "", "").unwrap();
        let mig = mig_id_of(&out);
        {
            let db = st.db.lock().unwrap();
            let from_term: i64 = db
                .query_row(
                    "SELECT from_terminal FROM main.resource_migrations WHERE id=?1",
                    params![mig],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(from_term, 1001, "前置：应记录到 PANGU 名下终端，非 0");
        }

        let receiver = session_of(&st, "500");
        let guid = "22222222-2222-2222-2222-222222222222";
        accept_migration(&st, &receiver, &to_wire(mig), guid).unwrap();

        // 关键断言：不带设备身份、走盘古通道，封存必须成功。
        let out = seal_migration(&st, &pangu, &to_wire(mig), "", &block("301"))
            .expect("盘古通道封存不得要求设备身份");
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!("回执类型错误");
        };
        assert_eq!(stage, "snapshot");

        // 反向守护：非盘古通道、单据没有老终端时不许封存。
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "UPDATE main.resource_migrations SET from_terminal=0, stage=1 WHERE id=?1",
                params![mig],
            )
            .unwrap();
        }
        let err = seal_migration(&st, &receiver, &to_wire(mig), guid, &block("302")).unwrap_err();
        assert!(
            format!("{err:#}").contains("未记录老终端"),
            "非盘古通道缺终端应被拒：{err:#}"
        );

        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 拒收：资源一点不动，单子作废。
    #[test]
    fn reject_leaves_resource_untouched() {
        let (st, dir) = slim_state("reject");
        add_user(&st, 500, "IT管理员");
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", a11::db::PANGU_ID);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 500);
        add_resource(&st, 2002, "res_hr");
        let pangu = session_of(&st, "11");
        let out =
            propose_migration(&st, &pangu, &to_wire(2002), "500", "", "", "不需要").unwrap();
        let mig = mig_id_of(&out);
        let receiver = session_of(&st, "500");
        let out = reject_migration(&st, &receiver, &to_wire(mig), "人员未到位").unwrap();
        let ServerMsg::MigrationState { stage, .. } = &out[0] else {
            panic!()
        };
        assert_eq!(stage, "rejected");
        {
            let db = st.db.lock().unwrap();
            let o: i64 = db
                .query_row("SELECT owner_id FROM main.resources WHERE id=2002", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(o, a11::db::PANGU_ID, "拒收后归属不得变化");
            let fstate: i64 = db
                .query_row(
                    "SELECT state FROM main.flows WHERE id=?1",
                    params![mig],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fstate, flow_engine::FLOW_ABANDONED);
        }
        // 拒收后可以有新单
        assert!(propose_migration(&st, &pangu, &to_wire(2002), "500", "", "", "").is_ok());
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 提出前的守卫：非拥有者发不了；占位号与无确认终端的人不能当接收人。
    #[test]
    fn propose_guards() {
        let (st, dir) = slim_state("guards");
        add_user(&st, 500, "IT管理员");
        add_user(&st, 501, "无设备的人");
        add_terminal(&st, 1001, "11111111-1111-1111-1111-111111111111", a11::db::PANGU_ID);
        add_terminal(&st, 1002, "22222222-2222-2222-2222-222222222222", 500);
        add_resource(&st, 2003, "res_it");

        let not_owner = session_of(&st, "500");
        let err = propose_migration(&st, &not_owner, &to_wire(2003), "500", "", "", "")
            .unwrap_err();
        assert!(format!("{err:#}").contains("只有资源拥有者"), "{err:#}");

        let pangu = session_of(&st, "11");
        for bad in ["1", "11"] {
            let err = propose_migration(&st, &pangu, &to_wire(2003), bad, "", "", "")
                .unwrap_err();
            assert!(format!("{err:#}").contains("占位"), "{err:#}");
        }
        let err = propose_migration(&st, &pangu, &to_wire(2003), "501", "", "", "")
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("还没有经 IT 确认的终端"),
            "{err:#}"
        );
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
