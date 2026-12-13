//! IT 资源块链与身份块（服务器作为读者，投影生成身份库副本）。
//!
//! # 定位（知识库《IT资源库与服务器身份设计定稿说明》）
//!
//! - 三类资源（人事 / IT / 身份库）**初始拥有人都是 0 号（PANGU，万物起源）**；
//!   移交模块实现后，own 从 0 号移交给真实拥有人（身份库→Server、IT→IT管理员）。
//! - 服务器对 `hr` / `it` 是读者（read），读块后提取有用部分投影进身份库；
//!   对 `identity` 是拥有人（own，移交后），生成全量身份块供全体拉取。
//! - 块链存 `res` schema（a11_resource.db），沿用 `hr_chain` 的服务端幂等建表模式：
//!   **不碰盘古身份库结构、不动建库权**。
//! - 身份块：建 `identity_chain` + history，每次全量块（`start=0`）触发旧块归档，
//!   链上恒 1 块（与 `hr_chain` 同规律，非特例）。
//!
//! # 读者表
//!
//! `res.block_readers(scope, resource_id, principal_id, role)` 统一表达 own/read，
//! 服务器用独立 `Server:id`，不复用 PANGU（`User:0`）。

use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use rusqlite::params;

use a11::model::{
    block_id_to_wire, IdKind, ResourceTypeView, ResourceView, ServerMsg, WireDelta, WireChange,
    RESOURCE_ID_IDENTITY,
};
use a11::util::{to_raw, to_wire};
use a11::model::ChangeOp;

use crate::state::{AppState, Session};

/// 块读者角色：1=own（拥有 / 写 / 合并），2=read（只读）。
pub(crate) const ROLE_OWN: i64 = 1;
pub(crate) const ROLE_READ: i64 = 2;

/// scope 常量。
pub(crate) const SCOPE_HR: &str = "hr";
pub(crate) const SCOPE_IT: &str = "it";
pub(crate) const SCOPE_IDENTITY: &str = "identity";

/// PANGU（万物起源 / 初始拥有人）。
const PANGU_ID: i64 = 0;

/// 当前链表名（每个 scope 一条链 + 一条历史表）。
fn chain_table(scope: &str) -> String {
    format!("{scope}_chain")
}
fn history_table(scope: &str) -> String {
    format!("{scope}_chain_history")
}

/// 块链的投递目标列：`0` = 公开（全员可拉），非 0 = 只投给该工号（盘古定向分发）。
///
/// 老库已建表时用 `ALTER TABLE` 幂等补列（表名限定在 res schema，不接受外部拼接）。
pub(crate) fn ensure_target_column(db: &rusqlite::Connection, table: &str) -> Result<()> {
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1,'res') WHERE name='target_user'",
        params![table],
        |r| r.get(0),
    )?;
    if n == 0 {
        db.execute_batch(&format!(
            "ALTER TABLE res.{table} ADD COLUMN target_user INTEGER NOT NULL DEFAULT 0"
        ))
        .with_context(|| format!("补 target_user 列失败：res.{table}"))?;
    }
    Ok(())
}

/// 资源库建表 SQL（纯函数，供生产建表与单测共用，杜绝两份 SQL 漂移）。
fn schema_statements() -> Vec<String> {
    let mut v = vec![concat!(
        "CREATE TABLE IF NOT EXISTS res.block_readers (",
        "scope TEXT NOT NULL,",
        "resource_id INTEGER NOT NULL,",
        "principal_id INTEGER NOT NULL,",
        "role INTEGER NOT NULL,",
        "PRIMARY KEY (scope, resource_id, principal_id)",
        ");",
        "CREATE INDEX IF NOT EXISTS res.idx_block_readers_principal ",
        "ON block_readers(principal_id, scope);",
    ).to_string()];
    // 三类链：it / identity（hr 链由 api_sync 建）。表结构与 hr_chain 同构。
    for scope in [SCOPE_IT, SCOPE_IDENTITY] {
        let chain = chain_table(scope);
        let hist = history_table(scope);
        v.push(format!(concat!(
            "CREATE TABLE IF NOT EXISTS res.{chain} (",
            "seq INTEGER PRIMARY KEY AUTOINCREMENT,",
            "start TEXT NOT NULL,",
            "next_id TEXT NOT NULL,",
            "block TEXT NOT NULL,",
            "device_id TEXT NOT NULL DEFAULT '',",
            "uploader TEXT NOT NULL DEFAULT '',",
            "created_at INTEGER NOT NULL,",
            "target_user INTEGER NOT NULL DEFAULT 0",
            ");",
            "CREATE TABLE IF NOT EXISTS res.{hist} (",
            "seq INTEGER NOT NULL,",
            "start TEXT NOT NULL,",
            "next_id TEXT NOT NULL,",
            "block TEXT NOT NULL,",
            "device_id TEXT NOT NULL DEFAULT '',",
            "uploader TEXT NOT NULL DEFAULT '',",
            "created_at INTEGER NOT NULL,",
            "target_user INTEGER NOT NULL DEFAULT 0,",
            "archived_at INTEGER NOT NULL",
            ");",
        ), chain = chain, hist = hist));
    }
    // IT 资产明细表（锚点 + owner + state 留在 terminals；资产明细进资源库）。
    v.push(concat!(
        "CREATE TABLE IF NOT EXISTS res.it_assets (",
        "id INTEGER PRIMARY KEY,",
        "terminal_id INTEGER NOT NULL,",
        "cpu_model TEXT NOT NULL DEFAULT '',",
        "brand_model TEXT NOT NULL DEFAULT '',",
        "terminal_kind INTEGER NOT NULL DEFAULT 0,",
        "memory TEXT NOT NULL DEFAULT '',",
        "gpu TEXT NOT NULL DEFAULT '',",
        "os_version TEXT NOT NULL DEFAULT '',",
        "os_install_time INTEGER NOT NULL DEFAULT 0,",
        "no INTEGER NOT NULL DEFAULT 0,",
        "asset_no TEXT NOT NULL DEFAULT '',",
        "security_level TEXT NOT NULL DEFAULT '',",
        "usage TEXT NOT NULL DEFAULT '',",
        "location TEXT NOT NULL DEFAULT '',",
        "usage_state TEXT NOT NULL DEFAULT '',",
        "purchase_date INTEGER NOT NULL DEFAULT 0,",
        "updated_at INTEGER NOT NULL",
        ");",
        "CREATE INDEX IF NOT EXISTS res.idx_it_assets_terminal ",
        "ON it_assets(terminal_id);",
    ).to_string());
    v
}

