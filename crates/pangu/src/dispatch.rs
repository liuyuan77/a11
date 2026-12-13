//! 盘古定向分发：把人/设备内容打包成增量块，指定给某个人，上传服务器等其设备出现。
//!
//! # 数据从哪来
//!
//! 盘古本地就是源库：`a11_hr.db`（hr schema：users / departments / department_members
//! / hr_staff）与 `a11_it.db`（res schema：terminals / it_assets）。界面列出这些人/设备，
//! 勾选后被指定的人收到的是**完整记录**（含档案/资产明细），而不是一个 id。
//!
//! # 为什么用「行 → JSON 全列」而不是固定字段
//!
//! 人事档案 30 多列、终端 25 列，固定字段表一改就漏。这里用
//! `pragma_table_info` 拿列名 + `SELECT *` 逐列转 JSON——源库加列，分发自动带上，
//! 客户端落本地也是「收到什么存什么」，不依赖两端各维护一份字段清单。
//!
//! # 上传
//!
//! 走业务口 `/api/cmd`：0 号 + **空 device_id**（盘古通道，不参与设备准入），
//! 登录后发 `dispatch_content`。服务器把块存进对应链（只投给目标人）并建流程。

use anyhow::{anyhow, Context, Result};
use a11::rusqlite::types::ValueRef;
use a11::rusqlite::{params, Connection, Params};

use a11::model::{
    block_id_to_wire, payload_to_wire, SystemTimeId, WireDelta, WireChange, RESOURCE_ID_HR,
    RESOURCE_ID_IT,
};

/// 一条可分发的人事记录（界面列表用）。
#[derive(Debug, Clone, PartialEq)]
pub struct HrPerson {
    pub id: i64,
    pub name: String,
    pub dept: String,
    pub has_staff: bool,
}

/// 一台可分发的设备（界面列表用）。
#[derive(Debug, Clone, PartialEq)]
pub struct ItTerminal {
    pub id: i64,
    pub name: String,
    pub owner: i64,
    pub asset: String,
}

