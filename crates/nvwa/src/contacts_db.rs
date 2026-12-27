//! 通讯录本地副本库（离线查看用）。
//!
//! # 定位
//!
//! 通讯录（users / departments / department_members）默认全员可读、无需权限控制，
//! 是「断网也能查看」的第一批数据。本模块维护一份**独立于A11服务资源调度中心**的只读副本：
//!
//! - 在线时：`bridge_cmd` 转发 `login` / `resume` 的响应里带 `ready` 事件，
//!   由 [`cache_response`] 嗅探并把 me/users/departments 整份替换进本地库；
//! - 断网时：`offline_ready` 把本地副本还原成与在线一致的 `ready` JSON，
//!   前端据此进入工作台，通讯录照常渲染（消息/写操作仍走桥，离线不可用）。
//!
//! 副本库用 exe 同目录的 `a11_contacts.db`，绿色便携，与 `nvwa_settings.json`
//! / `nvwa_grant.json` 同策略。换服务器时 server_url 不匹配则副本作废，需重新在线登录。
//!
//! 这里只存通讯录，不碰 `a11_center.db`（A11服务资源调度中心由盘古建、A11服务读写）。

use a11::rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

const DB_FILE: &str = "a11_contacts.db";

/// 一份通讯录快照。字段直接用线上 `ready` 事件的值（UserView / DepartmentView 的
/// JSON 形态），不引入领域类型，保证「在线下发什么、离线就还原什么」。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContactSnapshot {
    pub me: Value,
    pub users: Vec<Value>,
    pub departments: Vec<Value>,
}

/// 副本库路径：与 exe 同目录（绿色便携）。
pub fn path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(exe
        .parent()
        .ok_or_else(|| "无法定位程序目录".to_string())?
        .join(DB_FILE))
}

/// 从一次 `/api/cmd` 响应串里提取 `ready` 事件中的通讯录。
/// 只认成功响应；没有 ready（如 logout、idcard_query）返回 None。
pub fn extract_ready(raw: &str) -> Option<ContactSnapshot> {
    let root: Value = serde_json::from_str(raw).ok()?;
    if root.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let responses = root.get("responses")?.as_array()?;
    for r in responses {
        if r.get("evt").and_then(|v| v.as_str()) != Some("ready") {
            continue;
        }
        let me = r.get("me")?.clone();
        let users = r.get("users")?.as_array()?.clone();
        let departments = r
            .get("departments")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        return Some(ContactSnapshot {
            me,
            users,
            departments,
        });
    }
    None
}