/// 幂等建资源库表：读者名单 + IT 链表 + 身份链表（历史表同构）。
///
/// `res` 库是 IT 源库（服务器自己的中转库），这些表仍由服务端幂等追加。
/// **判权不在这里**：own 不再写成 `block_readers` 的一行，而是
/// `main.resources.owner_id`（唯一真源，见 [`resource_owner`]）。
pub(crate) fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    for stmt in schema_statements() {
        db.execute_batch(&stmt)?;
    }
    // 老库的链已建好：补投递目标列（新表在上面已带该列）。
    for scope in [SCOPE_IT, SCOPE_IDENTITY] {
        ensure_target_column(&db, &chain_table(scope))?;
        ensure_target_column(&db, &history_table(scope))?;
    }
    Ok(())
}

/// IT 资源可投影到 `it_assets` 的列（固定顺序；指纹列不在此——机器产生、不可人工改）。
const IT_ASSET_COLUMNS: &[&str] = &[
    "cpu_model", "brand_model", "terminal_kind", "memory", "gpu", "os_version",
    "os_install_time", "no", "asset_no", "security_level", "usage", "location",
    "usage_state", "purchase_date",
];

/// 一条 IT 资产的投影结果：资源 id + 终端 id + 按固定列序的资产字段值。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProjectedAsset {
    pub id: i64,
    pub terminal_id: i64,
    /// 与 IT_ASSET_COLUMNS 对齐的 (列, 值)；缺省列不写入。
    pub values: Vec<(String, String)>,
}

/// IT 块里哪些资源 kind 属于资产项（高 14 位 IdKind）。
fn is_it_asset_kind(kind: u16) -> bool {
    matches!(
        IdKind::from_u16(kind),
        Some(IdKind::Terminal | IdKind::Monitor | IdKind::Mac | IdKind::Disk)
    )
}

/// 从 IT 块解出资产投影（纯函数，不碰库）。
///
/// - `into_domain` 统一解 base64/十进制 resource；按 op 处理：删→标记删除，增/改/标记→投影字段。
/// - 只投影固定资产列；指纹字段（machine_guid/system_uuid/cpu/mac/disk serial）不投影。
/// - `terminal_id` 取 payload 的 `terminal_id`（资产行携带的归属终端），缺省用资源 id 自身。
pub(crate) fn project_it_block(block: &WireDelta) -> Result<Vec<ProjectedAsset>> {
    let domain = block.into_domain().map_err(|e| anyhow!(e))?;
    let items: Vec<a11::model::RawChange> = domain.into_value().map_err(|e| anyhow!(e))?;
    let mut out = Vec::new();
    for change in items.iter() {
        let id = change.resource_id().ok_or_else(|| anyhow!("变更行缺少资源 id（__rid）"))?;
        let kind = ((id >> 48) & 0x3FFF) as u16;
        if !is_it_asset_kind(kind) {
            continue;
        }
        if change.op.is_delete() {
            // 删除：以空字段集表达（调用方据此删除 it_assets 行）。
            out.push(ProjectedAsset { id, terminal_id: id, values: Vec::new() });
            continue;
        }
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&change.payload).unwrap_or_default();
        let num = |k: &str| -> i64 {
            fields.get(k).and_then(|v| v.as_i64()).unwrap_or(0)
        };
        let terminal_id = {
            let t = num("terminal_id");
            if t > 0 { t } else { id }
        };
        let values = IT_ASSET_COLUMNS
            .iter()
            .filter_map(|&col| {
                fields.get(col).map(|v| {
                    let s = match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    (col.to_string(), s)
                })
            })
            .collect();
        out.push(ProjectedAsset { id, terminal_id, values });
    }
    Ok(out)
}

