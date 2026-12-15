//! 客户端内容本地库：接收盘古定向下发的人事 / IT 内容，落本地并投影成可读表。
//!
//! # 为什么客户端要有一份
//!
//! 用户 2026-12-07 定调：内容「必须落到客户端本地」。服务器只负责「等目标设备
//! 出现再放行」，真正收到东西的是这台机器——断网后仍要能看，所以落地不是缓存，
//! 是副本。
//!
//! # 表与游标
//!
//! - `blocks`：原样存线上增量包（resource_id 锚点 + 增量包 id 主键），保留原文，投影可重建；
//! - `cursors`：每个锚点资源的最后链序号。**定向增量包会让序号跳号**，游标只能由服务端
//!   回传（`HrDeltas.cursor`），不能自己数增量包个数；
//! - `hr_person` / `it_device`：投影表，界面直接读这两张，不解析 JSON。
//!
//! 去 scope 后分区键统一为广义资源锚点 i64（HR/IT），与服务端 `chain.deltas.resource_id`
//! 同一维度；scope 字符串彻底退场。
//!
//! # 落库节奏
//!
//! 登录成功（收到 `ready`）后由前端拉增量包 → 交 [`save_blocks`] 落本地 → 前端回执
//! `ack_dispatch` 办结流程。离线版（内部页）才有壳可写；外链网页版不落库。

use a11::rusqlite::{params, Connection};
use a11::model::{RESOURCE_ID_HR, RESOURCE_ID_IT};
use serde_json::Value;
use std::path::PathBuf;

const DB_FILE: &str = "a11_content.db";

/// 人事 / IT 两类内容的锚点 i64（去 scope 后统一按它分区）。
const RES_HR: i64 = RESOURCE_ID_HR.as_i64();
const RES_IT: i64 = RESOURCE_ID_IT.as_i64();

/// 本地内容库路径：与 exe 同目录（绿色便携，与 a11_contacts.db 同策略）。
pub fn path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe
        .parent()
        .ok_or_else(|| "无法定位程序目录".to_string())?
        .join(DB_FILE))
}

fn open() -> Result<Connection, String> {
    let p = path()?;
    let conn = Connection::open(&p).map_err(|e| format!("打开内容库失败：{e}"))?;
    ensure_schema(&conn)?;
    Ok(conn)
}

fn ensure_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks (
             resource_id INTEGER NOT NULL,
             block_id TEXT NOT NULL,
             block TEXT NOT NULL,
             received_at INTEGER NOT NULL,
             PRIMARY KEY (resource_id, block_id)
         );
         CREATE TABLE IF NOT EXISTS cursors (
             resource_id INTEGER PRIMARY KEY,
             last_seq INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS hr_person (
             user_id TEXT PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             dept TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT NOT NULL DEFAULT '',
             raw TEXT NOT NULL DEFAULT '',
             updated_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS it_device (
             terminal_id TEXT PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             owner TEXT NOT NULL DEFAULT '',
             asset_no TEXT NOT NULL DEFAULT '',
             location TEXT NOT NULL DEFAULT '',
             raw TEXT NOT NULL DEFAULT '',
             updated_at INTEGER NOT NULL DEFAULT 0
         );",
    )
    .map_err(|e| e.to_string())
}

/// 当前锚点资源的本地游标（链序号，十进制串）。没有则空串。
pub fn cursor(resource_id: i64) -> Result<String, String> {
    let conn = open()?;
    let v: Option<i64> = conn
        .query_row(
            "SELECT last_seq FROM cursors WHERE resource_id=?1",
            params![resource_id],
            |r| r.get(0),
        )
        .ok();
    Ok(v.map(|n| n.to_string()).unwrap_or_default())
}

/// 落一批增量包：存原文 + 推进游标 + 重建投影（单事务，宁缺勿脏）。
///
/// `cursor` 是服务端回传的本次最后链序号；为空表示这批没有新的增量包，只更新投影。
pub fn save_blocks(resource_id: i64, blocks: &[Value], cursor: &str) -> Result<usize, String> {
    let mut conn = open()?;
    save_blocks_conn(&mut conn, resource_id, blocks, cursor)
}

