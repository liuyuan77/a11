//! 终端确认流程（Git 式 PR）：1 号匿名账号发流程，服务器只缓存转发不合并。
//!
//! # 定位（知识库《IT资源库与服务器身份设计定稿说明》+ 用户 2026-12-06 原话）
//!
//! - asset / nvwa **共用本接口**，只是 GUI 不同：asset 是采集+发送+Excel 一体界面，
//!   nvwa 先登录、后端静默收集并上传。
//! - 1 号（[`a11::db::ASSET_ANON_ID`]）是资产工具专用匿名用户账号（初始密码 "1"），
//!   **不是资源 owner、没有写权**，只能 `submit_flow`。
//! - 服务器对流程**只缓存、不解读、不合并**：`res.flow_cache` 存采集块原文 + 基线游标；
//!   IT 拥有者上线后 `pull_flows` 拉取，在**自己的设备**做三方合并（Git 式：
//!   merge-base / ours / theirs / 冲突人工裁决），再 `resolve_flow` 回写结果块。
//! - 服务器的既有实现（身份库结构、块链、写权校验）全部不动摇：本模块只在 res 库
//!   加一张缓存表，命令进现有 `handle_msg` 分派。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{block_id_from_wire, FlowView, ServerMsg, WireBlock};
use a11::util::{to_raw, to_wire};

use crate::state::{AppState, Session};

/// 流程缓存表与状态（1=待确认，2=已合并关单，3=已作废）。
pub(crate) const FLOW_PENDING: i64 = 1;
pub(crate) const FLOW_RESOLVED: i64 = 2;

/// 幂等建流程缓存表（res 库，与 hr/it 链同模式，不碰身份库结构）。
fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS res.flow_cache (\
             id INTEGER PRIMARY KEY,\
             sender_id INTEGER NOT NULL,\
             receiver_id INTEGER NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             block TEXT NOT NULL,\
             base TEXT NOT NULL DEFAULT '',\
             state INTEGER NOT NULL,\
             created_at INTEGER NOT NULL,\
             resolved_at INTEGER\
         );\
         CREATE INDEX IF NOT EXISTS res.idx_flow_cache_receiver \
         ON flow_cache(receiver_id, state, id);",
    )?;
    Ok(())
}

/// 流程接收人 = "IT管理员"账号（assets 的拥有人、汇总与合并者）。
///
/// 优先按用户姓名精确匹配 `IT管理员`——与移交是否执行无关（移交前 it own 仍挂
/// 0 号盘古，不能把流程发给盘古）；找不到时回退 it 资源的当前 own（移交后即 IT
/// 管理员），都没有则拒绝发流程——避免发进无人认领的黑洞。
fn receiver_of(state: &AppState) -> Result<i64> {
    let db = state.db.lock().unwrap();
    let admin: Option<i64> = db
        .query_row("SELECT id FROM users WHERE name='IT管理员' LIMIT 1", [], |r| r.get(0))
        .ok();
    if let Some(id) = admin {
        return Ok(id);
    }
    crate::api_resource::scope_own_principal(&db, crate::api_resource::SCOPE_IT)
        .ok_or_else(|| anyhow!("身份库没有 IT管理员账号且 IT 资源尚无 owner，无法接收流程"))
}

/// 1 号匿名用户提交终端确认流程：仅缓存，不合并、不投影、不写资源块。
///
/// 门槛：① 必须登录且为 1 号（asset/nvwa 预填 1/1）；② device_id 非空（设备线凭据）。
/// 流程 id 用 TimeId 生成，块原文 JSON 存储（服务器不解读 changes）。
pub(crate) fn submit_flow(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    if me_raw != a11::db::ASSET_ANON_ID {
        return Err(anyhow!("只有 1 号资产工具匿名用户可以发终端确认流程"));
    }
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    if block.changes.is_empty() {
        return Err(anyhow!("流程不能为空（无采集变更）"));
    }

    ensure_tables(state)?;
    let receiver = receiver_of(state)?;
    // 流程 id 用 TimeId 生成：库内存 i64，线上回执用 base64（与块 id 同口径）。
    let flow_id = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(a11::model::IdKind::Resource).as_i64()
    };
    let flow_id_raw = flow_id;
    let created_at = a11::util::datetime_i64().to_string();
    let block_json = serde_json::to_string(block)?;
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO res.flow_cache \
             (id,sender_id,receiver_id,device_id,block,base,state,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                flow_id_raw,
                me_raw,
                receiver,
                device_id.trim(),
                block_json,
                block.id,
                FLOW_PENDING,
                created_at
            ],
        )?;
    }
    state.audit(
        "flow_submitted",
        &me,
        &format!("flow={flow_id_raw} device={device_id} changes={}", block.changes.len()),
    );
    Ok(vec![ServerMsg::FlowSubmitted {
        flow_id: to_wire(flow_id),
        state: "pending".to_string(),
    }])
}