/// 某 principal 是否是某 scope 的读者。
///
/// 两个来源、一条语义：**资源拥有人天然可读**（`resources.owner_id`），
/// 其余按 `block_readers` 的 read 行（投递名单）。own 行不再作为判权依据。
pub(crate) fn is_reader(state: &AppState, scope: &str, principal_id: i64) -> Result<bool> {
    ensure_tables(state)?;
    ensure_scope_resources(state)?;
    let db = state.db.lock().unwrap();
    let owned: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.resources r JOIN main.resource_types t ON t.id=r.kind_id \
         WHERE t.code=?1 AND r.owner_id=?2",
        params![format!("res_{scope}"), principal_id],
        |r| r.get(0),
    )?;
    if owned > 0 {
        return Ok(true);
    }
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM res.block_readers WHERE scope=?1 AND principal_id=?2 AND role=?3",
        params![scope, principal_id, ROLE_READ],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// 拉取某 scope 的当前块链（按 seq 升序）。读者需通过 `is_reader` 校验，由调用方做。
///
/// `since` 为 seq 游标（空表示从链头），`limit` 限 1..=200。
pub(crate) fn pull_scope_blocks(
    state: &AppState,
    scope: &str,
    me: i64,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    ensure_tables(state)?;
    let cursor: i64 = if since.is_empty() {
        0
    } else {
        since.parse().unwrap_or(0)
    };
    let take = limit.clamp(1, 200);
    let table = chain_table(scope);
    let (rows, has_more) = {
        let db = state.db.lock().unwrap();
        // 投递过滤：公开块（target_user=0）人人可拉；定向块只给目标本人。
        // 盘古指定后「等目标设备出现再下传」= 目标登录前谁都拉不到这几块。
        let mut stmt = db.prepare(&format!(
            "SELECT seq, block FROM res.{table} \
             WHERE seq > ?1 AND (target_user=0 OR target_user=?2) ORDER BY seq LIMIT ?3"
        ))?;
        let all: Vec<(i64, String)> = stmt
            .query_map(params![cursor, me, (take + 1) as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = all.len() > take;
        (all.into_iter().take(take).collect::<Vec<_>>(), more)
    };
    let cursor = rows.last().map(|(s, _)| s.to_string()).unwrap_or_default();
    let blocks = rows
        .into_iter()
        .filter_map(|(_, json)| serde_json::from_str(&json).ok())
        .collect();
    // 复用 HrBlocks 结构承载任意 scope 的块（前端按 changes[].resource 分派）。
    Ok(vec![ServerMsg::HrBlocks { blocks, has_more, cursor }])
}

/// 生成并写入一份身份库全量副本块（服务器投影产物，移交后 own=Server）。
///
/// - 内容 = users + departments 视图 JSON（身份库默认协议，见定稿 6.7）；
/// - 形态 = 全量块（`start=0`），写 identity_chain 前先把当前链整表转入历史表，
///   因此链上恒 1 块（与 hr_chain 全量包同规律，见定稿 4.5）；
/// - 幂等：同一毫秒内重复生成只保留最新一块。
pub(crate) fn emit_identity_snapshot(state: &AppState) -> Result<()> {
    use base64::Engine;

    ensure_tables(state)?;
    let users = crate::query::users_snapshot(state)?;
    let departments = crate::query::departments_snapshot(state)?;
    let snapshot = serde_json::json!({ "users": users, "departments": departments });
    let payload = serde_json::to_vec(&snapshot)?;

    // 块级 resource_id = 身份库固定资源锚点（这是谁的货）；
    // change 内 resource 仍用 User kind 的 PANGU_ID 作下层来源锚。
    let wire = WireDelta {
        resource_id: block_id_to_wire(RESOURCE_ID_IDENTITY.as_i64()),
        id: "0".to_string(),
        next_id: a11::util::datetime_i64().to_string(),
        changes: vec![WireChange {
            op: ChangeOp::Insert.as_u8(),
            resource: block_id_to_wire(PANGU_ID),
            payload: base64::engine::general_purpose::STANDARD.encode(&payload),
        }],
    };
    let block_json = serde_json::to_string(&wire)?;
    let now = a11::util::datetime_i64();

    let chain = chain_table(SCOPE_IDENTITY);
    let hist = history_table(SCOPE_IDENTITY);
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    // 全量包：旧链整表转历史，再写入新块（清缓存语义）。
    tx.execute(
        &format!(
            "INSERT INTO res.{hist} (seq,start,next_id,block,device_id,uploader,created_at,archived_at) \
             SELECT seq,start,next_id,block,device_id,uploader,created_at,?1 FROM res.{chain}"
        ),
        params![now],
    )?;
    tx.execute(&format!("DELETE FROM res.{chain}"), [])?;
    tx.execute(
        &format!(
            "INSERT INTO res.{chain} (start,next_id,block,device_id,uploader,created_at) \
             VALUES ('0',?1,?2,'server','server',?3)"
        ),
        params![wire.next_id, block_json, now],
    )?;
    tx.commit()?;
    drop(db);
    state.audit("identity_snapshot", "server", &format!("全量身份块 next_id={}", wire.next_id));
    Ok(())
}

/// 拉取当前身份库全量副本块（读者=全体；网页/女娲本地副本）。
///
/// 身份链恒 1 块，无需 since 分页；返回 `Blocks` 变体，前端按 resource kind 解码。
pub(crate) fn pull_identity_block(state: &AppState) -> Result<Vec<ServerMsg>> {
    ensure_tables(state)?;
    let chain = chain_table(SCOPE_IDENTITY);
    let db = state.db.lock().unwrap();
    let rows: Vec<String> = {
        let mut stmt = db.prepare(&format!(
            "SELECT block FROM res.{chain} ORDER BY seq DESC LIMIT 1"
        ))?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    drop(db);
    let blocks = rows
        .into_iter()
        .filter_map(|json| serde_json::from_str::<WireDelta>(&json).ok())
        .collect();
    Ok(vec![ServerMsg::Blocks { blocks, has_more: false }])
}

/// 把 IT 块投影出的资产行写入 `res.it_assets`（空 values = 删除）。
///
/// 列来自 `IT_ASSET_COLUMNS` 白名单（与 `project_it_block` 同源），杜绝注入。
pub(crate) fn store_projected_assets(state: &AppState, assets: &[ProjectedAsset]) -> Result<()> {
    ensure_tables(state)?;
    let db = state.db.lock().unwrap();
    let now = a11::util::datetime_i64();
    for a in assets {
        if a.values.is_empty() {
            db.execute("DELETE FROM res.it_assets WHERE id=?1", params![a.id])?;
            continue;
        }
        db.execute(
            "INSERT INTO res.it_assets (id, terminal_id, updated_at) VALUES (?1,?2,?3) \
             ON CONFLICT(id) DO UPDATE SET terminal_id=excluded.terminal_id, \
             updated_at=excluded.updated_at",
            params![a.id, a.terminal_id, now],
        )?;
        for (col, val) in &a.values {
            if !IT_ASSET_COLUMNS.contains(&col.as_str()) {
                continue;
            }
            db.execute(
                &format!("UPDATE res.it_assets SET {col}=?1 WHERE id=?2"),
                params![val, a.id],
            )?;
        }
    }
    Ok(())
}

/// 把 IT 块的字段投影到 IT 源库 `res.terminals`（完整 25 列）。
///
/// 身份库 `main.terminals` 只是 11 列副本，服务器日常读写副本；但 IT 资源的完整
/// 资产字段属于源库（用户 12/06 定调），所以块落库后同步写回源库，再由
/// `a11::db::project_sources` 把锚点+归属投影进副本（这里只写源库字段）。
pub(crate) fn store_projected_source_terminals(state: &AppState, block: &WireDelta) -> Result<()> {
    let domain = block.clone().into_domain().map_err(|e| anyhow!(e))?;
    let items: Vec<a11::model::RawChange> = domain.into_value().map_err(|e| anyhow!(e))?;
    let mut writes: Vec<(i64, Vec<(String, String, bool)>)> = Vec::new();
    for change in &items {
        let id = change.resource_id().ok_or_else(|| anyhow!("变更行缺少资源 id（__rid）"))?;
        let kind = ((id >> 48) & 0x3FFF) as u16;
        if IdKind::from_u16(kind) != Some(IdKind::Terminal) {
            continue;
        }
        let fields: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&change.payload).unwrap_or_default();
        // 只取源库可写的列；指纹锚点机器产生，不接受人工块覆盖。
        let writable = [
            "cpu_model", "brand_model", "terminal_kind", "memory", "gpu", "os_version",
            "os_install_time", "no", "asset_no", "department", "owner", "owner_suffix",
            "security_level", "usage", "location", "usage_state", "purchase_date",
            "edit_mask", "audit",
        ];
        let cols: Vec<(String, String, bool)> = fields
            .iter()
            .filter(|(k, _)| writable.contains(&k.as_str()))
            .map(|(k, v)| {
                // 第三个分量 = 是否为整数列（i64 毫秒 / 枚举 / id）。
                let is_int = matches!(
                    k.as_str(),
                    "terminal_kind" | "os_install_time" | "no" | "department" | "owner"
                        | "purchase_date" | "edit_mask"
                );
                let s = match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), s, is_int)
            })
            .collect();
        if !cols.is_empty() {
            writes.push((id, cols));
        }
    }
    if writes.is_empty() {
        return Ok(());
    }
    let db = state.db.lock().unwrap();
    for (id, cols) in writes {
        for (col, val, is_int) in cols {
            if !IT_ASSET_COLUMNS.contains(&col.as_str())
                && !["department", "owner", "owner_suffix", "edit_mask", "audit"].contains(&col.as_str())
            {
                continue;
            }
            if is_int {
                let n = val.parse::<i64>().unwrap_or(0);
                db.execute(
                    &format!("UPDATE res.terminals SET {col}=?1 WHERE id=?2"),
                    params![n, id],
                )?;
            } else {
                db.execute(
                    &format!("UPDATE res.terminals SET {col}=?1 WHERE id=?2"),
                    params![val, id],
                )?;
            }
        }
    }
    Ok(())
}

