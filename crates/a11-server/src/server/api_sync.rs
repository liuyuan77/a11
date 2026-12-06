//! 人事增量链的暂存（服务器自己的中转资源）。
//!
//! # 定位（docs/人事库结构模板.md §0A）
//!
//! 服务器只是**数据中转站**，不合并拥有者的增量块：以链表形式逐块追加，
//! 保留完整变化历史。服务器不解读、不改写人事内容，也不扫描人事库全库。
//!
//! - 存 `res` schema（a11_resource.db，服务器自己的中转库），幂等建表；
//!   不碰身份库结构、不动盘古建表权。
//! - `push_hr_block`：已登录即可上传；块整条 JSON 存链，`start=0` 的全量包
//!   先把当前链搬进历史表再写入，称为"清缓存转历史"。
//! - `pull_hr_blocks`：读者按 seq 游标逐块拉取 + 客户端拼接。
//!
//! # 写权
//!
//! 定稿口径："拥有者是唯一修改者、权利捆绑其特定设备"，链路
//! `device_id(machine_guid) → terminals.id → owner`（见知识库《IT资源库与
//! 服务器身份设计定稿说明》第七章 / 第八章）。
//!
//! - 要求已登录且 device_id 非空（空 id 不再兜底放行）；
//! - device_id 按 machine_guid 反查 `terminals`，要求设备已登记、state bit0
//!   （核实异常）未置位；
//! - 0 号（PANGU）是万物起源、移交前的初始拥有人，放行（own=0 阶段）；
//! - 其余登录者要求 `terminals.owner == 登录 uid`（十进制串比对），即设备
//!   归属与上传者一致。移交模块实现后，own 从 0 号转到真实拥有人，此校验
//!   即对真实拥有者生效。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{IdKind, ServerMsg, WireBlock};
use a11::terminal::STATE_ABNORMAL;
use a11::util::{guid_text_to_blob, to_wire};

use crate::state::{AppState, Session};

/// 当前链表（服务器中转库 res schema）。每块一行，整条 WireBlock JSON 存储。
const CHAIN_TABLE: &str = "hr_chain";
/// 历史表：全量包（start=0）到达时，当前链整表搬入此处，历史不丢。
const HISTORY_TABLE: &str = "hr_chain_history";

/// 幂等建链表（服务器自己的中转资源，不属于盘古身份库结构）。
fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS res.{CHAIN_TABLE} (\
             seq INTEGER PRIMARY KEY AUTOINCREMENT,\
             start TEXT NOT NULL,\
             end TEXT NOT NULL,\
             block TEXT NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             uploader TEXT NOT NULL DEFAULT '',\
             created_at INTEGER NOT NULL\
         );\
         CREATE TABLE IF NOT EXISTS res.{HISTORY_TABLE} (\
             seq INTEGER NOT NULL,\
             start TEXT NOT NULL,\
             end TEXT NOT NULL,\
             block TEXT NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             uploader TEXT NOT NULL DEFAULT '',\
             created_at INTEGER NOT NULL,\
             archived_at INTEGER NOT NULL\
         );"
    ))?;
    Ok(())
}

/// 设备线核验：`device_id(machine_guid) → terminals(id, owner, state)`。
///
/// 登录写权与匿名盘古通道共用的底层核验：
/// - device_id 非空（不再兜底放行）；
/// - machine_guid 已登记（BLOB(16) 存储）；
/// - state bit0（核实异常 / 锚点漂移）未置位——异常设备一律不可写。
pub(crate) fn recognized_device(
    db: &rusqlite::Connection,
    device_id: &str,
) -> Result<(i64, i64, i64)> {
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    let hit: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT id, owner, state FROM terminals WHERE machine_guid=?1",
            params![guid_text_to_blob(device_id.trim())],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
        )
        .ok();
    let (tid, owner, state_bits) = match hit {
        Some(v) => v,
        None => return Err(anyhow!("设备未认可：machine_guid 未登记")),
    };
    if state_bits & STATE_ABNORMAL != 0 {
        return Err(anyhow!("设备未认可：核实异常（terminal={tid}）"));
    }
    Ok((tid, owner, state_bits))
}

