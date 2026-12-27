//! IT 资源增量链与身份增量（服务器作为读者，投影生成资源调度中心副本）。
//!
//! # 定位（知识库《IT资源库与服务器身份设计定稿说明》）
//!
//! - 三类资源（人事 / IT / 资源调度中心）**初始拥有人都是 11 号（PANGU，万物起源）**；
//!   移交模块实现后，own 从 11 号移交给真实拥有人（资源调度中心→Server、IT→IT管理员）。
//! - 服务器对 `hr` / `it` / `info` 是读者（read），读增量后提取有用部分投影进资源调度中心；
//!   中心由服务器拥有（own），生成全量身份增量供全体拉取。
//! - 架构定调（2026-12-14）：增量的唯一真源是 `chain` 库（a11_chain.db）的三条链；
//!   当前增量链仍暂存 `res` schema（沿用 chain.deltas 幂等建表），下一批迁到 `chain` 库。
//!   **不碰中心结构、不动建库权**。
//! - 身份增量：写 `chain.deltas`（scope=identity），每次全量包（`start=0`）触发旧增量归档，
//!   链上恒 1 增量（与人事链同规律，非特例）。
//!
//! # 读者表
//!
//! `main.block_readers(scope, resource_id, principal_id, role)` 统一表达 own/read，
//! 服务器用独立 `Server:id`，不复用 PANGU（`User:11`）。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::db::PANGU_ID;
use a11::model::{
    block_id_to_wire, ResourceTypeView, ResourceView, ServerMsg, Delta,
    RESOURCE_ID_HR, RESOURCE_ID_IDENTITY, RESOURCE_ID_INFO, RESOURCE_ID_IT,
    RESOURCE_ID_SCHEDULE,
};
use a11::util::{to_raw, to_wire};

use crate::state::{AppState, Session};

/// 增量读者角色：1=own（会话资源等仍写读者表），2=read（只读投递名单）。
/// 广义资源的 own 由 `resources.owner_id` 表达，不再写读者表；chat 等仍用本表。
pub(crate) const ROLE_OWN: i64 = 1;
pub(crate) const ROLE_READ: i64 = 2;

/// 四类广义资源的包级锚点 i64（= resources 行 id，去 scope 后统一用它路由/判权）。
/// scope 字符串仅作显示别名与协议历史口径，内部一律用锚点。
pub(crate) const RES_HR: i64 = RESOURCE_ID_HR.as_i64();
pub(crate) const RES_IT: i64 = RESOURCE_ID_IT.as_i64();
pub(crate) const RES_SCHEDULE: i64 = RESOURCE_ID_SCHEDULE.as_i64();
pub(crate) const RES_INFO: i64 = RESOURCE_ID_INFO.as_i64();

/// 增量链单表名（2026-12-15 四链合并，原 `{scope}_chain` 已废除）。
/// 逻辑分区用 `deltas.scope` 列；结构唯一真源在 `a11::schema::chain_schema()`。
pub(crate) const DELTAS_TABLE: &str = "deltas";
pub(crate) const DELTAS_HISTORY_TABLE: &str = "deltas_history";

/// 资源库建表 SQL（纯函数，供生产建表与单测共用，杜绝两份 SQL 漂移）。
///
/// 增量链表（`chain.deltas` / `chain.deltas_history` / `chain.cursors`）由
/// [`a11::schema::chain_schema`] 统一建，这里只管中心库 main 的表。
fn schema_statements() -> Vec<String> {
    // 认定锚点表 macs / disks 在中心 main（IT 资产副本 it_terminals/monitors/it_assets 已废除）。
    vec![a11::db::it_ledger_schema(), concat!(
        "CREATE TABLE IF NOT EXISTS main.block_readers (",
        "resource_id INTEGER NOT NULL,",
        "principal_id INTEGER NOT NULL,",
        "role INTEGER NOT NULL,",
        "PRIMARY KEY (resource_id, principal_id)",
        ");",
        "CREATE INDEX IF NOT EXISTS idx_block_readers_principal ",
        "ON block_readers(principal_id, resource_id);",
    ).to_string()]
}