/// 列出全部资源类型（响应 ClientMsg::ListResourceTypes）。
///
/// 资源类型是数据、id 即插件号；内置 IdKind 不在此表。任何登录用户可读
/// （清单只用于女娲按类型装载插件、决定界面入口，不含权限——写权仍服务端判）。
pub(crate) fn list_resource_types(state: &AppState) -> Result<Vec<ServerMsg>> {
    let rows = a11::resource_types::list_resource_types(&state.db.lock().unwrap())?;
    let items = rows
        .into_iter()
        .map(|(id, code, name, storage_mode, schema_json)| ResourceTypeView {
            id: id.to_string(),
            code,
            name,
            storage_mode,
            schema_json,
        })
        .collect();
    Ok(vec![ServerMsg::ResourceTypes { items }])
}

/// 某 scope 的展示名（也是资源行的 name）。
fn scope_name(scope: &str) -> &'static str {
    match scope {
        SCOPE_HR => "人事资源",
        SCOPE_IT => "IT资源",
        _ => "身份库资源",
    }
}

/// 取（或登记）某 scope 的资源本体 id。
///
/// 三类资源（人事 / IT / 身份库）各自是 `main.resources` 的一行，`kind_id` 指向
/// `resource_types` 的 `res_hr` / `res_it` / `res_identity`，`ref_id=0`。
/// 首次登记时的 owner 取旧 `block_readers` 的 own 行（老库可能已移交），
/// 没有则 0 号（PANGU，万物起源）。
pub(crate) fn scope_resource_id(state: &AppState, scope: &str) -> Result<i64> {
    ensure_tables(state)?;
    let name = scope_name(scope);
    let code = format!("res_{scope}");
    // 先联表判存在：命中即返回。资源已在库时连类型行都不必再查，
    // 读路径（is_reader → 这里）就不会每次都白跑一遍 type_id。
    {
        let db = state.db.lock().unwrap();
        let hit: Option<i64> = db
            .query_row(
                "SELECT r.id FROM main.resources r \
                 JOIN main.resource_types t ON t.id=r.kind_id \
                 WHERE t.code=?1 AND r.ref_id=0 LIMIT 1",
                params![code],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = hit {
            return Ok(id);
        }
    }
    let kind = crate::flow_engine::type_id(
        state,
        &code,
        name,
        crate::flow_engine::STORAGE_INCREMENTAL,
    )?;
    // 三类资源**开天时都归盘古代持**（用户 2026-12-07 定调）：身份库不是一上来    // 就归服务器，而是开天初期由盘古持有，开天后经盘古移交交给「保存它的那台
    // 服务器」（`Server:id`，可能多台、但身份库只一处，该处就是网页端服务端）。
    // 所以这里统一读已有 own 行——老库已移交就取移交后的 owner，缺省 0 号。
    let owner: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT principal_id FROM res.block_readers WHERE scope=?1 AND role=?2",
            params![scope, ROLE_OWN],
            |r| r.get(0),
        )
        .unwrap_or(PANGU_ID)
    };
    let fresh = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(IdKind::Resource).as_i64()
    };
    crate::flow_engine::ensure_resource(state, fresh, kind, 0, 0, owner, name)?;
    let db = state.db.lock().unwrap();
    // own 行与资源归属保持一致：开天归 0 号，交服务器后归 Server:id。
    db.execute(
        "INSERT OR REPLACE INTO res.block_readers (scope,resource_id,principal_id,role) \
         VALUES (?1,0,?2,?3)",
        params![scope, owner, ROLE_OWN],
    )?;
    db.query_row(
        "SELECT id FROM main.resources WHERE kind_id=?1 AND ref_id=0 LIMIT 1",
        params![kind],
        |r| r.get(0),
    )
    .map_err(|e| anyhow!("资源登记失败（scope={scope}）：{e}"))
}