/// 落库核心（脱离 exe 路径，单测直接给临时库）。
fn save_blocks_conn(
    conn: &mut Connection,
    resource_id: i64,
    blocks: &[Value],
    cursor: &str,
) -> Result<usize, String> {
    if resource_id != RES_HR && resource_id != RES_IT {
        return Err(format!("未知内容锚点：resource_id={resource_id}"));
    }
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    let now = a11::util::datetime_i64();
    let mut n = 0usize;
    for b in blocks {
        let id = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if id.is_empty() {
            continue;
        }
        tx.execute(
            "INSERT OR REPLACE INTO blocks (resource_id,block_id,block,received_at) VALUES (?1,?2,?3,?4)",
            params![resource_id, id, b.to_string(), now],
        )
        .map_err(|e| e.to_string())?;
        n += 1;
        project_block(&tx, resource_id, b, now)?;
    }
    if let Ok(seq) = cursor.parse::<i64>() {
        tx.execute(
            "INSERT INTO cursors (resource_id,last_seq) VALUES (?1,?2) \
             ON CONFLICT(resource_id) DO UPDATE SET last_seq=excluded.last_seq",
            params![resource_id, seq],
        )
        .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    Ok(n)
}

/// 一个增量包 → 投影：人事进 `hr_person`，设备进 `it_device`；不认识的内容只存原文。
fn project_block(
    tx: &Connection,
    resource_id: i64,
    block: &Value,
    now: i64,
) -> Result<(), String> {
    // payload 是不透明文本：发方塞 Vec<RawChange> 的 JSON，字节为数字数组；
    // 本层按该约定解出每条资产行。web 增量包本身不展开 changes。
    let Some(raw) = block.get("payload").and_then(|p| p.as_str()) else {
        return Ok(());
    };
    let changes: Vec<Value> = match serde_json::from_str(raw) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };
    for ch in changes {
        let bytes: Vec<u8> = ch
            .get("payload")
            .and_then(|p| p.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_u64().map(|n| n as u8)).collect())
            .unwrap_or_default();
        let Some(doc) = decode_payload(&bytes) else { continue };
        let kind = doc.get("kind").and_then(|k| k.as_str()).unwrap_or("");
        match (resource_id, kind) {
            (RES_HR, "user") => {
                let u = doc.get("user").cloned().unwrap_or(Value::Null);
                let id = json_text(&u, "id");
                if id.is_empty() {
                    continue;
                }
                let dept = doc
                    .get("departments")
                    .and_then(|d| d.as_array())
                    .and_then(|a| a.first())
                    .map(|d| json_text(d, "name"))
                    .unwrap_or_default();
                tx.execute(
                    "INSERT OR REPLACE INTO hr_person \
                     (user_id,name,dept,phone,email,raw,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        id,
                        json_text(&u, "name"),
                        dept,
                        json_text(&u, "phone"),
                        json_text(&u, "email"),
                        doc.to_string(),
                        now
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            (RES_IT, "asset") => {
                let t = doc.get("terminal").cloned().unwrap_or(Value::Null);
                let id = json_text(&t, "id");
                if id.is_empty() {
                    continue;
                }
                let a = doc.get("asset").cloned().unwrap_or(Value::Null);
                tx.execute(
                    "INSERT OR REPLACE INTO it_device \
                     (terminal_id,name,owner,asset_no,location,raw,updated_at) \
                     VALUES (?1,?2,?3,?4,?5,?6,?7)",
                    params![
                        id,
                        json_text(&t, "brand_model"),
                        json_text(&t, "owner"),
                        json_text(&a, "asset_no"),
                        json_text(&a, "location"),
                        doc.to_string(),
                        now
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn decode_payload(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

fn json_text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// 读本地投影（界面/离线用）。
pub fn load_content(resource_id: i64) -> Result<Vec<Value>, String> {
    let conn = open()?;
    load_content_conn(&conn, resource_id)
}

fn load_content_conn(conn: &Connection, resource_id: i64) -> Result<Vec<Value>, String> {
    let sql = match resource_id {
        RES_HR => "SELECT user_id,name,dept,phone,email,updated_at FROM hr_person ORDER BY user_id",
        RES_IT => "SELECT terminal_id,name,owner,asset_no,location,updated_at FROM it_device ORDER BY terminal_id",
        other => return Err(format!("未知内容锚点：resource_id={other}")),
    };
    let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let mut map = serde_json::Map::new();
        for (i, name) in cols.iter().enumerate() {
            let v = match row.get_ref(i).map_err(|e| e.to_string())? {
                a11::rusqlite::types::ValueRef::Null => Value::Null,
                a11::rusqlite::types::ValueRef::Integer(n) => Value::from(n),
                a11::rusqlite::types::ValueRef::Real(f) => Value::from(f),
                a11::rusqlite::types::ValueRef::Text(b) => {
                    Value::from(String::from_utf8_lossy(b).to_string())
                }
                a11::rusqlite::types::ValueRef::Blob(b) => {
                    Value::from(String::from_utf8_lossy(b).to_string())
                }
            };
            map.insert(name.clone(), v);
        }
        out.push(Value::Object(map));
    }
    Ok(out)
}

/// 本地内容概览：两类锚点资源的条数与游标（界面显示「已收到什么」）。
pub fn stats() -> Result<Value, String> {
    let conn = open()?;
    let people: i64 = conn
        .query_row("SELECT COUNT(*) FROM hr_person", [], |r| r.get(0))
        .unwrap_or(0);
    let devices: i64 = conn
        .query_row("SELECT COUNT(*) FROM it_device", [], |r| r.get(0))
        .unwrap_or(0);
    let hr_cur: Option<i64> = conn
        .query_row(
            "SELECT last_seq FROM cursors WHERE resource_id=?1",
            params![RES_HR],
            |r| r.get(0),
        )
        .ok();
    let it_cur: Option<i64> = conn
        .query_row(
            "SELECT last_seq FROM cursors WHERE resource_id=?1",
            params![RES_IT],
            |r| r.get(0),
        )
        .ok();
    Ok(serde_json::json!({
        "people": people,
        "devices": devices,
        "hr_cursor": hr_cur.unwrap_or(0).to_string(),
        "it_cursor": it_cur.unwrap_or(0).to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        ensure_schema(&c).unwrap();
        c
    }

    fn block(id: i64, payload: Value) -> Value {
        // payload 是 Vec<RawChange> 的 JSON 文本，字节为数字数组（web 增量包原样透传）
        let raw = serde_json::json!([{
            "op": 2,
            "payload": payload.to_string().as_bytes().to_vec()
        }]);
        serde_json::json!({
            "resource_id": "AAAAAAAAAAA=",
            "id": id.to_string(),
            "next_id": (id + 1).to_string(),
            "payload": raw.to_string()
        })
    }

    #[test]
    fn hr_block_lands_into_person_table() {
        let mut c = mem();
        let doc = serde_json::json!({
            "kind": "user",
            "user": {"id": 100, "name": "张三", "phone": "138", "email": "z@corp.cn"},
            "departments": [{"id": 5, "name": "IT部"}],
            "staff": {"position": "工程师"}
        });
        let n = save_blocks_conn(&mut c, RES_HR, &[block(1_700_000_000_000, doc)], "7").unwrap();
        assert_eq!(n, 1);
        let rows = load_content_conn(&c, RES_HR).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "张三");
        assert_eq!(rows[0]["dept"], "IT部");
        // 游标按服务端回传的序号记，不靠增量包数
        let cur: i64 = c
            .query_row(
                "SELECT last_seq FROM cursors WHERE resource_id=?1",
                params![RES_HR],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cur, 7);
    }

    #[test]
    fn it_block_lands_into_device_table() {
        let mut c = mem();
        let doc = serde_json::json!({
            "kind": "asset",
            "terminal": {"id": 5001, "brand_model": "Dell OptiPlex", "owner": 100},
            "asset": {"asset_no": "A-001", "location": "3楼"}
        });
        save_blocks_conn(&mut c, RES_IT, &[block(1_700_000_000_001, doc)], "9").unwrap();
        let rows = load_content_conn(&c, RES_IT).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "Dell OptiPlex");
        assert_eq!(rows[0]["asset_no"], "A-001");
        assert_eq!(rows[0]["location"], "3楼");
    }

    #[test]
    fn replay_is_idempotent_and_unknown_scope_rejected() {
        let mut c = mem();
        let doc = serde_json::json!({"kind": "user", "user": {"id": 100, "name": "张三"}});
        let b = block(1_700_000_000_000, doc);
        save_blocks_conn(&mut c, RES_HR, std::slice::from_ref(&b), "7").unwrap();
        save_blocks_conn(&mut c, RES_HR, &[b], "7").unwrap();
        assert_eq!(load_content_conn(&c, RES_HR).unwrap().len(), 1, "重复落同一个增量包不重复计数");
        // 未登记的锚点（信息库）应拒绝
        assert!(save_blocks_conn(&mut c, a11::model::RESOURCE_ID_INFO.as_i64(), &[], "1").is_err());
    }
}