/// 建表（幂等）。四张表：元数据 + 用户 + 部门 + 部门成员。
fn ensure_schema(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS c_meta (
             key TEXT PRIMARY KEY, value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS c_user (
             id TEXT PRIMARY KEY, data TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS c_dept (
             id TEXT PRIMARY KEY, data TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS c_dept_member (
             dept_id TEXT NOT NULL, user_id TEXT NOT NULL,
             PRIMARY KEY (dept_id, user_id)
         );",
    )
    .map_err(|e| e.to_string())
}

/// 整份替换副本（单事务，宁缺勿脏）。`server_url` 与 `saved_at` 写入元数据，
/// 供读取时校验是否同一服务器。
pub fn replace(
    conn: &mut Connection,
    snap: &ContactSnapshot,
    server_url: &str,
    saved_at: i64,
) -> Result<(), String> {
    ensure_schema(conn)?;
    let tx = conn.transaction().map_err(|e| e.to_string())?;
    tx.execute_batch("DELETE FROM c_user; DELETE FROM c_dept; DELETE FROM c_dept_member; DELETE FROM c_meta;")
        .map_err(|e| e.to_string())?;
    {
        let mut ins = tx
            .prepare("INSERT INTO c_user (id, data) VALUES (?1, ?2)")
            .map_err(|e| e.to_string())?;
        for u in &snap.users {
            let id = u.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let data = serde_json::to_string(u).map_err(|e| e.to_string())?;
            ins.execute(params![id, data]).map_err(|e| e.to_string())?;
        }
    }
    {
        let mut ins = tx
            .prepare("INSERT INTO c_dept (id, data) VALUES (?1, ?2)")
            .map_err(|e| e.to_string())?;
        for d in &snap.departments {
            let id = d.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let data = serde_json::to_string(d).map_err(|e| e.to_string())?;
            ins.execute(params![id, data]).map_err(|e| e.to_string())?;
            let members = d.get("members").and_then(|v| v.as_array());
            if let Some(members) = members {
                let mut mi = tx
                    .prepare("INSERT OR IGNORE INTO c_dept_member (dept_id, user_id) VALUES (?1, ?2)")
                    .map_err(|e| e.to_string())?;
                for m in members {
                    if let Some(uid) = m.as_str() {
                        mi.execute(params![id, uid]).map_err(|e| e.to_string())?;
                    }
                }
            }
        }
    }
    {
        let mut ins = tx
            .prepare("INSERT INTO c_meta (key, value) VALUES (?1, ?2)")
            .map_err(|e| e.to_string())?;
        let me = serde_json::to_string(&snap.me).map_err(|e| e.to_string())?;
        ins.execute(params!["me", me]).map_err(|e| e.to_string())?;
        ins.execute(params!["server_url", server_url])
            .map_err(|e| e.to_string())?;
        ins.execute(params!["saved_at", saved_at.to_string()])
            .map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())
}

/// 读取副本。`expect_server_url` 与缓存时的地址不一致则返回 None（作废）。
pub fn load(conn: &Connection, expect_server_url: &str) -> Result<Option<ContactSnapshot>, String> {
    if !table_exists(conn, "c_meta")? {
        return Ok(None);
    }
    let cached: String = match conn.query_row(
        "SELECT value FROM c_meta WHERE key='server_url'",
        [],
        |r| r.get(0),
    ) {
        Ok(v) => v,
        Err(a11::rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if cached != expect_server_url {
        return Ok(None); // 换了服务器，旧副本作废
    }
    let me: String = conn
        .query_row("SELECT value FROM c_meta WHERE key='me'", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let read = |sql: &str| -> Result<Vec<Value>, String> {
        let mut stmt = conn.prepare(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            let data = row.map_err(|e| e.to_string())?;
            out.push(serde_json::from_str(&data).map_err(|e| e.to_string())?);
        }
        Ok(out)
    };
    Ok(Some(ContactSnapshot {
        me: serde_json::from_str(&me).map_err(|e| e.to_string())?,
        users: read("SELECT data FROM c_user ORDER BY id")?,
        departments: read("SELECT data FROM c_dept ORDER BY id")?,
    }))
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, String> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1")
        .map_err(|e| e.to_string())?;
    let found = stmt
        .exists(params![name])
        .map_err(|e| e.to_string())?;
    Ok(found)
}

/// 嗅探响应并落盘：含 ready 则返回 Ok(true) 并整份刷新本地副本。
/// 失败只回报错误，由调用方记日志、绝不影响在线响应。
pub fn cache_response(raw: &str, server_url: &str) -> Result<bool, String> {
    let Some(snap) = extract_ready(raw) else {
        return Ok(false);
    };
    let mut conn = Connection::open(path()?).map_err(|e| e.to_string())?;
    let now = a11::util::datetime_i64();
    replace(&mut conn, &snap, server_url, now)?;
    Ok(true)
}

/// 把副本还原成与在线一致的 `ready` 响应串，供前端 `dispatchResponses` 直接消费。
/// 会话列表留空：离线只保证通讯录查看，消息历史不在本轮下发范围。
pub fn to_ready_json(snap: &ContactSnapshot) -> String {
    let ready = serde_json::json!({
        "evt": "ready",
        "me": snap.me,
        "users": snap.users,
        "departments": snap.departments,
        "conversations": []
    });
    serde_json::json!({ "ok": true, "responses": [ready] }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_ready() -> String {
        json!({
            "ok": true,
            "responses": [
                { "evt": "ok", "message": "logged" },
                {
                    "evt": "ready",
                    "me": { "id": "1", "name": "我", "phone": "138", "email": "", "online": true },
                    "users": [
                        { "id": "1", "name": "我", "phone": "138", "email": "", "online": true },
                        { "id": "2", "name": "张三", "phone": "139", "email": "", "online": false }
                    ],
                    "departments": [
                        { "id": "10", "name": "技术部", "parent_id": "1125899906842624", "members": ["1", "2"] }
                    ],
                    "conversations": []
                }
            ]
        })
        .to_string()
    }

    #[test]
    fn extract_ready_picks_snapshot() {
        let snap = extract_ready(&sample_ready()).unwrap();
        assert_eq!(snap.users.len(), 2);
        assert_eq!(snap.departments.len(), 1);
        assert_eq!(snap.me["id"], "1");
    }

    #[test]
    fn extract_ready_ignores_other_responses() {
        let raw = json!({"ok": true, "responses": [{"evt":"ok","message":"hi"}]}).to_string();
        assert!(extract_ready(&raw).is_none());
    }

    #[test]
    fn extract_ready_rejects_failed_response() {
        let raw = json!({"ok": false, "error": "nope"}).to_string();
        assert!(extract_ready(&raw).is_none());
    }

    #[test]
    fn replace_then_load_roundtrip() {
        let mut conn = Connection::open_in_memory().unwrap();
        let snap = extract_ready(&sample_ready()).unwrap();
        replace(&mut conn, &snap, "https://a:42024", 1234).unwrap();
        let got = load(&conn, "https://a:42024").unwrap().unwrap();
        assert_eq!(got, snap);

        // 部门成员独立表也写进去了
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM c_dept_member", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn load_rejects_other_server() {
        let mut conn = Connection::open_in_memory().unwrap();
        let snap = extract_ready(&sample_ready()).unwrap();
        replace(&mut conn, &snap, "https://a:42024", 1234).unwrap();
        assert!(load(&conn, "https://b:42024").unwrap().is_none());
    }

    #[test]
    fn load_empty_db_is_none() {
        let conn = Connection::open_in_memory().unwrap();
        assert!(load(&conn, "https://a:42024").unwrap().is_none());
    }

    #[test]
    fn to_ready_json_is_consumable() {
        let snap = extract_ready(&sample_ready()).unwrap();
        let raw = to_ready_json(&snap);
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["responses"][0]["evt"], "ready");
        assert_eq!(v["responses"][0]["users"].as_array().unwrap().len(), 2);
        // 再喂回 extract_ready，能完整还原（幂等闭环）
        assert_eq!(extract_ready(&raw).unwrap(), snap);
    }
}
