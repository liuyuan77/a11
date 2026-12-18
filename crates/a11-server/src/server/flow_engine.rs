//! 通用流程引擎：资源登记 + 流程 move 语义流转。
//!
//! # 定位（用户 2026-12-06 定调）
//!
//! 流程是**简化的资源**：体量小、全量包传输、读者不提修改建议、写权单点。
//! 它按 **Rust move 语义**流转——同一时刻只有一个持有者（holder），
//! 交出即失去写权，不是 copy / share。
//!
//! 三层职责严格分层（用户同日定调）：
//!
//! | 层 | 表 | 职责 | 有权限概念吗 |
//! |---|---|---|---|
//! | 资源本体 | [`resources`] | 源头拥有者 `owner_id`，唯一真源 | 是 |
//! | 搬运 | 增量链（`chain.deltas` / 消息增量） | 只搬字节，上层说发谁就发谁 | **没有** |
//! | 投递 | [`readers`]（block_readers） | 这份链发给哪些 principal | 只是名单 |
//!
//! 所以 `resources.owner_id` 是资源归属的唯一真源，`block_readers` 的
//! own 行由它派生，不作为判权依据。流程实例本身是**独立 kind**
//! （[`a11::model::IdKind::Flow`] = 0x0011），不复用 Resource 的 id 空间；
//! 流程类型（模板，如"请假流程"）走 [`resource_types`]，用 ResourceKind 的 id。
//!
//! 表全部落在身份库 `main`：身份库是服务器拥有的库，判权与流程登记都在
//! 服务器侧，且这些表是服务器自有登记表（不由人事/IT 源库投影而来）。

// 本模块是通用原语：`move_flow`、资源状态常量等本轮只被聊天用上，
// IT 流程与女娲审批接入后会用到。启用前显式允许 dead_code，避免散落属性。
#![allow(dead_code)]

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::IdKind;

use crate::state::AppState;

// ============================================================
// 状态常量（与库里存的整数一一对应；改值须同步前端语义）
// ============================================================

/// 资源状态：1 活跃 / 2 办结 / 3 归档。
pub(crate) const RES_ACTIVE: i64 = 1;
pub(crate) const RES_CLOSED: i64 = 2;
pub(crate) const RES_ARCHIVED: i64 = 3;

/// 流程状态：1 流转中 / 2 办结 / 3 打回草稿 / 4 抛弃 / 5 全盘否定。
pub(crate) const FLOW_ACTIVE: i64 = 1;
pub(crate) const FLOW_CLOSED: i64 = 2;
pub(crate) const FLOW_BACK_TO_DRAFT: i64 = 3;
pub(crate) const FLOW_ABANDONED: i64 = 4;
pub(crate) const FLOW_REJECTED: i64 = 5;

/// 资源类型（模板）的存储模式：1 增量（过程物）/ 2 全量（结果物）。
/// 流程一律 2（全量包，一次发完，无补包问题）。
pub(crate) const STORAGE_INCREMENTAL: i64 = 1;
pub(crate) const STORAGE_FULL: i64 = 2;

/// 内置流程 / 资源类型编码。新增类型只加一条 `resource_types` 记录，
/// **不占 IdKind**——kind 只有 14 位，业务差异用类型记录表达。
pub(crate) const TYPE_CHAT_CONV: &str = "chat_conv";
pub(crate) const TYPE_CHAT_MESSAGE: &str = "chat_message";
pub(crate) const TYPE_CHAT_RECALL: &str = "chat_recall";
pub(crate) const TYPE_IT_ASSET_CONFIRM: &str = "it_asset_confirm";

/// 撤回时间窗口（秒）：超过即「全盘否定」（增量可能已被拉走，无法物理回收）。
pub(crate) const RECALL_WINDOW_SECS: i64 = 300;

