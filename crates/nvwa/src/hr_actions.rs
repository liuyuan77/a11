//! 人事编辑动作的本地待上传队列。
//!
//! # 触发模型（用户 2026-12-02 定调）
//!
//! - **编辑时**：HR 在内部页面每做一个动作（增/改/删/标记），调 `stage_action`
//!   往本地队列追加一条增量记录；不联网、不上传。
//! - **点保存时**：调 `flush`，把队列里这段时间的动作用 `a11::hr_sync`
//!   按资源 id 压缩成一个增量包（`normalize_changes` 同 id 后者覆盖），经 Rust 桥上传。
//!   上传成功才清空队列；失败保留，下次可重试。
//!
//! 队列存 exe 同目录 `a11_hr_actions.db`（绿色便携，独立于通讯录副本库
//! 与服务端身份库）。写权设备 id 由调用方从本机指纹取 machine_guid 传入。

use std::path::PathBuf;

use a11::rusqlite::{params, Connection};
use a11::hr_sync::{actions_to_changes, fields, HrAction};
use a11::model::ChangeOp;
use serde_json::Value;

const DB_FILE: &str = "a11_hr_actions.db";

/// 队列库路径：与 exe 同目录。
pub fn path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe
        .parent()
        .ok_or_else(|| "无法定位程序目录".to_string())?
        .join(DB_FILE))
}

fn open() -> Result<Connection, String> {
    let conn = Connection::open(path()?).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS pending_action (\
             seq INTEGER PRIMARY KEY AUTOINCREMENT,\
             op INTEGER NOT NULL,\
             resource TEXT NOT NULL,\
             fields_json TEXT NOT NULL DEFAULT '{}',\
             created_at INTEGER NOT NULL\
         );",
    )
    .map_err(|e| e.to_string())?;
    Ok(conn)
}

/// 暂存一条编辑动作。op 用数字（1 增 / 2 改 / 3 删 / 4 标记）。
pub fn stage(op_num: u8, resource: &str, fields_value: &str) -> Result<(), String> {
    let op = ChangeOp::from_u8(op_num).ok_or_else(|| format!("非法操作码：{op_num}"))?;
    // 删/标记可不带整行；增/改必须有对象载荷。
    let fv: Value = if fields_value.trim().is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(fields_value).map_err(|e| format!("字段 JSON 非法：{e}"))?
    };
    let _ = fields(fv.clone())?; // 增/改要求是对象
    let now = a11::util::datetime_i64();
    let conn = open()?;
    conn.execute(
        "INSERT INTO pending_action (op, resource, fields_json, created_at) VALUES (?1,?2,?3,?4)",
        params![op.as_u8(), resource, serde_json::to_string(&fv).unwrap_or_default(), now],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// 待上传动作数。
pub fn pending_count() -> Result<usize, String> {
    let conn = open()?;
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM pending_action", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    Ok(n as usize)
}

/// 读出全部待上传动作，按 seq 升序。返回 (op, resource, fields_json)。
fn drain_rows(conn: &Connection) -> Result<Vec<(u8, String, String)>, String> {
    let mut stmt = conn
        .prepare("SELECT op, resource, fields_json FROM pending_action ORDER BY seq ASC")
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u8,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok(rows)
}

/// 把队列压缩成一个待上传增量包（不发送、不清队列）。
///
/// `start` / `next_id` 为增量包区间坐标：start 用首动作时的游标（这里统一用 "0" 之外
/// 的时间戳），next_id 用压缩后的增量包最大资源 id，交给调用方决定。返回 (SystemDelta, 压缩后条数)。
pub fn compress_pending() -> Result<(a11::model::SystemDelta, usize), String> {
    let conn = open()?;
    let rows = drain_rows(&conn)?;
    if rows.is_empty() {
        return Err("没有待保存的编辑动作".to_string());
    }
    let mut actions = Vec::with_capacity(rows.len());
    for (op, resource, fields_json) in &rows {
        let fv: Value = serde_json::from_str(fields_json).map_err(|e| e.to_string())?;
        let fmap = fields(fv)?;
        actions.push(HrAction { op: ChangeOp::from_u8(*op).unwrap(), resource: resource.clone(), fields: fmap });
    }
    // 区间坐标：start = 队列最小 seq 对应的时间不可得，这里用 "0" 保留给全量包；
    // 增量包 start 用当前时间，next_id 用 start 后 +1（增量包坐标只作单调标识，链序另由服务端 seq 维护）。
    let now = a11::util::datetime_i64();
    let start = now.to_string();
    let next_id = (now + 1).to_string();
    let count = actions.len();
    let block = actions_to_changes(&actions, &start, &next_id)?;
    Ok((block, count))
}

/// 上传成功后清空已上传动作（按当前全部清空；上传与清空在同一调用方串行完成）。
pub fn clear() -> Result<(), String> {
    let conn = open()?;
    conn.execute_batch("DELETE FROM pending_action;")
        .map_err(|e| e.to_string())
}

/// 纯函数：把一行 action 编码测试用（供无 GUI 环境验证压缩语义）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_op_roundtrip() {
        for n in 1..=4u8 {
            assert!(ChangeOp::from_u8(n).is_some());
        }
        assert!(ChangeOp::from_u8(0).is_none());
    }
}