/// 幂等建资源库表：中心库读者名单 + 增量链单表（`chain` 库）。
///
/// **判权不在这里**：own 写成 `main.resources.owner_id`（唯一真源，见
/// [`resource_owner`]）。链表结构与建库共用同一份 [`a11::schema::chain_schema`]。
pub(crate) fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    for stmt in schema_statements() {
        db.execute_batch(&stmt)?;
    }
    // 增量链单表：与建库同源的幂等 DDL（老库合并后重复执行无副作用）。
    db.execute_batch(&a11::schema::chain_schema())?;
    Ok(())
}

/// 某 principal 是否是某锚点资源的读者。
///
/// 两个来源、一条语义：**资源拥有人天然可读**（`resources.owner_id`，唯一真源），
/// 其余按 `block_readers` 的 read 行（投递名单）。own 由 owner_id 表达，不再写读者表。
/// `resource_id` 为锚点完整 i64——与 `resources.id` 同一维度，scope 字符串退场。
pub(crate) fn is_reader(state: &AppState, resource_id: i64, principal_id: i64) -> Result<bool> {
    ensure_tables(state)?;
    let db = state.db.lock().unwrap();
    let owned: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.resources WHERE id=?1 AND owner_id=?2",
        params![resource_id, principal_id],
        |r| r.get(0),
    )?;
    if owned > 0 {
        return Ok(true);
    }
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.block_readers WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
        params![resource_id, principal_id, ROLE_READ],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// 拉取某锚点资源的当前增量链（按 seq 升序）。读者需通过 `is_reader` 校验，由调用方做。