/// 校验写权：**资源拥有人 + 其名下唯一设备**才可上传（2026-12-06 统一）。
///
/// 链路（唯一一条，不再有第二套判定）：
/// `资源(scope) → main.resources.owner_id → 该 owner 名下唯一设备 → 与请求 device 比对`。
///
/// - 设备必须已登记且非核实异常（[`recognized_device`]）；
/// - 资源 owner = 0（PANGU，建库阶段）时放行登录者，但 device_id 仍不可为空；
/// - 资源 owner 是服务器（`IdKind::Server`）时拒绝客户端写——服务器写自己的库，
///   不走这条链路；
/// - owner 必须等于登录者，且 owner 名下设备必须唯一（多台则路由不唯一，拒绝）。
/// - `block_readers` 的 own 行**不再参与判权**（它只是投递名单）。
///
/// 返回上传者（登录 uid，线上十进制串）供审计使用。
pub(crate) fn check_write_auth(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    scope: &str,
) -> Result<String> {
    let me = session.current_uid()?; // 未登录不可写
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }

    let owner = crate::api_resource::resource_owner(state, scope)?.unwrap_or(0);
    // 建库阶段：三类资源 own 仍挂 0 号（PANGU），要求登录即可写。
    if owner == 0 {
        return Ok(me);
    }
    if ((owner >> 48) & 0x3FFF) as u16 == IdKind::Server.to_u16() {
        return Err(anyhow!("该资源由服务器拥有，客户端不可写"));
    }
    let owner_wire = to_wire(owner);
    if owner_wire != me {
        return Err(anyhow!(
            "你不是该资源的拥有者（scope={scope}，owner={owner_wire}，login={me}）"
        ));
    }

    let (tid, dev_owner, _state_bits) = {
        let db = state.db.lock().unwrap();
        recognized_device(&db, device_id)?
    };
    if dev_owner != owner {
        return Err(anyhow!(
            "设备不属于资源拥有人（terminal={tid}，设备 owner={}，资源 owner={owner_wire})",
            to_wire(dev_owner)
        ));
    }
    let devices: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM main.terminals WHERE owner=?1", params![owner], |r| {
            r.get(0)
        })?
    };
    if devices != 1 {
        return Err(anyhow!(
            "资源拥有人名下需唯一设备（当前 {devices} 台），请先在资产库整理后再写"
        ));
    }
    Ok(me)
}

/// 上传一个压缩块。start="0" 是全量包：当前链整表转历史，以此为新链起点。
pub(crate) fn push_hr_block(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let uploader = check_write_auth(state, session, device_id, crate::api_resource::SCOPE_HR)?;
    ensure_tables(state)?;

    let is_full = block.id == "0";
    let payload = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    let count = block.changes.len();

    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    if is_full {
        // 清缓存转历史：当前链整表搬迁，历史不丢。
        tx.execute(
            &format!(
                "INSERT INTO res.{HISTORY_TABLE} \
                 (seq,start,end,block,device_id,uploader,created_at,archived_at) \
                 SELECT seq,start,end,block,device_id,uploader,created_at,?1 \
                 FROM res.{CHAIN_TABLE}"
            ),
            params![now],
        )?;
        tx.execute(&format!("DELETE FROM res.{CHAIN_TABLE}"), [])?;
    }
    tx.execute(
        &format!(
            "INSERT INTO res.{CHAIN_TABLE} (start,end,block,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)"
        ),
        params![block.id, block.end, payload, device_id, uploader, now],
    )?;
    tx.commit()?;
    drop(db);

    state.audit(
        "hr_block_push",
        &uploader,
        &format!(
            "start={} end={} count={} device={} full={}",
            block.id, block.end, count, device_id, is_full
        ),
    );

    Ok(vec![ServerMsg::HrBlockPushed {
        start: block.id.clone(),
        end: block.end.clone(),
        count,
        archived: is_full,
    }])
}

/// 逐块拉取。`since` 为空从链头开始；返回按 seq 升序的块。
pub(crate) fn pull_hr_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?; // 读者需登录
    ensure_tables(state)?;
    let cursor: i64 = if since.is_empty() { 0 } else { since.parse().unwrap_or(0) };
    let take = (limit.clamp(1, 200) + 1) as i64;
    let rows: Vec<(i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(&format!(
            "SELECT seq, block FROM res.{CHAIN_TABLE} WHERE seq > ?1 ORDER BY seq LIMIT ?2"
        ))?;
        stmt.query_map(params![cursor, take], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = rows.len() > limit.clamp(1, 200);
    let blocks = rows
        .into_iter()
        .take(limit.clamp(1, 200))
        .filter_map(|(_, json)| serde_json::from_str::<WireBlock>(&json).ok())
        .collect();
    Ok(vec![ServerMsg::HrBlocks { blocks, has_more }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::WireChange;

    fn sample_block(id: &str) -> WireBlock {
        WireBlock {
            id: id.to_string(),
            end: "999".to_string(),
            changes: vec![WireChange {
                op: 2,
                resource: "1125899906842700".to_string(),
                payload: "e30=".to_string(),
            }],
        }
    }

    #[test]
    fn is_full_detection() {
        assert_eq!("0", "0");
        let full = sample_block("0");
        let incr = sample_block("100");
        assert!(full.id == "0");
        assert!(incr.id != "0");
    }
}
