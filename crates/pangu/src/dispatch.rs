//! 盘古定向分发：把人/设备内容打包成增量，指定给某个人，上传服务器等其设备出现。
//!
//! # 数据从哪来
//!
//! 盘古本地就是源库：`a11_hr.db`（hr schema：users / departments / department_members
//! / hr_staff）与 `a11_it.db`（res schema：terminals / it_assets）。界面列出这些人/设备，
//! 勾选后被指定的人收到的是**完整记录**（含档案/资产明细），而不是一个 id。
//!
//! # 为什么用「行 → JSON 全列」而不是固定字段
//!
//! 人事档案 30 多列、终端 24 列，固定字段表一改就漏。这里用
//! `pragma_table_info` 拿列名 + `SELECT *` 逐列转 JSON——源库加列，分发自动带上，
//! 客户端落本地也是「收到什么存什么」，不依赖两端各维护一份字段清单。
//!
//! # 上传
//!
//! 走业务口 `/api/cmd`：PANGU + **空 machine_guid**（盘古通道，不参与设备准入），
//! 登录后发 `dispatch_content`。服务器把增量存进对应链（只投给目标人）并建流程。

use anyhow::{anyhow, Context, Result};
use a11::rusqlite::types::ValueRef;
use a11::rusqlite::{params, Connection, Params};