///
/// `resource_id` 为锚点 i64，单表 deltas 按它的 wire 串逻辑分区。`since` 为 seq 游标，
/// 空表示从链头，`limit` 限 1..=200。
pub(crate) fn pull_scope_blocks(
    state: &AppState,
    resource_id: i64,
    me: i64,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    ensure_tables(state)?;
    let rid_wire = block_id_to_wire(resource_id);
    let cursor: i64 = if since.is_empty() {
        0
    } else {
        since.parse().unwrap_or(0)
    };
    let take = limit.clamp(1, 200);
    let (rows, has_more) = {
        let db = state.db.lock().unwrap();
        // 单表 deltas 按 resource_id 分区。投递过滤：公开包（target_user=0）人人可拉；
        // 定向包只给目标本人——目标设备出现前谁都拉不到（流程一直挂着）。
        let mut stmt = db.prepare(
            "SELECT seq, payload FROM chain.deltas \
             WHERE resource_id=?1 AND seq > ?2 AND (target_user=0 OR target_user=?3) \
             ORDER BY seq LIMIT ?4",
        )?;
        let all: Vec<(i64, String)> = stmt
            .query_map(params![rid_wire, cursor, me, (take + 1) as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = all.len() > take;
        (all.into_iter().take(take).collect::<Vec<_>>(), more)
    };
    let cursor = rows.last().map(|(s, _)| s.to_string()).unwrap_or_default();
    let deltas = rows
        .into_iter()
        .filter_map(|(_, json)| serde_json::from_str(&json).ok())
        .collect();
    Ok(vec![ServerMsg::HrDeltas { deltas, has_more, cursor }])
}

/// 由全量快照构造身份增量：payload 直接是快照 JSON 文本，不套 RawChange/op 标记。
fn identity_snapshot_delta(snapshot: &serde_json::Value, now: i64) -> Result<a11::model::Delta> {
    // 包级 resource_id = 资源调度中心固定资源锚点（这是谁的货）。
    Ok(a11::model::Delta::from_value(
        RESOURCE_ID_IDENTITY,
        a11::model::SystemTimeId::new(0).to_id(a11::model::IdKind::Delta),
        a11::model::SystemTimeId::new(now).to_id(a11::model::IdKind::Delta),
        snapshot,
    )?)
}

/// 生成并写入一份资源调度中心全量副本增量（服务器投影产物，移交后 own=Server）。
///
/// - 内容 = users + departments 视图 JSON（资源调度中心默认协议，见定稿 6.7）；
/// - 传输 = 通讯录体积有限，按**全增量**传整份快照，不带修改标记（不做逐条
///   Insert/Update/Delete 的 `ChangeOp` 净变化）——payload 直接就是
///   `{"users":[...],"departments":[...]}` 文本，收方整份替换；
/// - 形态 = 全量包（`start=0`），写 chain.deltas 前先把当前链整表转入历史表，
///   因此链上恒 1 增量（与人事链全量包同规律，见定稿 4.5）；
/// - 幂等：同一毫秒内重复生成只保留最新一条增量。
pub(crate) fn emit_identity_snapshot(state: &AppState) -> Result<()> {
    ensure_tables(state)?;
    let users = crate::query::users_snapshot(state)?;
    let departments = crate::query::departments_snapshot(state)?;
    let snapshot = serde_json::json!({ "users": users, "departments": departments });

    let now = a11::util::datetime_i64();
    let block = identity_snapshot_delta(&snapshot, now)?;
    let block_json = serde_json::to_string(&block)?;
    let next_id_wire = block_id_to_wire(block.next_id.time_bits());

    // 资源调度中心锚点 wire（单表 deltas 的分区键）。
    let rid_wire = block_id_to_wire(RESOURCE_ID_IDENTITY.as_i64());
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    // 全量包：本资源的旧链转历史，再写入新的增量（清缓存语义）。
    tx.execute(
        "INSERT INTO chain.deltas_history \
         (seq,resource_id,id,next_id,payload,device_id,uploader,created_at,archived_at) \
         SELECT seq,resource_id,id,next_id,payload,device_id,uploader,created_at,?1 \
         FROM chain.deltas WHERE resource_id=?2",
        params![now, rid_wire],
    )?;
    tx.execute(
        "DELETE FROM chain.deltas WHERE resource_id=?1",
        params![rid_wire],
    )?;
    tx.execute(
        "INSERT INTO chain.deltas (resource_id,id,next_id,payload,device_id,uploader,created_at) \
         VALUES (?1,'0',?2,?3,'server','server',?4)",
        params![rid_wire, next_id_wire, block_json, now],
    )?;
    tx.commit()?;
    drop(db);
    state.audit("identity_snapshot", "server", &format!("全量身份增量 next_id={next_id_wire}"));
    Ok(())
}

/// 拉取当前资源调度中心全量副本增量（读者=全体；网页/A11桌面本地副本）。
///
/// 身份链恒 1 增量，无需 since 分页；payload 直接是 `{"users","departments"}` 快照文本，
/// 收方整份替换（通讯录全增量，不带修改标记）。
pub(crate) fn pull_identity_block(state: &AppState) -> Result<Vec<ServerMsg>> {
    ensure_tables(state)?;
    let rid_wire = block_id_to_wire(RESOURCE_ID_IDENTITY.as_i64());
    let db = state.db.lock().unwrap();
    let rows: Vec<String> = {
        let mut stmt = db.prepare(
            "SELECT payload FROM chain.deltas WHERE resource_id=?1 ORDER BY seq DESC LIMIT 1",
        )?;
        stmt.query_map(params![rid_wire], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    drop(db);
    let deltas = rows
        .into_iter()
        .filter_map(|json| serde_json::from_str::<Delta>(&json).ok())
        .collect();
    Ok(vec![ServerMsg::Deltas { deltas, has_more: false }])
}

/// 列出全部资源类型（响应 ClientMsg::ListResourceTypes）。
///
/// 资源类型是数据、id 即插件号；内置 IdKind 不在此表。任何登录用户可读
/// （清单只用于A11桌面按类型装载插件、决定界面入口，不含权限——写权仍A11服务判）。
pub(crate) fn list_resource_types(state: &AppState) -> Result<Vec<ServerMsg>> {
    let db = state.db.lock().unwrap();
    let rows = a11::resource_types::list_resource_types(&db)?;
    let items = rows
        .into_iter()
        .map(|(id, code, name, storage_mode, schema_json)| ResourceTypeView {
            version: a11::resource_types::plugin_version(&db, id)
                .unwrap_or(None)
                .unwrap_or(id as u64),
            id: id.to_string(),
            code,
            name,
            storage_mode,
            schema_json,
        })
        .collect();
    Ok(vec![ServerMsg::ResourceTypes { items }])
}

/// 拉取需更新的插件全量修改包（响应 `PullPluginPackages`）。
///
/// 权限口径（用户 2026-12-11 定稿）：按拥有者 / 读者权限分发——只对当前会话
/// 可读的资源类型下发插件包；内置 IdKind 与 chat（代码内置，非插件）不分发。
/// 版本口径：`server_info(plugin_version:<id>)` 优先，缺省 = id；**越大越高**。
/// 只回本地版本落后的包（差量），载荷即 `schema_json` 全量修改包。
pub(crate) fn pull_plugin_packages(
    state: &AppState,
    session: &Session,
    local: &[a11::model::PluginVersion],
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 客户端上报的本地版本：解析失败的项忽略（出错不阻断整批分发）。
    let mut local_ver: std::collections::BTreeMap<i64, u64> = std::collections::BTreeMap::new();
    for v in local {
        if let Ok(id) = v.type_id.parse::<i64>() {
            local_ver.insert(id, v.version);
        }
    }

    // 先在持锁期读完类型行与版本，立即释放 db guard——权限判定（can_read_resource
    // → is_reader）内部还要锁 db，持锁调用会自锁死。
    let candidates: Vec<(i64, String, String, String, u64)> = {
        let db = state.db.lock().unwrap();
        a11::resource_types::list_resource_types(&db)?
            .into_iter()
            .map(|(id, code, name, _storage_mode, schema_json)| {
                let version = a11::resource_types::plugin_version(&db, id)
                    .unwrap_or(None)
                    .unwrap_or(id as u64);
                (id, code, name, schema_json, version)
            })
            .collect()
    };

    // 权限判定：保留会话可读的类型（can_read_resource 内部会锁 db，故在释放 guard 后）。
    let mut visible = Vec::new();
    for (id, code, name, schema_json, version) in candidates {
        if code == "chat" {
            continue; // 代码内置聊天类型，非插件，不分发
        }
        if let Some(res_id) = resource_anchor_for_code(&code) {
            if !crate::api_device::can_read_resource(state, session, res_id)? {
                continue;
            }
        }
        visible.push((id, code, name, schema_json, version));
    }
    let items = select_plugin_updates(visible, &local_ver);
    Ok(vec![ServerMsg::PluginPackages { items }])
}

/// 从可见类型里挑出本地版本落后的包（纯函数，便于单测差量与 chat 排除）。
///
/// 入参 `visible` 已排除 chat；这里再防一道（防御性），并按 `local` 比较版本。
fn select_plugin_updates(
    visible: Vec<(i64, String, String, String, u64)>,
    local: &std::collections::BTreeMap<i64, u64>,
) -> Vec<a11::model::PluginPackageView> {
    visible
        .into_iter()
        .filter(|(id, code, _, _, version)| {
            code != "chat" && *version > local.get(id).copied().unwrap_or(0)
        })
        .map(|(id, code, name, schema_json, version)| a11::model::PluginPackageView {
            type_id: id.to_string(),
            code,
            name,
            version,
            payload: schema_json,
        })
        .collect()
}

/// 资源类型 code → 广义资源锚点 id（判可见权限用）。chat / 流程模板返回 None。
fn resource_anchor_for_code(code: &str) -> Option<i64> {
    match code {
        "res_hr" => Some(RES_HR),
        "res_it" => Some(RES_IT),
        "res_identity" => Some(RES_SCHEDULE),
        "res_info" => Some(RES_INFO),
        _ => None,
    }
}

/// 锚点资源的展示名（也是 resources 行的 name）。
fn resource_name(resource_id: i64) -> &'static str {
    match resource_id {
        RES_HR => "人事资源",
        RES_IT => "IT资源",
        RES_INFO => "信息中心资源",
        RES_SCHEDULE => "资源调度中心",
        _ => "资源",
    }
}

/// 锚点资源对应的 resource_types.code（开天播种用）。
fn resource_code(resource_id: i64) -> Option<&'static str> {
    match resource_id {
        RES_HR => Some("res_hr"),
        RES_IT => Some("res_it"),
        RES_INFO => Some("res_info"),
        RES_SCHEDULE => Some("res_identity"),
        _ => None,
    }
}

/// 确保锚点资源行存在（兼容老库：开天已播种则命中即返回，缺失则补种 owner=0）。
///
/// 去 scope 后 `resources.id` 即锚点 i64，不再发号建行。新库由盘古建库时播种，
/// 这里只做兜底幂等补种，避免A11服务打开老库时查不到锚点行。
fn ensure_anchor_resource(state: &AppState, resource_id: i64) -> Result<()> {
    ensure_tables(state)?;
    let exists: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM main.resources WHERE id=?1", params![resource_id], |r| r.get(0))?
    };
    if exists > 0 {
        return Ok(());
    }
    let code = resource_code(resource_id)
        .ok_or_else(|| anyhow!("未知的锚点 resource_id={resource_id}"))?;
    let kind = crate::flow_engine::type_id(state, code, resource_name(resource_id), 1)?;
    crate::flow_engine::ensure_resource(state, resource_id, kind, 0, 0, PANGU_ID, resource_name(resource_id))
}

/// 资源路由：`(资源 id, 拥有者, 显式绑定的修改终端)`。
///
/// `resource_id` 为锚点 i64（= resources.id）。`terminal_id = 0` 表示尚未显式绑机，
/// 判权侧按「owner 名下第一个真实终端」推导；移交后写成具体终端，判定锁在那台机器。
pub(crate) fn resource_route(
    state: &AppState,
    resource_id: i64,
) -> Result<(i64, i64, Option<i64>)> {
    ensure_anchor_resource(state, resource_id)?;
    let db = state.db.lock().unwrap();
    let (owner, term): (i64, i64) = db.query_row(
        "SELECT owner_id, terminal_id FROM main.resources WHERE id=?1",
        params![resource_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((resource_id, owner, if term == 0 { None } else { Some(term) }))
}

/// 某锚点资源的拥有人（`main.resources.owner_id`，唯一真源）。
pub(crate) fn resource_owner(state: &AppState, resource_id: i64) -> Result<Option<i64>> {
    Ok(Some(resource_route(state, resource_id)?.1))
}

/// 确保四类锚点资源可用（启动时调一次，兼容老库补种）。
///
/// 进程内幂等：开天已播种则本进程不再进库；标记不缓存 owner，移交后归属仍现读。
pub(crate) fn ensure_scope_resources(state: &AppState) -> Result<()> {
    if *state.scope_ready.lock().unwrap() {
        return Ok(());
    }
    for id in [RES_HR, RES_IT, RES_SCHEDULE, RES_INFO] {
        ensure_anchor_resource(state, id)?;
    }
    *state.scope_ready.lock().unwrap() = true;
    Ok(())
}

/// IT 资源增量上传入口（拥有者设备写权校验 → 存链 → 投影 → 触发身份快照）。
///
/// - 写权唯一路径：与人事增量共用 `check_write_auth`——登录且设备 owner = 登录者；
///   盘的初始 own=0 放行仅属建库阶段，**1 号不写资源增量**（它只发流程，见 api_flow）。
/// - 存储与投影：`start=0` 全量包先归档；资产明细随包进链，不再落 it_assets。
/// - 触发：服务器作为读者，增量落库后立即重投影资源调度中心全量包（见定稿 7.2）。
pub(crate) fn push_it_block(
    state: &AppState,
    session: &Arc<Session>,
    machine_guid: &a11::I128,
    block: &Delta,
) -> Result<Vec<ServerMsg>> {
    let uploader =
        crate::api_sync::check_write_auth(state, session, machine_guid, RES_IT)?;
    ensure_tables(state)?;

    let is_full = block.id.time_bits() == 0;
    // Delta 自定义 serde 直接产出 Web 增量 JSON，不再中转。
    let payload = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    let rid_wire = block_id_to_wire(block.resource_id.as_i64());
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        if is_full {
            tx.execute(
                "INSERT INTO chain.deltas_history \
                 (seq,resource_id,id,next_id,payload,device_id,uploader,created_at,archived_at) \
                 SELECT seq,resource_id,id,next_id,payload,device_id,uploader,created_at,?1 \
                 FROM chain.deltas WHERE resource_id=?2",
                params![now, rid_wire],
            )?;
            tx.execute(
                "DELETE FROM chain.deltas WHERE resource_id=?1",
                params![rid_wire],
            )?;
        }
        tx.execute(
            "INSERT INTO chain.deltas \
             (resource_id,id,next_id,payload,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                rid_wire,
                block_id_to_wire(block.id.time_bits()),
                block_id_to_wire(block.next_id.time_bits()),
                payload, machine_guid.to_wire(), uploader, now
            ],
        )?;
        tx.commit()?;
    }

    // 服务器只存链、不落 IT 资产关系副本（2026-12-14 定调）：
    // it_terminals / it_assets / monitors 已废除，资产信息随 0 包进 chain.deltas。
    // 增量落链后只重投影人事副本（users/departments）；设备锚点由握手/确认直接维护。
    {
        let mut db = state.db.lock().unwrap();
        a11::db::project_sources(&mut *db)?;
    }
    state.audit(
        "it_block_projected",
        &uploader,
        &format!(
            "block_end={} device={}",
            block_id_to_wire(block.next_id.time_bits()),
            machine_guid
        ),
    );
    // 服务器读者：IT 增量落库后重投影资源调度中心全量包（幂等，链上恒 1 增量）。
    emit_identity_snapshot(state)?;
    Ok(vec![])
}

/// IT 增量拉取入口：读者校验后复用通用链拉取。
pub(crate) fn pull_it_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：设备已确认且其拥有人可读；人的范围由客户端执行。
    if !crate::api_device::can_read_resource(state, session, RES_IT)? {
        return Err(anyhow!("无权读取 IT 资源增量"));
    }
    let me = to_raw(&session.current_uid()?)?;
    pull_scope_blocks(state, RES_IT, me, since, limit)
}