/// 资源路由：`(资源 id, 拥有者, 显式绑定的修改终端)`。
///
/// `terminal_id = 0` 表示该资源尚未显式绑机，判权侧按「owner 名下第一个真实终端」
/// 推导（用户 2026-12-06：「拥有的第一个终端就是资源修改终端」）。移交完成后
/// `terminal_id` 会被写成具体终端，此后判定就锁在那台机器上，不再随设备增减漂移。
pub(crate) fn resource_route(
    state: &AppState,
    scope: &str,
) -> Result<(i64, i64, Option<i64>)> {
    let id = scope_resource_id(state, scope)?;
    let db = state.db.lock().unwrap();
    let (owner, term): (i64, i64) = db.query_row(
        "SELECT owner_id, terminal_id FROM main.resources WHERE id=?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((id, owner, if term == 0 { None } else { Some(term) }))
}

/// 某 scope 的拥有人（`main.resources.owner_id`，唯一真源）。
pub(crate) fn resource_owner(state: &AppState, scope: &str) -> Result<Option<i64>> {
    Ok(Some(resource_route(state, scope)?.1))
}

/// 播种三类资源本体（启动时调一次，保证判权与读者名单开箱可用）。
///
/// 进程内幂等：`scope_resource_id` 只建不覆盖，成功一次后本进程不再进库。
/// 读路径（`is_reader`）每次读块都会经过这里，不加标记就是纯白工；
/// 标记**不缓存 owner**，移交后的归属仍每次从 `resources.owner_id` 现读。
pub(crate) fn ensure_scope_resources(state: &AppState) -> Result<()> {
    if *state.scope_ready.lock().unwrap() {
        return Ok(());
    }
    for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY] {
        scope_resource_id(state, scope)?;
    }
    // own 行与 `resources.owner_id` 必须一致且每个 scope 只有一条（多 own 会让
    // 读清单与判权各认一个主人）。以资源表为准收敛：身份库开天归盘古、移交后
    // 归服务器，两种状态都靠这条收敛成立，不做「恒为服务器」的特判。
    {
        let db = state.db.lock().unwrap();
        for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY] {
            let owner: Option<i64> = db
                .query_row(
                    "SELECT r.owner_id FROM main.resources r \
                     JOIN main.resource_types t ON t.id=r.kind_id \
                     WHERE t.code=?1 AND r.ref_id=0 LIMIT 1",
                    params![format!("res_{scope}")],
                    |r| r.get(0),
                )
                .ok();
            let Some(owner) = owner else { continue };
            // 资源表是唯一真源：哪怕 owner 是 0 号（开天代持），也按它收敛，
            // 保证每个 scope 只有一条 own 行。
            db.execute(
                "INSERT OR REPLACE INTO res.block_readers (scope,resource_id,principal_id,role) \
                 VALUES (?1,0,?2,?3)",
                params![scope, owner, ROLE_OWN],
            )?;
            db.execute(
                "DELETE FROM res.block_readers \
                 WHERE scope=?1 AND role=?2 AND resource_id=0 AND principal_id<>?3",
                params![scope, ROLE_OWN, owner],
            )?;
        }
    }
    *state.scope_ready.lock().unwrap() = true;
    Ok(())
}

