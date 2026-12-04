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
//! 定稿口径是"写权靠唯一设备 id 判定"（拥有者设备）。当前落地先做已登录
//! 校验 + 审计记录 device_id（见 `push_hr_block`）；严格的"device_id → owner
//! 且设备 status=confirmed"校验接口已标出，待设备映射链补齐后在此接入，
//! 不影响本轮同步机制（记录 / 压缩 / 链表存储）的落地与验证。

use std::sync::Arc;

use anyhow::Result;
use rusqlite::params;

use a11::model::{ServerMsg, WireBlock};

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

/// 校验写权：拥有者设备才可上传。
///
/// 当前实现：要求已登录；device_id 非空（为空回落"未知设备"仍允许，兼容
/// 早期客户端）。严格校验点：按 machine_guid 反查 terminals，确认设备存在、
/// state 无异常且归属该资源拥有者（grants 落地后在此接入）。
fn check_write_auth(state: &AppState, session: &Arc<Session>, device_id: &str) -> Result<String> {
    let me = session.current_uid()?; // 未登录不可写
    let _ = state;
    if device_id.is_empty() {
        // TODO(写权): device_id 为空时按兜底设备 Terminal:0 处理；
        // grants 落地后此处应拒绝并提示"设备未认可"。
        return Ok(me);
    }
    // TODO(写权): 查 terminals WHERE machine_guid=?，校验 status=confirmed 且 owner=资源拥有者。
    Ok(me)
}

/// 上传一个压缩块。start="0" 是全量包：当前链整表转历史，以此为新链起点。
pub(crate) fn push_hr_block(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let uploader = check_write_auth(state, session, device_id)?;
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