/// 读人事库的人（花名册 + 档案是否存在）。
pub fn list_hr_people(hr_db: &str) -> Result<Vec<HrPerson>> {
    let conn = Connection::open(hr_db).with_context(|| format!("打开人事库失败：{hr_db}"))?;
    let has_staff = table_exists(&conn, "main", "hr_staff");
    let sql = if has_staff {
        "SELECT u.id, u.name, \
         COALESCE((SELECT d.name FROM department_members m \
                   JOIN departments d ON d.id=m.dept_id WHERE m.user_id=u.id LIMIT 1), ''), \
         (SELECT COUNT(*) FROM hr_staff s WHERE s.user_id=u.id) \
         FROM users u WHERE u.id NOT IN (0,1) ORDER BY u.id"
    } else {
        "SELECT u.id, u.name, \
         COALESCE((SELECT d.name FROM department_members m \
                   JOIN departments d ON d.id=m.dept_id WHERE m.user_id=u.id LIMIT 1), ''), \
         0 FROM users u WHERE u.id NOT IN (0,1) ORDER BY u.id"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(HrPerson {
                id: r.get(0)?,
                name: r.get(1)?,
                dept: r.get(2)?,
                has_staff: r.get::<_, i64>(3)? > 0,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// 读 IT 源库的设备（台账 + 资产明细是否存在）。
pub fn list_it_terminals(it_db: &str) -> Result<Vec<ItTerminal>> {
    let conn = Connection::open(it_db).with_context(|| format!("打开 IT 库失败：{it_db}"))?;
    let has_assets = table_exists(&conn, "main", "it_assets");
    let sql = if has_assets {
        "SELECT t.id, COALESCE(t.brand_model,''), t.owner, \
         COALESCE((SELECT a.asset_no FROM it_assets a WHERE a.terminal_id=t.id LIMIT 1), '') \
         FROM terminals t ORDER BY t.id"
    } else {
        "SELECT t.id, COALESCE(t.brand_model,''), t.owner, '' FROM terminals t ORDER BY t.id"
    };
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(ItTerminal {
                id: r.get(0)?,
                name: r.get(1)?,
                owner: r.get(2)?,
                asset: r.get(3)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn table_exists(conn: &Connection, schema: &str, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
        params![name],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
        && (schema == "main"
            || conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {schema}.sqlite_master WHERE type='table' AND name=?1"),
                    params![name],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)
                .unwrap_or(false))
}

/// 一条人事记录 → JSON：用户行 + 所属部门（含父级链）+ 档案全列。
fn hr_payload(conn: &Connection, user_id: i64) -> Result<serde_json::Value> {
    let user = row_json(conn, "SELECT * FROM users WHERE id=?1", params![user_id])?
        .ok_or_else(|| anyhow!("人事库里没有这个用户：{user_id}"))?;
    let depts = rows_json(
        conn,
        "SELECT d.* FROM department_members m JOIN departments d ON d.id=m.dept_id \
         WHERE m.user_id=?1 ORDER BY d.id",
        params![user_id],
    )?;
    let staff = if table_exists(conn, "main", "hr_staff") {
        row_json(conn, "SELECT * FROM hr_staff WHERE user_id=?1", params![user_id])?
    } else {
        None
    };
    Ok(serde_json::json!({
        "kind": "user",
        "user": user,
        "departments": depts,
        "staff": staff,
    }))
}

/// 一台设备 → JSON：终端台账行 + 资产明细行（没有资产就只带台账）。
fn it_payload(conn: &Connection, terminal_id: i64) -> Result<serde_json::Value> {
    let terminal = row_json(conn, "SELECT * FROM terminals WHERE id=?1", params![terminal_id])?
        .ok_or_else(|| anyhow!("IT 库里没有这台设备：{terminal_id}"))?;
    let asset = if table_exists(conn, "main", "it_assets") {
        row_json(
            conn,
            "SELECT * FROM it_assets WHERE terminal_id=?1 ORDER BY id DESC LIMIT 1",
            params![terminal_id],
        )?
    } else {
        None
    };
    Ok(serde_json::json!({
        "kind": "asset",
        "terminal": terminal,
        "asset": asset,
    }))
}

/// 把一行查成 JSON（列名 → 值，BLOB 转十六进制串，其余按原生类型）。
fn row_json(conn: &Connection, sql: &str, args: impl Params) -> Result<Option<serde_json::Value>> {
    let mut stmt = conn.prepare(sql)?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(args)?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let mut map = serde_json::Map::new();
    for (i, name) in cols.iter().enumerate() {
        map.insert(name.clone(), value_ref_to_json(row.get_ref(i)?));
    }
    Ok(Some(serde_json::Value::Object(map)))
}

fn rows_json(conn: &Connection, sql: &str, args: impl Params) -> Result<Vec<serde_json::Value>> {
    let mut stmt = conn.prepare(sql)?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(args)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut map = serde_json::Map::new();
        for (i, name) in cols.iter().enumerate() {
            map.insert(name.clone(), value_ref_to_json(row.get_ref(i)?));
        }
        out.push(serde_json::Value::Object(map));
    }
    Ok(out)
}

fn value_ref_to_json(v: ValueRef<'_>) -> serde_json::Value {
    match v {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(i) => serde_json::Value::from(i),
        ValueRef::Real(f) => serde_json::Value::from(f),
        ValueRef::Text(b) => serde_json::Value::from(String::from_utf8_lossy(b).to_string()),
        // BLOB（MachineGuid / UUID 等）转十六进制串，客户端按原样存，不做语义解读。
        ValueRef::Blob(b) => serde_json::Value::from(
            b.iter().map(|x| format!("{x:02x}")).collect::<String>(),
        ),
    }
}

/// 多个人事记录合成一个块（一次指定一批内容，一条流程带多条变化）。
pub fn build_hr_blocks(hr_db: &str, user_ids: &[i64], now: i64) -> Result<WireDelta> {
    let conn = Connection::open(hr_db).with_context(|| format!("打开人事库失败：{hr_db}"))?;
    let mut changes = Vec::new();
    for id in user_ids {
        let payload = hr_payload(&conn, *id)?;
        changes.push(change_of(*id, payload));
    }
    Ok(block_of(RESOURCE_ID_HR, changes, now))
}

/// 多台设备合成一个 IT 块。
pub fn build_it_blocks(it_db: &str, terminal_ids: &[i64], now: i64) -> Result<WireDelta> {
    let conn = Connection::open(it_db).with_context(|| format!("打开 IT 库失败：{it_db}"))?;
    let mut changes = Vec::new();
    for id in terminal_ids {
        let payload = it_payload(&conn, *id)?;
        changes.push(change_of(*id, payload));
    }
    Ok(block_of(RESOURCE_ID_IT, changes, now))
}

fn change_of(resource: i64, mut payload: serde_json::Value) -> WireChange {
    // 行资源 id 内嵌 payload（wire 不单列 resource）；顶层已有则沿用，否则写入。
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("__rid").or_insert_with(|| serde_json::json!(resource));
    }
    WireChange {
        op: 2, // Update
        payload: payload_to_wire(payload.to_string().as_bytes()),
    }
}

fn block_of(
    resource_id: a11::model::ResourceId,
    changes: Vec<WireChange>,
    now: i64,
) -> WireDelta {
    let next_id = SystemTimeId::new(now);
    WireDelta {
        // 块级归属：hr / it 分发各用对应固定资源 ID。
        resource_id: block_id_to_wire(resource_id.as_i64()),
        // 最小区间：next_id 必须严格大于 id；`now-1` 与资产块同一约定。
        id: (now - 1).to_string(),
        next_id: next_id.as_i64().to_string(),
        changes,
    }
}

/// 上传一次分发：0 号无设备登录（盘古通道）→ `dispatch_content`。
///
/// 返回流程 id（线上十进制串）；失败带人话原因（GUI 日志直接展示）。
pub fn upload_dispatch(
    server: &str,
    password: &str,
    scope: &str,
    target: i64,
    summary: &str,
    block: &WireDelta,
) -> Result<String> {
    let base = server.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err(anyhow!("请先填写服务器地址"));
    }
    let client = reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(true)
        .cookie_store(true)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("构建 HTTP 客户端失败")?;
    let url = format!("{base}/api/cmd");

    // ① 0 号登录：device_id 为空 = 盘古通道（服务器据此放行，不做设备准入）。
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "login", "id": "0", "password": password, "device_id": ""
        }))
        .send()
        .with_context(|| format!("连接服务器失败：{base}"))?
        .error_for_status()?
        .json()
        .context("登录回执不是 JSON")?;
    ensure_ok(&v).context("0 号登录失败（请确认盘古口令）")?;

    // ② 分发：块进链（只投给目标）+ 建流程（holder=目标）。
    let body = serde_json::json!({
        "cmd": "dispatch_content",
        "scope": scope,
        "target": target.to_string(),
        "summary": summary,
        "block": block,
    });
    let v: serde_json::Value = client
        .post(&url)
        .json(&body)
        .send()?
        .error_for_status()?
        .json()
        .context("分发回执不是 JSON")?;
    ensure_ok(&v)?;
    let flow_id = v
        .get("responses")
        .and_then(|r| r.as_array())
        .and_then(|a| a.iter().find_map(|m| {
            (m.get("evt").and_then(|e| e.as_str()) == Some("dispatch_state"))
                .then(|| m.get("items"))
                .flatten()
                .and_then(|i| i.as_array())
                .and_then(|i| i.first())
                .and_then(|f| f.get("flow_id"))
                .and_then(|f| f.as_str())
                .map(|s| s.to_string())
        }))
        .ok_or_else(|| anyhow!("分发回执缺少 flow_id：{v}"))?;
    Ok(flow_id)
}