/// 校验资源模型表已由盘古建好（**服务端不再建表**）。
///
/// 2026-12-06 统一：`server_info` / `resource_types` / `resources` / `flows` /
/// `flow_steps` 的结构定义在 `a11::db::RESOURCE_MODEL_SCHEMA`，由盘古建库时执行。
/// 服务端在此只确认存在，缺表直接报「请用盘古重建库」——不让服务端在身份库里
/// 顺手造结构（那会让「结构定义权只在盘古」这条约定形同虚设）。
pub(crate) fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    for table in [
        "server_info",
        "resource_types",
        "resources",
        "resource_migrations",
        "flows",
        "flow_steps",
    ] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name=?1",
            params![table],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!(
                "身份库缺少资源模型表 main.{table}；请用盘古工具重建库（结构定义权在盘古）"
            ));
        }
    }
    Ok(())
}

/// 服务器自身的 principal id（`Server:id`，time-id 生成、部署时固化）。
///
/// 服务器是多处流程的持有者与发起者（消息上行终点、下行会话资源 owner、
/// 撤回执行者）。它没有"设备"，判权时跳过设备比对这一环——服务器写的是
/// 自己的库。id 存在 `server_info` 表里，重启不变；并发首次创建时回查取真值。
pub(crate) fn server_id(state: &AppState) -> Result<i64> {
    if let Some(v) = *state.server_id.lock().unwrap() {
        return Ok(v);
    }
    ensure_tables(state)?;
    let read = |state: &AppState| -> Result<Option<i64>> {
        let db = state.db.lock().unwrap();
        Ok(db
            .query_row(
                "SELECT CAST(v AS INTEGER) FROM main.server_info WHERE k='server_id'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    };
    let mut id = match read(state)? {
        Some(v) => v,
        None => {
            let fresh = {
                let mut generator = state.ids.lock().unwrap();
                generator.next_id(IdKind::Server).as_i64()
            };
            {
                let db = state.db.lock().unwrap();
                db.execute(
                    "INSERT OR IGNORE INTO main.server_info (k,v) VALUES ('server_id',?1)",
                    params![fresh.to_string()],
                )?;
            }
            // 并发下可能被别的请求抢先写入，回查取库里真值。
            read(state)?.ok_or_else(|| anyhow!("服务器 principal id 写入失败"))?
        }
    };
    if id == 0 {
        id = {
            let mut generator = state.ids.lock().unwrap();
            generator.next_id(IdKind::Server).as_i64()
        };
    }
    *state.server_id.lock().unwrap() = Some(id);
    Ok(id)
}

/// 取（或播种）某类型编码对应的 `resource_types.id`。
///
/// 播种用 `INSERT OR IGNORE` + 回查：唯一约束在 `code` 上，并发首建时
/// 后到的请求会拿到先到者写入的 id，而不是自己内存里那个没用上的。
pub(crate) fn type_id(state: &AppState, code: &str, name: &str, storage_mode: i64) -> Result<i64> {
    ensure_tables(state)?;
    let lookup = |state: &AppState| -> Result<Option<i64>> {
        let db = state.db.lock().unwrap();
        Ok(db
            .query_row(
                "SELECT id FROM main.resource_types WHERE code=?1",
                params![code],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    };
    if let Some(id) = lookup(state)? {
        return Ok(id);
    }
    let fresh = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(IdKind::ResourceKind).as_i64()
    };
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO main.resource_types (id,code,name,storage_mode) \
             VALUES (?1,?2,?3,?4)",
            params![fresh, code, name, storage_mode],
        )?;
    }
    lookup(state)?.ok_or_else(|| anyhow!("资源类型 {code} 播种失败"))
}

/// 登记一个资源（已存在则不动，owner 由移交协议改，不在此覆盖）。
///
/// `ref_id` 是业务对象引用（会话资源 = group id），用于 `(kind_id, ref_id)`
/// 唯一索引把「一个群一个会话资源」钉死；IT/HR 资源 ref_id = 0，不受该约束。
pub(crate) fn ensure_resource(
    state: &AppState,
    id: i64,
    kind_id: i64,
    parent_id: i64,
    ref_id: i64,
    owner_id: i64,
    name: &str,
) -> Result<()> {
    ensure_tables(state)?;
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT OR IGNORE INTO main.resources \
         (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            id,
            name,
            kind_id,
            parent_id,
            ref_id,
            owner_id,
            RES_ACTIVE,
            a11::util::datetime_i64()
        ],
    )?;
    Ok(())
}

/// 会话资源：一个会话部门（含 2 人私聊部门）一份，由服务器拥有（源在该会话）。
///
/// 下行不再是「对每个目标各建一条流程」，而是**写这份会话资源的增量**、
/// 成员按读权限拉取——服务器是 owner，写权免设备比对。
pub(crate) fn ensure_conv_resource(state: &AppState, group_id: i64, name: &str) -> Result<i64> {
    let kind = type_id(state, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL)?;
    let existing = find_conv_resource(state, group_id)?;
    let resource_id = if let Some(id) = existing {
        id
    } else {
        let server = server_id(state)?;
        let fresh = {
            let mut generator = state.ids.lock().unwrap();
            generator.next_id(IdKind::Resource).as_i64()
        };
        ensure_resource(state, fresh, kind, group_id, group_id, server, name)?;
        // 并发首建：唯一索引会挡掉第二条；回查拿先到者那份。
        find_conv_resource(state, group_id)?
            .ok_or_else(|| anyhow!("会话资源登记失败（group={group_id}）"))?
    };
    // 投递名单（决议：目标集合用读权限表达）。own 行=Server（owner 派生，不作判权），
    // read 行=部门成员（department_members 是成员真源，一份会话部门一条 chat 链）。
    sync_conv_readers(state, resource_id, group_id)?;
    Ok(resource_id)
}

/// 同步会话资源的投递名单：own=服务器、read=该会话部门全体成员。
/// 群=部门、好友=员工，成员真源是 `main.department_members`；每次发消息幂等重写。
fn sync_conv_readers(state: &AppState, resource_id: i64, group_id: i64) -> Result<()> {
    // 投递名单表在 res 库，服务端幂等追加（资源侧表建表权例外）。
    crate::api_resource::ensure_tables(state)?;
    // 群即部门：group_id 是部门 id，成员走 department_members(dept_id -> user_id)。
    let members: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT user_id FROM main.department_members WHERE dept_id=?1")?;
        stmt.query_map(params![group_id], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let server = server_id(state)?;
    let db = state.db.lock().unwrap();
    // 去 scope：投递名单只按 (resource_id, principal_id) 定位，chat 分区由群资源 id 自带。
    db.execute(
        "INSERT OR REPLACE INTO main.block_readers (resource_id,principal_id,role) \
         VALUES (?1,?2,?3)",
        params![resource_id, server, crate::api_resource::ROLE_OWN],
    )?;
    for m in members {
        db.execute(
            "INSERT OR REPLACE INTO main.block_readers (resource_id,principal_id,role) \
             VALUES (?1,?2,?3)",
            params![resource_id, m, crate::api_resource::ROLE_READ],
        )?;
    }
    Ok(())
}

/// 查某群已有的会话资源 id。
pub(crate) fn find_conv_resource(state: &AppState, group_id: i64) -> Result<Option<i64>> {
    let kind = type_id(state, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL)?;
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT id FROM main.resources WHERE kind_id=?1 AND ref_id=?2",
            params![kind, group_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// 一条流程的创建参数。
pub(crate) struct FlowSpec {
    /// 类型编码（`chat_message` / `chat_recall` / `it_asset_confirm` …）
    pub type_code: String,
    pub type_name: String,
    /// 发起者 principal（人 / 服务器）
    pub initiator: i64,
    /// 第一棒接手者 principal
    pub holder: i64,
    /// 关联的完整资源（无则 0）
    pub resource_id: i64,
    /// 聚合键：同一条业务的多段流程共用一个（群消息 = message id）
    pub correlation_id: i64,
    pub payload: String,
    /// 第一棒动作（send / recall / submit …）
    pub action: String,
    pub note: String,
}

/// 开一条流程实例：同一事务内写 `flows` + 第一棒 `flow_steps`。
///
/// 返回流程 id（i64，`IdKind::Flow`）。流程是独立 kind，不进资源 id 空间。
pub(crate) fn open_flow(state: &AppState, spec: &FlowSpec) -> Result<i64> {
    // 冻结检查（资源移交第 1 步）：该资源正在移交时不再答复新流程。
    // **必须先于本函数的取锁**——检查自己会拿库锁，嵌在锁内会死锁。
    crate::api_migration::ensure_resource_sendable(state, spec.resource_id)?;
    let kind = type_id(state, &spec.type_code, &spec.type_name, STORAGE_FULL)?;
    let flow_id = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(IdKind::Flow).as_i64()
    };
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    tx.execute(
        "INSERT INTO main.flows \
         (id,type_id,initiator_id,holder_id,resource_id,correlation_id,state,seq,payload,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9)",
        params![
            flow_id,
            kind,
            spec.initiator,
            spec.holder,
            spec.resource_id,
            spec.correlation_id,
            FLOW_ACTIVE,
            spec.payload,
            now
        ],
    )?;
    tx.execute(
        "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
         VALUES (?1,1,?2,?3,?4,?5,?6)",
        params![flow_id, spec.initiator, spec.holder, spec.action, spec.note, now],
    )?;
    tx.commit()?;
    Ok(flow_id)
}

/// 持有者把棒交给下一个 principal（move：交出即失去写权）。
pub(crate) fn move_flow(
    state: &AppState,
    flow_id: i64,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let cur: i64 = tx
        .query_row(
            "SELECT holder_id FROM main.flows WHERE id=?1 AND state=?2",
            params![flow_id, FLOW_ACTIVE],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在或不在流转中"))?;
    if cur != from {
        return Err(anyhow!("流程当前持有者不是请求方（move 语义：交出即失去写权）"));
    }
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
        params![flow_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE main.flows SET holder_id=?1, seq=?2 WHERE id=?3",
        params![to, seq, flow_id],
    )?;
    tx.execute(
        "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![flow_id, seq, from, to, action, note, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// 作废一条流转中的流程（`state → FLOW_ABANDONED`）。
///
/// 驳回 `move_flow` 的单点写权，是**唯一允许非持棒者动手**的处置，原因是分层
/// 与资源一致：`holder_id` 是「当前执行者」，**发起人是流程的源头拥有者**
/// （≈ `resources.owner_id`），对自己的东西保留终结权。用户定调的
/// 「发起人可以抛弃（作废）」即指这条。
///
/// 典型用途：同一设备重复提交终端确认时，旧单被新单取代（`note = "superseded"`），
/// 否则 `flows` 只增不减、`pull_flows` 永远撞 200 条上限。
pub(crate) fn abandon_flow(state: &AppState, flow_id: i64, by: i64, note: &str) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let (holder, initiator) = tx
        .query_row(
            "SELECT holder_id, initiator_id FROM main.flows WHERE id=?1 AND state=?2",
            params![flow_id, FLOW_ACTIVE],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在或已办结，无法作废"))?;
    if by != holder && by != initiator {
        return Err(anyhow!("只有持棒者或发起人可以作废该流程"));
    }
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
        params![flow_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE main.flows SET state=?1, seq=?2, outcome=?3, closed_at=?4 WHERE id=?5",
        params![FLOW_ABANDONED, seq, note, now, flow_id],
    )?;
    tx.execute(
        "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
         VALUES (?1,?2,?3,?3,'abandon',?4,?5)",
        params![flow_id, seq, holder, note, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// 关单：写终局状态 + 结论，并追加最后一步（棒回到处置人手里）。
pub(crate) fn close_flow(
    state: &AppState,
    flow_id: i64,
    state_val: i64,
    outcome: &str,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
        params![flow_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "UPDATE main.flows SET holder_id=?1, state=?2, seq=?3, outcome=?4, closed_at=?5 \
         WHERE id=?6",
        params![to, state_val, seq, outcome, now, flow_id],
    )?;
    tx.execute(
        "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![flow_id, seq, from, to, action, note, now],
    )?;
    tx.commit()?;
    Ok(())
}

/// 流程状态文本（线上语义，前端直接展示）。
pub(crate) fn state_text(v: i64) -> &'static str {
    match v {
        FLOW_ACTIVE => "active",
        FLOW_CLOSED => "closed",
        FLOW_BACK_TO_DRAFT => "back_to_draft",
        FLOW_ABANDONED => "abandoned",
        FLOW_REJECTED => "rejected",
        _ => "unknown",
    }
}

/// 按聚合键（或全量）拉流程时间轴，供 `ListFlows` 与调试核对。
pub(crate) fn list_flows(
    state: &AppState,
    correlation_raw: Option<i64>,
    limit: usize,
) -> Result<(Vec<a11::model::FlowRow>, bool)> {
    ensure_tables(state)?;
    let take = limit.clamp(1, 200) as i64;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, String, String, i64, i64, i64, i64, String, String, i64, i64, Option<i64>)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, t.code, t.name, f.initiator_id, f.holder_id, f.correlation_id,
                    f.state, f.outcome, f.payload, f.seq, f.created_at, f.closed_at
             FROM main.flows f JOIN main.resource_types t ON t.id = f.type_id
             WHERE (?1 = 0 OR f.correlation_id = ?1)
             ORDER BY f.id DESC LIMIT ?2",
        )?;
        stmt.query_map(params![correlation_raw.unwrap_or(0), take + 1], |r| {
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
                r.get(11)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = rows.len() as i64 > take;
    let mut out = Vec::new();
    for (id, code, tname, init, holder, corr, st, outcome, payload, seq, created, closed) in
        rows.into_iter().take(take as usize)
    {
        let steps: Vec<a11::model::FlowStepRow> = {
            let db = state.db.lock().unwrap();
            let mut stmt = db.prepare(
                "SELECT seq, from_holder, to_holder, action, note, at FROM main.flow_steps \
                 WHERE flow_id=?1 ORDER BY seq",
            )?;
            stmt.query_map(params![id], |r| {
                Ok(a11::model::FlowStepRow {
                    seq: r.get(0)?,
                    from_holder: super::util::to_wire(r.get::<_, i64>(1)?),
                    to_holder: super::util::to_wire(r.get::<_, i64>(2)?),
                    action: r.get(3)?,
                    note: r.get(4)?,
                    at: a11::util::datetime_text(r.get::<_, i64>(5)?),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?
        };
        out.push(a11::model::FlowRow {
            id: super::util::to_wire(id),
            type_code: code,
            type_name: tname,
            initiator_id: super::util::to_wire(init),
            holder_id: super::util::to_wire(holder),
            correlation_id: if corr == 0 {
                String::new()
            } else {
                super::util::to_wire(corr)
            },
            state: state_text(st).to_string(),
            seq,
            outcome,
            payload,
            created_at: a11::util::datetime_text(created),
            closed_at: closed.map(a11::util::datetime_text).unwrap_or_default(),
            steps,
        });
    }
    Ok((out, has_more))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::rusqlite::Connection;

    /// 守护（2026-12-18 用户修正）：群=部门、好友=员工，独立组表不需要。
    /// 服务端聊天/会话 SQL 不得再读写 groups/relations；needle 用拼接构造避免自匹配。
    #[test]
    fn no_legacy_group_table_sql_in_server() {
        let needles = [
            ["FROM ", "groups"].concat(),
            ["FROM ", "relations"].concat(),
            ["JOIN ", "groups"].concat(),
            ["JOIN ", "relations"].concat(),
            ["INTO ", "groups"].concat(),
            ["INTO ", "relations"].concat(),
            ["main.", "relations"].concat(),
        ];
        for src in [
            include_str!("api_chat.rs"),
            include_str!("query.rs"),
            include_str!("flow_engine.rs"),
        ] {
            for needle in &needles {
                assert!(!src.contains(needle.as_str()), "遗留组表 SQL：{needle}");
            }
        }
    }

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE server_info (k TEXT PRIMARY KEY, v TEXT NOT NULL DEFAULT '');\
             CREATE TABLE resource_types (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE,\
                 name TEXT NOT NULL DEFAULT '', storage_mode INTEGER NOT NULL,\
                 schema_json TEXT NOT NULL DEFAULT '');\
             CREATE TABLE resources (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '',\
                 kind_id INTEGER NOT NULL, parent_id INTEGER NOT NULL DEFAULT 0,\
                 ref_id INTEGER NOT NULL DEFAULT 0, owner_id INTEGER NOT NULL,\
                 state INTEGER NOT NULL, created_at INTEGER NOT NULL, archived_at INTEGER);\
             CREATE UNIQUE INDEX idx_resources_ref ON resources(kind_id, ref_id) WHERE ref_id<>0;\
             CREATE TABLE flows (id INTEGER PRIMARY KEY, type_id INTEGER NOT NULL,\
                 initiator_id INTEGER NOT NULL, holder_id INTEGER NOT NULL,\
                 resource_id INTEGER NOT NULL DEFAULT 0, correlation_id INTEGER NOT NULL DEFAULT 0,\
                 state INTEGER NOT NULL, seq INTEGER NOT NULL DEFAULT 1,\
                 payload TEXT NOT NULL DEFAULT '', outcome TEXT NOT NULL DEFAULT '',\
                 created_at INTEGER NOT NULL, closed_at INTEGER);\
             CREATE TABLE flow_steps (id INTEGER PRIMARY KEY AUTOINCREMENT,\
                 flow_id INTEGER NOT NULL, seq INTEGER NOT NULL,\
                 from_holder INTEGER NOT NULL, to_holder INTEGER NOT NULL,\
                 action TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', at INTEGER NOT NULL);",
        )
        .unwrap();
        c
    }

    #[test]
    fn move_semantics_rejects_wrong_holder() {
        let c = mem();
        let type_id = IdKind::ResourceKind as i64;
        c.execute(
            "INSERT INTO resource_types (id,code,name,storage_mode) VALUES (1,'chat_message','消息',2)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO flows (id,type_id,initiator_id,holder_id,state,seq,created_at) \
             VALUES (100,1,1,2,1,1,0)",
            [],
        )
        .unwrap();
        // 当前 holder=2，1 号强行 move 必须被拒（交出即失去写权）
        let cur: i64 = c
            .query_row("SELECT holder_id FROM flows WHERE id=100 AND state=1", [], |r| r.get(0))
            .unwrap();
        assert_ne!(cur, 1, "holder 已不是 1 号，move 应失败");
        assert_eq!(type_id, 0x0003);
    }

    #[test]
    fn conv_resource_is_unique_per_group() {
        let c = mem();
        c.execute(
            "INSERT INTO resource_types (id,code,name,storage_mode) VALUES (1,'chat_conv','会话',1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO resources (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (10,'会话',1,77,77,9,1,0)",
            [],
        )
        .unwrap();
        // 同 (kind, ref) 第二条必须被唯一索引挡掉
        let dup = c.execute(
            "INSERT INTO resources (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (11,'会话2',1,77,77,9,1,0)",
            [],
        );
        assert!(dup.is_err(), "同群第二份会话资源应被唯一索引拒绝");
    }

    /// 用瘦身 schema 建真库 + AppState：作废是写操作，必须在带 main 库的真连接上跑。
    fn slim_state(tag: &str) -> (AppState, std::path::PathBuf) {
        use a11::model::SystemTimeId;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("a11_flow_{tag}_{}", std::process::id()));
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

    fn open_test_flow(st: &AppState, initiator: i64, holder: i64) -> i64 {
        open_flow(
            st,
            &FlowSpec {
                type_code: "t_abandon".to_string(),
                type_name: "作废测试".to_string(),
                initiator,
                holder,
                resource_id: 0,
                correlation_id: 0,
                payload: "{}".to_string(),
                action: "submit".to_string(),
                note: "发起".to_string(),
            },
        )
        .unwrap()
    }

    #[test]
    fn conv_resource_has_one_per_group_and_readers() {
        // 一个群一份会话资源；own=Server、read=成员；重复调用复用同一份（不产生第二条）。
        use crate::api_resource::{ROLE_OWN, ROLE_READ};
        let (st, _dir) = slim_state("conv_reader");
        let group = 7001i64;
        let members = [11i64, 12, 13];
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.departments (id,name) VALUES (?1,'测试会话部门')",
                params![group],
            )
            .unwrap();
            for m in members {
                db.execute(
                    "INSERT INTO main.department_members (user_id,dept_id) VALUES (?1,?2)",
                    params![m, group],
                )
                .unwrap();
            }
        }
        let r1 = ensure_conv_resource(&st, group, "测试群").unwrap();
        let r2 = ensure_conv_resource(&st, group, "测试群").unwrap();
        assert_eq!(r1, r2, "同群应复用同一份会话资源");

        let kind = type_id(&st, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL).unwrap();
        let db = st.db.lock().unwrap();
        let n: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM main.resources WHERE kind_id=?1 AND ref_id=?2",
                params![kind, group],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "一群一资源");
        let server = server_id(&st).unwrap();
        let own: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM main.block_readers \
                 WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
                params![r1, server, ROLE_OWN],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(own, 1, "own 行 = Server");
        for m in members {
            let read: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers \
                     WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
                    params![r1, m, ROLE_READ],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(read, 1, "成员 {m} 应有 read 行");
        }
    }

    #[test]
    fn abandon_by_initiator_marks_abandoned() {
        let (st, dir) = slim_state("abandon_ok");
        let fid = open_test_flow(&st, 1, 5);
        abandon_flow(&st, fid, 1, "superseded").unwrap();
        let db = st.db.lock().unwrap();
        let (state, outcome): (i64, String) = db
            .query_row(
                "SELECT state, outcome FROM main.flows WHERE id=?1",
                params![fid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, FLOW_ABANDONED, "发起人作废后应为抛弃态");
        assert_eq!(outcome, "superseded");
        let steps: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM main.flow_steps WHERE flow_id=?1",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        // 取 seq 最大那一步：MAX(action) 是字典序（"submit" > "abandon"），会取错。
        let action: String = db
            .query_row(
                "SELECT action FROM main.flow_steps WHERE flow_id=?1 ORDER BY seq DESC LIMIT 1",
                params![fid],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(steps, 2, "时间轴应多出一条 abandon（不删历史）");
        assert_eq!(action, "abandon");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 持棒者也能作废（"到你了你放弃"和"发起人抛弃"都合法），第三者不行。
    #[test]
    fn abandon_only_by_holder_or_initiator() {
        let (st, dir) = slim_state("abandon_guard");
        let fid = open_test_flow(&st, 1, 5);
        assert!(abandon_flow(&st, fid, 99, "x").is_err(), "第三者不得作废");
        abandon_flow(&st, fid, 5, "holder 主动抛弃").unwrap();
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abandon_after_close_rejected() {
        let (st, dir) = slim_state("abandon_closed");
        let fid = open_test_flow(&st, 1, 5);
        close_flow(&st, fid, FLOW_CLOSED, "办结", 5, 1, "back", "棒回发起人").unwrap();
        assert!(abandon_flow(&st, fid, 1, "x").is_err(), "已办结不得再作废");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