/// IT 资源块上传入口（拥有者设备写权校验 → 存链 → 投影 → 触发身份快照）。
///
/// - 写权唯一路径：与人事块共用 `check_write_auth`——登录且设备 owner = 登录者；
///   盘的初始 own=0 放行仅属建库阶段，**1 号不写资源块**（它只发流程，见 api_flow）。
/// - 存储与投影：`start=0` 全量包先归档；投影出的资产明细写 `res.it_assets`。
/// - 触发：服务器作为读者，块落库后立即重投影身份库全量块（见定稿 7.2）。
pub(crate) fn push_it_block(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &WireDelta,
) -> Result<Vec<ServerMsg>> {
    let uploader =
        crate::api_sync::check_write_auth(state, session, device_id, SCOPE_IT)?;
    ensure_tables(state)?;

    let is_full = block.id == "0";
    let payload = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    let chain = chain_table(SCOPE_IT);
    let hist = history_table(SCOPE_IT);
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        if is_full {
            tx.execute(
                &format!(
                    "INSERT INTO res.{hist} \
                     (seq,start,next_id,block,device_id,uploader,created_at,archived_at) \
                     SELECT seq,start,next_id,block,device_id,uploader,created_at,?1 FROM res.{chain}"
                ),
                params![now],
            )?;
            tx.execute(&format!("DELETE FROM res.{chain}"), [])?;
        }
        tx.execute(
            &format!(
                "INSERT INTO res.{chain} (start,next_id,block,device_id,uploader,created_at) \
                 VALUES (?1,?2,?3,?4,?5,?6)"
            ),
            params![block.id, block.next_id, payload, device_id, uploader, now],
        )?;
        tx.commit()?;
    }

    let assets = project_it_block(block)?;
    store_projected_assets(state, &assets)?;
    // IT 块同时更新 IT 源库的完整字段：资产列进 terminals，锚点/归属/state 同步。
    store_projected_source_terminals(state, block)?;
    // 服务器读者：从源库重投影身份副本（锚点+owner+state 进 11 列 terminals）。
    {
        let db = state.db.lock().unwrap();
        a11::db::project_sources(&db)?;
    }
    state.audit(
        "it_block_projected",
        &uploader,
        &format!(
            "assets={} block_end={} device={}",
            assets.len(),
            block.next_id,
            device_id
        ),
    );
    // 服务器读者：IT 块落库后重投影身份库全量块（幂等，链上恒 1 块）。
    emit_identity_snapshot(state)?;
    Ok(vec![])
}

/// IT 块拉取入口：读者校验后复用通用链拉取。
pub(crate) fn pull_it_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：设备已确认且其拥有人可读；人的范围由客户端执行。
    if !crate::api_device::can_read_scope(state, session, SCOPE_IT)? {
        return Err(anyhow!("无权读取 IT 资源块"));
    }
    let me = to_raw(&session.current_uid()?)?;
    pull_scope_blocks(state, SCOPE_IT, me, since, limit)
}

/// 身份块拉取入口：全体可读，仅需登录；链空时首次生成一份（避免空副本）。
pub(crate) fn pull_identity_block_for(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：身份副本全员可读，但设备必须确认且其拥有人可读。
    if !crate::api_device::can_read_scope(state, session, SCOPE_IDENTITY)? {
        return Err(anyhow!("无权读取身份副本块"));
    }
    ensure_tables(state)?;
    let chain = chain_table(SCOPE_IDENTITY);
    let n: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(&format!("SELECT COUNT(*) FROM res.{chain}"), [], |r| r.get(0))?
    };
    if n == 0 {
        emit_identity_snapshot(state)?;
    }
    pull_identity_block(state)
}