/// `ok=false` 时把服务端的 error 原样抛出来（GUI 直接显示）。
fn ensure_ok(v: &serde_json::Value) -> Result<()> {
    if v.get("ok") == Some(&serde_json::Value::Bool(false)) {
        let msg = v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("服务端返回失败（无 error 字段）");
        return Err(anyhow!("{msg}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_hr(tag: &str) -> (String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("pangu_dispatch_hr_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a11_hr.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY,password TEXT NOT NULL,
                 name TEXT NOT NULL DEFAULT '',phone TEXT NOT NULL DEFAULT '',email TEXT);
             CREATE TABLE departments (id INTEGER PRIMARY KEY,name TEXT NOT NULL DEFAULT '',
                 parent_id INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE department_members (user_id INTEGER NOT NULL,dept_id INTEGER NOT NULL,
                 PRIMARY KEY (user_id,dept_id));
             CREATE TABLE hr_staff (user_id INTEGER PRIMARY KEY,dept_id INTEGER NOT NULL DEFAULT 0,
                 position TEXT NOT NULL DEFAULT '',title TEXT NOT NULL DEFAULT '');
             INSERT INTO users VALUES (0,'x','PANGU','','');
             INSERT INTO users VALUES (1,'x','占位','','');
             INSERT INTO users VALUES (100,'x','张三','13800000000','z@corp.cn');
             INSERT INTO departments VALUES (5,'IT部',0);
             INSERT INTO department_members VALUES (100,5);
             INSERT INTO hr_staff VALUES (100,5,'工程师','中级');",
        )
        .unwrap();
        (path.to_string_lossy().into_owned(), dir)
    }

    #[test]
    fn lists_people_without_placeholders() {
        let (db, dir) = temp_hr("list");
        let people = list_hr_people(&db).unwrap();
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].id, 100);
        assert_eq!(people[0].name, "张三");
        assert_eq!(people[0].dept, "IT部");
        assert!(people[0].has_staff);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hr_block_carries_full_record() {
        use base64::Engine;
        let (db, dir) = temp_hr("block");
        let b = build_hr_blocks(&db, &[100], 1_700_000_000_000).unwrap();
        assert_eq!(b.changes.len(), 1);
        let raw = base64::engine::general_purpose::STANDARD
            .decode(&b.changes[0].payload)
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["kind"], "user");
        assert_eq!(v["user"]["name"], "张三");
        assert_eq!(v["departments"][0]["name"], "IT部");
        assert_eq!(v["staff"]["position"], "工程师");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