/// 身份增量拉取入口：全体可读，仅需登录；链空时首次生成一份（避免空副本）。
pub(crate) fn pull_identity_block_for(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：身份副本全员可读，但设备必须确认且其拥有人可读。
    if !crate::api_device::can_read_resource(state, session, RES_SCHEDULE)? {
        return Err(anyhow!("无权读取身份副本增量"));
    }
    ensure_tables(state)?;
    let n: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT COUNT(*) FROM chain.deltas WHERE resource_id=?1",
            params![block_id_to_wire(RESOURCE_ID_IDENTITY.as_i64())],
            |r| r.get(0),
        )?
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
    machine_guid: &a11::I128,
) -> Result<Vec<ServerMsg>> {
    let uploader = session.current_uid()?;
    let me = to_raw(&uploader)?;
    if machine_guid.is_zero() {
        return Err(anyhow!("设备未认可：缺少 machine_guid"));
    }
    let rid = resource_id
        .parse::<i64>()
        .map_err(|_| anyhow!("资源 id 非法：{resource_id}"))?;
    ensure_scope_resources(state)?;
    let (tid, dev_owner) = {
        let db = state.db.lock().unwrap();
        let (tid, owner, _state) = crate::api_sync::recognized_device(&db, machine_guid)?;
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
        machine_guid: *machine_guid,
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let idb = dir.join("a11_center.db");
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
            let chain = dir.join("a11_chain.db");
            c.execute(
                "ATTACH DATABASE ?1 AS chain",
                params![chain.to_string_lossy().as_ref()],
            )
            .unwrap();

            // 直接执行生产用的建表 SQL（与 ensure_tables 同一份，杜绝漂移）
            for stmt in schema_statements() {
                c.execute_batch(&stmt).unwrap();
            }
            c.execute_batch(&a11::schema::chain_schema()).unwrap();

            // 去 scope：读者表初始空（own 由 resources.owner_id 表达，不写读者表）。
            let n: i64 = c
                .query_row("SELECT COUNT(*) FROM main.block_readers", [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "读者表初始无 own 行");

            let x: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='block_readers'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(x, 1, "缺少表 main.block_readers");

            for t in ["deltas", "deltas_history", "cursors"] {
                let x: i64 = c
                    .query_row(
                        "SELECT COUNT(*) FROM chain.sqlite_master WHERE type='table' AND name=?1",
                        params![t],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(x, 1, "缺少表 chain.{t}");
            }
            let x: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='it_assets'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(x, 0, "it_assets 已废除，服务器 IT 副本就是 chain.deltas 增量链");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chain_and_history_names() {
        // 四链已合并为单表；scope 降级为 deltas 的逻辑分区列。
        assert_eq!(DELTAS_TABLE, "deltas");
        assert_eq!(DELTAS_HISTORY_TABLE, "deltas_history");
    }

    /// 通讯录全增量：payload 直接是 {users,departments} 快照文本，不带修改标记。
    #[test]
    fn identity_snapshot_payload_is_plain_snapshot_not_change_list() {
        let snapshot = serde_json::json!({
            "users": [{"id": "100", "name": "张三"}],
            "departments": [{"id": "5", "name": "IT部", "parent_id": "0"}],
        });
        let delta = identity_snapshot_delta(&snapshot, 123).unwrap();

        // id=0 全量包，resource_id = 身份锚点
        assert_eq!(delta.id.time_bits(), 0);
        assert_eq!(delta.next_id.time_bits(), 123);
        assert_eq!(delta.resource_id, RESOURCE_ID_IDENTITY);

        // wire payload 就是快照文本本身（不是 [{"op":1,"payload":...}]）
        assert_eq!(delta.as_bytes(), serde_json::to_string(&snapshot).unwrap().as_bytes());
        // 整份替换：解回 serde_json::Value 即快照，不再解成 Vec<RawChange>
        let back: serde_json::Value = delta.into_value().unwrap();
        assert_eq!(back, snapshot);
        assert!(delta.into_value::<Vec<a11::model::RawChange>>().is_err(),
            "通讯录快照不应被当成变更列表（无 op 标记）");
    }

    #[test]
    fn roles_and_scopes() {
        assert_eq!(ROLE_OWN, 1);
        assert_eq!(ROLE_READ, 2);
        assert_eq!(PANGU_ID, 11);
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
        c.execute(
            "ATTACH DATABASE ?1 AS chain",
            params![dir.join("chain.db").to_string_lossy().as_ref()],
        )
        .unwrap();
        for stmt in schema_statements() {
            c.execute_batch(&stmt).unwrap();
        }
        (c, dir)
    }

    /// 移交只改 `resources.owner_id` 一列：增量链、读者名单都不动（唯一真源）。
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

    /// 插件差量分发：只回版本更高的包，chat 与非可见无关；版本相等/更低跳过。
    #[test]
    fn plugin_updates_only_newer_versions() {
        use std::collections::BTreeMap;
        let candidates = vec![
            (1, "res_hr".into(), "人事资源".into(), "{}".into(), 1u64),
            (2, "res_it".into(), "IT资源".into(), "{\"v\":2}".into(), 2u64),
            (5, "chat".into(), "通讯录聊天".into(), String::new(), 5u64),
        ];
        // 本地：hr 已是 v1（不回），it 无（回 v2），chat 装了（但也不该回）。
        let mut local = BTreeMap::new();
        local.insert(1i64, 1u64);
        local.insert(5i64, 0u64);
        let items = select_plugin_updates(candidates, &local);
        assert_eq!(items.len(), 1, "只回 it 一个包");
        assert_eq!(items[0].type_id, "2");
        assert_eq!(items[0].version, 2);
        assert_eq!(items[0].payload, "{\"v\":2}");
    }

    #[test]
    fn plugin_updates_include_lower_local_version_when_server_bumped() {
        use std::collections::BTreeMap;
        // A11服务把 res_it 版本抬到 12（server_info 覆盖），本地停在 9 → 回 12。
        let candidates = vec![(2, "res_it".into(), "IT资源".into(), "p".into(), 12u64)];
        let mut local = BTreeMap::new();
        local.insert(2i64, 9u64);
        let items = select_plugin_updates(candidates, &local);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, 12);
    }
}