/// 列出「我有 own 权限、尚未绑定修改终端」的资源（拥有人登录后勾选）。
///
/// 用户 2026-12-06 定调：IT 确认设备入库后，**由拥有人本人**决定哪些资源
/// 用这台机器改；不再默默取「名下第一个终端」。
pub(crate) fn list_unbound_resources(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    ensure_scope_resources(state)?;
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT r.id, r.name, t.code FROM main.resources r \
         JOIN main.resource_types t ON t.id=r.kind_id \
         WHERE r.owner_id=?1 AND r.terminal_id=0 AND r.state=1 ORDER BY r.id",
    )?;
    let resources = stmt
        .query_map(params![me], |r| {
            Ok(ResourceView {
                id: to_wire(r.get(0)?),
                name: r.get(1)?,
                kind: r.get(2)?,
                terminal_id: "0".to_string(),
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(vec![ServerMsg::UnboundResources { resources }])
}

/// 把资源绑到当前设备（成为它的「资源修改终端」）。
///
/// 三重校验，缺一不可：**资源归我**、**设备归我且已确认入库**、**资源尚未绑定**。
/// 已绑定的资源不在这里改绑——换机走六步移交，否则写权会在两台机器之间摇摆。
pub(crate) fn bind_resource(
    state: &AppState,
    session: &Arc<Session>,
    resource_id: &str,
    device_id: &str,
) -> Result<Vec<ServerMsg>> {
    let uploader = session.current_uid()?;
    let me = to_raw(&uploader)?;
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    let rid = resource_id
        .parse::<i64>()
        .map_err(|_| anyhow!("资源 id 非法：{resource_id}"))?;
    ensure_scope_resources(state)?;
    let (tid, dev_owner) = {
        let db = state.db.lock().unwrap();
        let (tid, owner, _state) = crate::api_sync::recognized_device(&db, device_id)?;
        (tid, owner)
    };
    if dev_owner != me {
        return Err(anyhow!(
            "这台设备不属于你（设备 owner={}），不能绑定为你的资源修改终端",
            to_wire(dev_owner)
        ));
    }
    {
        let db = state.db.lock().unwrap();
        let row: Option<(i64, i64)> = db
            .query_row(
                "SELECT owner_id, terminal_id FROM main.resources WHERE id=?1",
                params![rid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        let (owner, bound) = row.ok_or_else(|| anyhow!("资源不存在：{resource_id}"))?;
        if owner != me {
            return Err(anyhow!(
                "你不是该资源的拥有者（owner={}），不能绑定",
                to_wire(owner)
            ));
        }
        if bound != 0 {
            return Err(anyhow!(
                "该资源已绑定修改终端 {}；换机请由该终端发起移交",
                to_wire(bound)
            ));
        }
        db.execute(
            "UPDATE main.resources SET terminal_id=?1 WHERE id=?2 AND terminal_id=0",
            params![tid, rid],
        )?;
    }
    state.audit(
        "resource_bound",
        &uploader,
        &format!("resource={} terminal={}", to_wire(rid), to_wire(tid)),
    );
    Ok(vec![ServerMsg::ResourceBound {
        resource_id: to_wire(rid),
        device_id: device_id.trim().to_string(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::RESOURCE_ID_IT;
    use a11::rusqlite::Connection;
    /// 在临时库上实跑建表 SQL，确认 schema 限定的 CREATE INDEX 语法正确、
    /// 表/索引齐全（防止只在编译期通过、运行期建表失败）。
    #[test]
    fn resource_tables_create_and_seed_sql_is_valid() {
        let dir = std::env::temp_dir().join(format!(
            "a11_res_tbl_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let idb = dir.join("a11_identity.db");
        {
            let c = Connection::open(&idb).unwrap();
            c.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE users(id INTEGER PRIMARY KEY);").unwrap();
            let res = dir.join("a11_resource.db");
            c.execute(
                "ATTACH DATABASE ?1 AS res",
                params![res.to_string_lossy().as_ref()],
            )
            .unwrap();
            c.execute_batch("PRAGMA res.journal_mode=WAL;").unwrap();

            // 直接执行生产用的建表 SQL（与 ensure_tables 同一份，杜绝漂移）
            for stmt in schema_statements() {
                c.execute_batch(&stmt).unwrap();
            }

            // seed readers：三类 own 挂 0 号，幂等
            for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY] {
                c.execute(
                    "INSERT OR IGNORE INTO res.block_readers \
                     (scope, resource_id, principal_id, role) VALUES (?1, 0, ?2, ?3)",
                    params![scope, PANGU_ID, ROLE_OWN],
                )
                .unwrap();
            }
            let n: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM res.block_readers WHERE role=?1",
                    params![ROLE_OWN],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 3, "三类资源 own 初始挂 0 号");

            for t in ["block_readers", "it_chain", "it_chain_history", "identity_chain", "identity_chain_history", "it_assets"] {
                let x: i64 = c
                    .query_row(
                        "SELECT COUNT(*) FROM res.sqlite_master WHERE type='table' AND name=?1",
                        params![t],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(x, 1, "缺少表 {t}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chain_and_history_names() {
        assert_eq!(chain_table(SCOPE_IT), "it_chain");
        assert_eq!(history_table(SCOPE_IT), "it_chain_history");
        assert_eq!(chain_table(SCOPE_IDENTITY), "identity_chain");
        assert_eq!(history_table(SCOPE_IDENTITY), "identity_chain_history");
    }

    #[test]
    fn roles_and_scopes() {
        assert_eq!(ROLE_OWN, 1);
        assert_eq!(ROLE_READ, 2);
        assert_eq!(PANGU_ID, 0);
    }

    #[test]
    fn project_it_block_picks_asset_cols_skips_fingerprints() {
        use base64::Engine;
        // Terminal kind(0x0001) 的资源 id，payload 含资产列 + 指纹列 + 未知列。
        let tid = (0x0001u64 << 48) | 100;
        let fields = serde_json::json!({
            "__rid": tid,
            "terminal_id": tid,
            "cpu_model": "i7-12700",
            "brand_model": "Dell OptiPlex",
            "memory": "16GBx2",
            "machine_guid": "SHOULD-NOT-PROJECT",
            "system_uuid": "ALSO-NO",
            "unknown_col": "drop"
        });
        let payload = base64::engine::general_purpose::STANDARD.encode(
            serde_json::to_vec(&fields).unwrap(),
        );
        let block = WireDelta {
            resource_id: block_id_to_wire(RESOURCE_ID_IT.as_i64()),
            id: "0".to_string(),
            next_id: "200".to_string(),
            changes: vec![WireChange {
                op: ChangeOp::Update.as_u8(),
                resource: block_id_to_wire(tid as i64),
                payload,
            }],
        };
        let projected = project_it_block(&block).unwrap();
        assert_eq!(projected.len(), 1);
        let p = &projected[0];
        assert_eq!(p.id, tid as i64);
        assert_eq!(p.terminal_id, tid as i64);
        let keys: Vec<&str> = p.values.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"cpu_model"));
        assert!(keys.contains(&"brand_model"));
        assert!(!keys.contains(&"machine_guid"), "指纹字段不投影");
        assert!(!keys.contains(&"system_uuid"));
        assert!(!keys.contains(&"unknown_col"), "未知列不投影");
        assert_eq!(p.values.iter().find(|(k, _)| k == "cpu_model").unwrap().1, "i7-12700");
    }

    #[test]
    fn project_it_block_delete_is_empty_values() {
        let tid = (0x0008u64 << 48) | 200; // Monitor kind
        let payload = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            serde_json::to_vec(&serde_json::json!({ "__rid": tid })).unwrap(),
        );
        let block = WireDelta {
            resource_id: block_id_to_wire(RESOURCE_ID_IT.as_i64()),
            id: "0".to_string(),
            next_id: "200".to_string(),
            changes: vec![WireChange {
                op: ChangeOp::Delete.as_u8(),
                resource: block_id_to_wire(tid as i64),
                payload,
            }],
        };
        let projected = project_it_block(&block).unwrap();
        assert_eq!(projected.len(), 1);
        assert!(projected[0].values.is_empty(), "删除投影为空字段集");
    }

    #[test]
    fn project_it_block_skips_non_asset_kinds() {
        use base64::Engine;
        let uid = (0x0000u64 << 48) | 300; // User kind：非 IT 资产，跳过
        let payload = base64::engine::general_purpose::STANDARD.encode(
            serde_json::to_vec(&serde_json::json!({ "__rid": uid })).unwrap(),
        );
        let block = WireDelta {
            resource_id: block_id_to_wire(RESOURCE_ID_IT.as_i64()),
            id: "0".to_string(),
            next_id: "200".to_string(),
            changes: vec![WireChange {
                op: ChangeOp::Insert.as_u8(),
                resource: block_id_to_wire(uid as i64),
                payload,
            }],
        };
        assert!(project_it_block(&block).unwrap().is_empty());
    }

    /// 建一个挂了 res 库的临时连接（含建表 SQL + terminals 骨架）。
    fn temp_conn(tag: &str) -> (rusqlite::Connection, std::path::PathBuf) {
        use a11::rusqlite::Connection;
        let dir = std::env::temp_dir().join(format!(
            "a11_anon_test_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let c = Connection::open(dir.join("main.db")).unwrap();
        c.execute_batch(
            "CREATE TABLE terminals(id INTEGER PRIMARY KEY, owner INTEGER, state INTEGER, \
             machine_guid BLOB);",
        )
        .unwrap();
        c.execute(
            "ATTACH DATABASE ?1 AS res",
            params![dir.join("res.db").to_string_lossy().as_ref()],
        )
        .unwrap();
        for stmt in schema_statements() {
            c.execute_batch(&stmt).unwrap();
        }
        (c, dir)
    }

    /// 移交只改 `resources.owner_id` 一列：块链、读者名单都不动（唯一真源）。
    #[test]
    fn resource_owner_is_single_source_of_truth() {
        let (c, dir) = temp_conn("own");
        c.execute_batch(a11::db::RESOURCE_MODEL_SCHEMA).unwrap();
        c.execute(
            "INSERT INTO main.resource_types (id,code,name,storage_mode) \
             VALUES (1,'res_it','IT资源',1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO main.resources (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (10,'IT资源',1,0,0,0,1,1)",
            [],
        )
        .unwrap();
        let owner = |c: &Connection| -> i64 {
            c.query_row("SELECT owner_id FROM main.resources WHERE id=10", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(owner(&c), 0, "建库阶段归 0 号（PANGU）");
        // 移交 = 原子 move 一列；资源行之外没有任何地方记归属。
        c.execute("UPDATE main.resources SET owner_id=?1 WHERE id=10", params![990i64])
            .unwrap();
        assert_eq!(owner(&c), 990);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