use a11::model::{
    ChangeOp, Delta, IdKind, RawChange, RESOURCE_ID_HR, RESOURCE_ID_IT, SystemTimeId,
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
    a11::db::ensure_guid_le_format(&conn, "main")
        .with_context(|| format!("IT 库 GUID 小端迁移失败：{it_db}"))?;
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

/// 一条人事记录 → JSON：用户行（含 primary_dept）+ 直接隶属部门（主+兼任）+ 兼任边 + 档案全列。
/// 部门完整祖先链与无人直接隶属的中间部门由全量包的 `kind:"org"` 组织快照补齐。
fn hr_payload(conn: &Connection, user_id: i64) -> Result<serde_json::Value> {
    let user = row_json(conn, "SELECT * FROM users WHERE id=?1", params![user_id])?
        .ok_or_else(|| anyhow!("人事库里没有这个用户：{user_id}"))?;
    let depts = rows_json(
        conn,
        "SELECT d.* FROM department_members m JOIN departments d ON d.id=m.dept_id \
         WHERE m.user_id=?1 ORDER BY d.id",
        params![user_id],
    )?;
    let primary = user.get("primary_dept").and_then(|v| v.as_i64()).unwrap_or(0);
    let extra: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT dept_id FROM department_members WHERE user_id=?1 AND dept_id<>?2 ORDER BY dept_id",
        )?;
        stmt.query_map(params![user_id, primary], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let relations: Vec<serde_json::Value> = extra
        .into_iter()
        .map(|to_id| serde_json::json!({"from_id": user_id, "to_id": to_id}))
        .collect();
    let staff = if table_exists(conn, "main", "hr_staff") {
        row_json(conn, "SELECT * FROM hr_staff WHERE user_id=?1", params![user_id])?
    } else {
        None
    };
    Ok(serde_json::json!({
        "kind": "user",
        "user": user,
        "departments": depts,
        "relations": relations,
        "staff": staff,
    }))
}

/// 一台设备 → JSON：终端台账行 + 资产明细行 + 写权指纹（MAC/硬盘，没有则空数组）。
///
/// 指纹必须随 IT 包上传：`project_sources` 只从链库投影中心库，服务器不读 IT 源库；
/// 缺了这两组，中心库 `terminal_macs`/`terminal_disks` 永远是空的，设备认证态无法闭合。
fn it_payload(conn: &Connection, terminal_id: i64) -> Result<serde_json::Value> {
    let mut terminal = row_json(conn, "SELECT * FROM terminals WHERE id=?1", params![terminal_id])?
        .ok_or_else(|| anyhow!("IT 库里没有这台设备：{terminal_id}"))?;
    // 库内 machine_guid / system_uuid 是 16 字节小端 BLOB，row_json 把它原样转成
    // 「小端字节的十六进制串」；而投影端 guid_text_to_blob 把 32 位 hex 当标准 GUID
    // 文本（大端位模式）解析再转小端，会把字节序反转，导致中心库终端 guid 与设备
    // 握手值不一致、盘古首次带设备登录报「这台设备尚未登记」。打包前还原成标准 GUID 文本。
    if let Some(obj) = terminal.as_object_mut() {
        for key in ["machine_guid", "system_uuid"] {
            if let Some(hex) = obj.get(key).and_then(|v| v.as_str()) {
                if let Some(guid) = canonical_guid_from_le_hex(hex) {
                    obj.insert(key.to_string(), serde_json::Value::from(guid));
                }
            }
        }
    }
    let asset = if table_exists(conn, "main", "it_assets") {
        row_json(
            conn,
            "SELECT * FROM it_assets WHERE terminal_id=?1 ORDER BY id DESC LIMIT 1",
            params![terminal_id],
        )?
    } else {
        None
    };
    let (macs, disks) = if table_exists(conn, "main", "terminal_macs")
        && table_exists(conn, "main", "terminal_disks")
    {
        (
            rows_json(
                conn,
                "SELECT * FROM terminal_macs WHERE terminal_id=?1 ORDER BY id",
                params![terminal_id],
            )?,
            rows_json(
                conn,
                "SELECT * FROM terminal_disks WHERE terminal_id=?1 ORDER BY id",
                params![terminal_id],
            )?,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(serde_json::json!({
        "kind": "asset",
        "terminal": terminal,
        "asset": asset,
        "macs": macs,
        "disks": disks,
    }))
}

/// 16 字节小端 BLOB 的原始十六进制串 → 标准小写连字符 GUID 文本。
pub fn canonical_guid_from_le_hex(hex: &str) -> Option<String> {
    let digits: String = hex.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if digits.len() != 32 {
        return None;
    }
    let mut arr = [0u8; 16];
    for (i, b) in arr.iter_mut().enumerate() {
        *b = u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).ok()?;
    }
    let x = a11::I128::from_le_bytes(arr);
    if x.is_zero() {
        Some(String::new())
    } else {
        Some(x.to_guid())
    }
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

/// 多个人事记录合成一条增量（一次指定一批内容，一条流程带多条变化）。
pub fn build_hr_blocks(hr_db: &str, user_ids: &[i64], now: i64) -> Result<Delta> {
    let conn = Connection::open(hr_db).with_context(|| format!("打开人事库失败：{hr_db}"))?;
    let mut changes = Vec::new();
    for id in user_ids {
        let payload = hr_payload(&conn, *id)?;
        changes.push(change_of(*id, payload));
    }
    Ok(block_of(RESOURCE_ID_HR, changes, now))
}

/// 多台设备合成一个 IT 增量。
pub fn build_it_blocks(it_db: &str, terminal_ids: &[i64], now: i64) -> Result<Delta> {
    let conn = Connection::open(it_db).with_context(|| format!("打开 IT 库失败：{it_db}"))?;
    let mut changes = Vec::new();
    for id in terminal_ids {
        let payload = it_payload(&conn, *id)?;
        changes.push(change_of(*id, payload));
    }
    Ok(block_of(RESOURCE_ID_IT, changes, now))
}

fn change_of(resource: i64, mut payload: serde_json::Value) -> RawChange {
    // 行资源 id 内嵌 payload（领域 change 不单列 resource）；顶层已有则沿用，否则写入。
    if let Some(obj) = payload.as_object_mut() {
        obj.entry("__rid").or_insert_with(|| serde_json::json!(resource));
    }
    RawChange {
        op: ChangeOp::Update,
        payload: payload.to_string().into_bytes(),
    }
}

fn block_of(
    resource_id: a11::DefaultId,
    changes: Vec<RawChange>,
    now: i64,
) -> Delta {
    // 包级归属：hr / it 分发各用对应固定资源 ID。
    // 最小区间：next_id 必须严格大于 id；`now-1` 与资产增量同一约定。
    Delta::from_value(
        resource_id,
        SystemTimeId::new(now - 1).to_id(IdKind::Delta),
        SystemTimeId::new(now).to_id(IdKind::Delta),
        &changes,
    )
    .expect("分发增量负载编码不应失败")
}

/// 上传一次分发：PANGU 无设备登录（盘古通道）→ `dispatch_content`。
///
/// 返回流程 id（线上十进制串）；失败带人话原因（GUI 日志直接展示）。
pub fn upload_dispatch(
    server: &str,
    password: &str,
    scope: &str,
    target: i64,
    summary: &str,
    block: &Delta,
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

    // ① PANGU 登录：machine_guid 为空 = 盘古通道（服务器据此放行，不做设备准入）。
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "login", "id": a11::db::PANGU_ID.to_string(), "password": password, "machine_guid": ""
        }))
        .send()
        .with_context(|| format!("连接服务器失败：{base}"))?
        .error_for_status()?
        .json()
        .context("登录回执不是 JSON")?;
    ensure_ok(&v).context("PANGU 登录失败（请确认盘古口令）")?;

    // ② 分发：增量进链（只投给目标）+ 建流程（holder=目标）。
    let body = serde_json::json!({
        "cmd": "dispatch_content",
        "scope": scope,
        "target": target.to_string(),
        "summary": summary,
        "delta": block,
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

/// 装机上传固定打本机回环：服务器就是本次 `launch_server` 刚在本机拉起的那个。
pub const LOCAL_SERVER: &str = "https://127.0.0.1:42024";

/// 全量包（start=0）：`id=0` 哨兵，A11服务据此把旧链整表转历史、以此为新起点。
/// `next_id` 取当前时间（>0），满足 `Delta` 的 `next_id > id` 不变量。
fn full_block_of(resource_id: a11::DefaultId, changes: Vec<RawChange>, now: i64) -> Delta {
    Delta::from_value(
        resource_id,
        SystemTimeId::new(0).to_id(IdKind::Delta),
        SystemTimeId::new(now.max(1)).to_id(IdKind::Delta),
        &changes,
    )
    .expect("全量包编码不应失败")
}

/// 人事源库整库 → 一条全量包（每条含完整记录：部门链 + 档案全列）。
/// 正常上传用：排除哨兵 0 与资产匿名账号 1（创世种子不进日常人员链）。
pub fn build_hr_full(hr_db: &str, now: i64) -> Result<Delta> {
    build_hr_full_impl(hr_db, now, false)
}

/// 开天铺路专用：人事源库整库全量包，**包含创世种子账号 1/11**。
///
/// 铺路要求「本地用户 1/11 写 HR 源库 → 增量链库 → 中心库」三步走通，
/// 所以这两条账号必须先随 HR 全量包进链库，再由 `project_sources` 投影到中心库；
/// 否则中心库 users 里的 1/11 只来自建库 seed、不经链库，破坏铺路口径。
pub fn build_hr_full_with_seeds(hr_db: &str, now: i64) -> Result<Delta> {
    build_hr_full_impl(hr_db, now, true)
}

fn build_hr_full_impl(hr_db: &str, now: i64, include_seeds: bool) -> Result<Delta> {
    let conn = Connection::open(hr_db).with_context(|| format!("打开人事库失败：{hr_db}"))?;
    let ids: Vec<i64> = {
        let sql = if include_seeds {
            "SELECT id FROM users WHERE id<>0 ORDER BY id"
        } else {
            "SELECT id FROM users WHERE id NOT IN (0,1) ORDER BY id"
        };
        let mut stmt = conn.prepare(sql)?;
        stmt.query_map([], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut changes = Vec::new();
    for id in ids {
        let payload = hr_payload(&conn, id)?;
        changes.push(change_of(id, payload));
    }
    // 组织完整快照：含无人直接隶属的中间部门与全部非主关系，投影端整份替换。
    let org = serde_json::json!({
        "kind": "org",
        "departments": rows_json(&conn, "SELECT * FROM departments ORDER BY id", [])?,
        "relations": rows_json(&conn, "SELECT from_id,to_id FROM relations ORDER BY from_id,to_id", [])?,
    });
    changes.push(change_of(RESOURCE_ID_HR.as_i64(), org));
    Ok(full_block_of(RESOURCE_ID_HR, changes, now))
}

/// IT 源库整库 → 一条全量包（每台含终端台账 + 资产明细）。
pub fn build_it_full(it_db: &str, now: i64) -> Result<Delta> {
    let conn = Connection::open(it_db).with_context(|| format!("打开 IT 库失败：{it_db}"))?;
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM terminals ORDER BY id")?;
        stmt.query_map([], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut changes = Vec::new();
    for id in ids {
        let payload = it_payload(&conn, id)?;
        changes.push(change_of(id, payload));
    }
    Ok(full_block_of(RESOURCE_ID_IT, changes, now))
}

/// 安装态首次全量上传（12-18 定调）：PANGU **带本机设备**登录（与普通客户端
/// 同一套 `check_write_auth` 判权，**无特殊通道**），依次发人事 / IT 全量包
/// （`start=0`）。服务器把旧链整表转历史、以此为新起点；同时完成首次数据落地，
/// A11桌面起来即可直接增量拉取。口令用建库 seed 的同一初始口令（`PANGU_INITIAL_PASSWORD`）。
pub fn upload_full_blocks(
    machine_guid: &str,
    password: &str,
    hr_block: &Delta,
    it_block: &Delta,
    log: impl Fn(String),
) -> Result<()> {
    let client = reqwest::blocking::Client::builder()
        .danger_accept_invalid_certs(true)
        .no_proxy() // 本机回环不走系统代理（代理会把 127.0.0.1 请求打成 502）
        .cookie_store(true)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("构建 HTTP 客户端失败")?;
    let url = format!("{LOCAL_SERVER}/api/cmd");

    // ① PANGU 带设备登录：machine_guid 非空 → resolve_device 命中 owner 分支，
    //    与日常客户端同一身份链路；空 machine_guid 的"盘古通道"只用于定向分发，不走这里。
    let v: serde_json::Value = client
        .post(&url)
        .json(&serde_json::json!({
            "cmd": "login",
            "id": a11::db::PANGU_ID.to_string(),
            "password": password,
            "machine_guid": machine_guid,
        }))
        .send()
        .with_context(|| format!("连接服务器失败：{LOCAL_SERVER}"))?
        .error_for_status()?
        .json()
        .context("登录回执不是 JSON")?;
    ensure_ok(&v).context("PANGU 带设备登录失败（首次全量包上传中止）")?;
    log("[全量包] PANGU 已带本机设备登录".to_string());

    // ② 全量包上传：人事 → IT，各自走 push_*_delta，写权校验同源。
    for (cmd, block, name) in [
        ("push_hr_delta", hr_block, "人事"),
        ("push_it_delta", it_block, "IT"),
    ] {
        let v: serde_json::Value = client
            .post(&url)
            .json(&serde_json::json!({
                "cmd": cmd,
                "machine_guid": machine_guid,
                "delta": block,
            }))
            .send()?
            .error_for_status()?
            .json()
            .context("上传回执不是 JSON")?;
        ensure_ok(&v).with_context(|| format!("{name}全量包上传失败"))?;
        let count = block.into_value::<Vec<RawChange>>().map(|v| v.len()).unwrap_or(0);
        log(format!("[全量包] {name}全量包已上传（{count} 条，start=0）"));
    }
    Ok(())
}

/// `ok=false` 时把A11服务的 error 原样抛出来（GUI 直接显示）。
fn ensure_ok(v: &serde_json::Value) -> Result<()> {
    if v.get("ok") == Some(&serde_json::Value::Bool(false)) {
        let msg = v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("A11服务返回失败（无 error 字段）");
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
                 name TEXT NOT NULL DEFAULT '',phone TEXT NOT NULL DEFAULT '',email TEXT,
                 primary_dept INTEGER NOT NULL DEFAULT 1125899906842624);
             CREATE TABLE departments (id INTEGER PRIMARY KEY,name TEXT NOT NULL DEFAULT '',
                 parent_id INTEGER NOT NULL DEFAULT 1125899906842624,kind INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE relations (from_id INTEGER NOT NULL,to_id INTEGER NOT NULL);
             CREATE VIEW department_members AS
                 SELECT u.id AS user_id,u.primary_dept AS dept_id FROM users u
                 UNION ALL
                 SELECT r.from_id AS user_id,r.to_id AS dept_id FROM relations r
                  WHERE ((r.from_id >> 48) & 0x3FFF) != 4;
             CREATE TABLE hr_staff (user_id INTEGER PRIMARY KEY,dept_id INTEGER NOT NULL DEFAULT 0,
                 position TEXT NOT NULL DEFAULT '',title TEXT NOT NULL DEFAULT '');
             INSERT INTO users (id,password,name,phone,email) VALUES (0,'x','PANGU','','');
             INSERT INTO users (id,password,name,phone,email) VALUES (1,'x','占位','','');
             INSERT INTO users (id,password,name,phone,email) VALUES (100,'x','张三','13800000000','z@corp.cn');
             INSERT INTO departments VALUES (5,'IT部',1125899906842624,0);
             UPDATE users SET primary_dept=5 WHERE id=100;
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
        let (db, dir) = temp_hr("block");
        let b = build_hr_blocks(&db, &[100], 1_700_000_000_000).unwrap();
        let changes: Vec<RawChange> = b.into_value().unwrap();
        assert_eq!(changes.len(), 1);
        let v: serde_json::Value = serde_json::from_slice(&changes[0].payload).unwrap();
        assert_eq!(v["kind"], "user");
        assert_eq!(v["user"]["name"], "张三");
        assert_eq!(v["departments"][0]["name"], "IT部");
        assert_eq!(v["staff"]["position"], "工程师");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hr_full_block_uses_zero_start_and_carries_all() {
        let (db, dir) = temp_hr("full");
        let b = build_hr_full(&db, 1_700_000_000_000).unwrap();
        // 全量包哨兵：id 裸时间为 0，A11服务据此把旧链转历史。
        assert_eq!(b.id.time_bits(), 0);
        assert_eq!(b.next_id.time_bits(), 1_700_000_000_000);
        assert_eq!(b.resource_id, RESOURCE_ID_HR);
        let changes: Vec<RawChange> = b.into_value().unwrap();
        assert_eq!(changes.len(), 2); // 用户 100（0/1 占位号排除）+ 一条组织全量快照
        let v: serde_json::Value = serde_json::from_slice(&changes[0].payload).unwrap();
        assert_eq!(v["user"]["name"], "张三");
        assert_eq!(v["user"]["primary_dept"], 5);
        let org: serde_json::Value = serde_json::from_slice(&changes[1].payload).unwrap();
        assert_eq!(org["kind"], "org");
        assert_eq!(org["departments"][0]["name"], "IT部");
        assert_eq!(org["relations"].as_array().unwrap().len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn it_payload_guid_text_projects_back_to_same_le_blob() {
        let dir = std::env::temp_dir().join(format!("a11_it_guid_{}", a11::util::datetime_i64()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("a11_it.db").to_string_lossy().into_owned();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE terminals (id INTEGER PRIMARY KEY, machine_guid BLOB, system_uuid BLOB);",
        ).unwrap();
        // 真实机器 GUID 的小端 BLOB 口径：0ea3ea04-b02a-4155-a749-0e34802eca66
        let guid = a11::I128::from_hex_strict("0ea3ea04b02a4155a7490e34802eca66").unwrap();
        let le = guid.to_le_bytes().to_vec();
        conn.execute(
            "INSERT INTO terminals (id,machine_guid,system_uuid) VALUES (?1,?2,?3)",
            a11::rusqlite::params![282321298210356i64, le.clone(), le.clone()],
        ).unwrap();

        let pkg = it_payload(&conn, 282321298210356).unwrap();
        let text = pkg["terminal"]["machine_guid"].as_str().unwrap();
        assert_eq!(text, "0ea3ea04-b02a-4155-a749-0e34802eca66");
        // 投影端 guid_text_to_blob 必须还原出同一小端 BLOB（字节序不能反转）
        assert_eq!(a11::util::guid_text_to_blob(text), le);
        assert_eq!(
            a11::util::guid_text_to_blob(pkg["terminal"]["system_uuid"].as_str().unwrap()),
            le
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