/// IT 拥有者拉取待确认流程（只返回 receiver=自己的 pending 行，按 id 升序）。
/// 服务器不合并、不改写块；`since` 为 flow id 游标。
pub(crate) fn pull_flows(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    ensure_tables(state)?;
    let cursor = block_id_from_wire(since.trim()).unwrap_or(0);
    let take = limit.clamp(1, 200) as i64;
    let rows: Vec<(i64, i64, String, String, String, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT id,sender_id,device_id,block,base,created_at \
             FROM res.flow_cache \
             WHERE receiver_id=?1 AND state=?2 AND id>?3 ORDER BY id LIMIT ?4",
        )?;
        stmt.query_map(params![me, FLOW_PENDING, cursor, take + 1], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = rows.len() as i64 > take;
    let mut flows = Vec::new();
    for (id, sender, device, block_json, base, created_at) in rows.into_iter().take(take as usize) {
        let block: WireBlock = serde_json::from_str(&block_json)?;
        flows.push(FlowView {
            id: to_wire(id),
            sender_id: to_wire(sender),
            device_id: device,
            block,
            base,
            created_at,
        });
    }
    Ok(vec![ServerMsg::Flows { flows, has_more }])
}

/// 拥有者在其设备完成三方合并后回写结果：服务器把合并块写回 it 链并关单。
///
/// - 写权与 `push_it_block` 完全一致（拥有者设备），**服务器自己不合并**。
/// - 关单与写链同一事务，避免"链写了但流程还 pending"造成重复合并。
pub(crate) fn resolve_flow(
    state: &AppState,
    session: &Arc<Session>,
    flow_id: &str,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let uploader = crate::api_sync::check_write_auth(state, session, device_id)?;
    let me_raw = to_raw(&session.current_uid()?)?;
    let flow_raw = block_id_from_wire(flow_id.trim())
        .ok_or_else(|| anyhow!("流程 id 非法：{flow_id}"))?;
    ensure_tables(state)?;

    let block_json = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        // 只关 receiver=自己 且 pending 的流程（防止越权关别人的单）。
        let n: i64 = tx.query_row(
            "SELECT COUNT(*) FROM res.flow_cache \
             WHERE id=?1 AND receiver_id=?2 AND state=?3",
            params![flow_raw, me_raw, FLOW_PENDING],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!("流程不存在、不属于你或已处理"));
        }
        // 合并结果按增量块追加进 it 链（与 push_it_block 同存储语义，不解读）。
        tx.execute(
            "INSERT INTO res.it_chain (start,end,block,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![block.id, block.end, block_json, device_id, uploader, now],
        )?;
        tx.execute(
            "UPDATE res.flow_cache SET state=?1, resolved_at=?2 WHERE id=?3",
            params![FLOW_RESOLVED, now, flow_raw],
        )?;
        tx.commit()?;
    }
    state.audit(
        "flow_resolved",
        &uploader,
        &format!("flow={flow_id} merged block end={}", block.end),
    );
    Ok(vec![ServerMsg::FlowResolved {
        flow_id: flow_id.to_string(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::WireChange;
    use a11::sync::ChangeOp;
    use a11::rusqlite::Connection;

    fn schema_sql() -> &'static str {
        "CREATE TABLE IF NOT EXISTS res.flow_cache (\
             id INTEGER PRIMARY KEY,\
             sender_id INTEGER NOT NULL,\
             receiver_id INTEGER NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             block TEXT NOT NULL,\
             base TEXT NOT NULL DEFAULT '',\
             state INTEGER NOT NULL,\
             created_at INTEGER NOT NULL,\
             resolved_at INTEGER\
         );\
         CREATE INDEX IF NOT EXISTS res.idx_flow_cache_receiver \
         ON flow_cache(receiver_id, state, id);"
    }

    #[test]
    fn flow_cache_schema_and_states_are_valid() {
        let dir = std::env::temp_dir().join(format!(
            "a11_flow_tbl_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Connection::open(dir.join("main.db")).unwrap();
        c.execute(
            "ATTACH DATABASE ?1 AS res",
            params![dir.join("res.db").to_string_lossy().as_ref()],
        )
        .unwrap();
        c.execute_batch(schema_sql()).unwrap();
        let block = WireBlock {
            id: "100".to_string(),
            end: "101".to_string(),
            changes: vec![WireChange {
                op: ChangeOp::Update.as_u8(),
                resource: a11::model::block_id_to_wire(1),
                payload: "e30=".to_string(),
            }],
        };
        let json = serde_json::to_string(&block).unwrap();
        c.execute(
            "INSERT INTO res.flow_cache \
             (id,sender_id,receiver_id,device_id,block,base,state,created_at) \
             VALUES (1,1,2,'guid',?1,'100',?2,'200')",
            params![json, FLOW_PENDING],
        )
        .unwrap();
        let got: String = c
            .query_row("SELECT block FROM res.flow_cache WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let parsed: WireBlock = serde_json::from_str(&got).unwrap();
        assert_eq!(parsed.id, "100");
        let n: i64 = c
            .query_row(
                "SELECT COUNT(*) FROM res.flow_cache WHERE receiver_id=2 AND state=?1",
                params![FLOW_PENDING],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flow_states_are_distinct() {
        assert_ne!(FLOW_PENDING, FLOW_RESOLVED);
        assert_eq!(a11::db::ASSET_ANON_ID, 1);
    }
}
