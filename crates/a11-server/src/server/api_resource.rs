//! IT 资源增量包链与身份增量包（服务器作为读者，投影生成身份库副本）。
//!
//! # 定位（知识库《IT资源库与服务器身份设计定稿说明》）
//!
//! - 三类资源（人事 / IT / 身份库）**初始拥有人都是 0 号（PANGU，万物起源）**；
//!   移交模块实现后，own 从 0 号移交给真实拥有人（身份库→Server、IT→IT管理员）。
//! - 服务器对 `hr` / `it` / `info` 是读者（read），读增量包后提取有用部分投影进资源调度中心；
//!   中心由服务器拥有（own），生成全量身份增量包供全体拉取。
//! - 架构定调（2026-12-14）：增量包的唯一真源是 `chain` 库（a11_chain.db）的三条链；
//!   当前增量包链仍暂存 `res` schema（沿用 hr_chain 幂等建表模式），下一批迁到 `chain` 库。
//!   **不碰中心结构、不动建库权**。
//! - 身份增量包：建 `identity_chain` + history，每次全量包（`start=0`）触发旧增量包归档，
//!   链上恒 1 增量包（与 `hr_chain` 同规律，非特例）。
//!
//! # 读者表
//!
//! `main.block_readers(scope, resource_id, principal_id, role)` 统一表达 own/read，
//! 服务器用独立 `Server:id`，不复用 PANGU（`User:0`）。

use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use rusqlite::params;

use a11::model::{
    block_id_to_wire, IdKind, ResourceTypeView, ResourceView, ServerMsg, SystemDelta,
    RESOURCE_ID_IDENTITY,
};
use a11::util::{to_raw, to_wire};
use a11::model::ChangeOp;

use crate::state::{AppState, Session};

/// 增量包读者角色：1=own（拥有 / 写 / 合并），2=read（只读）。
pub(crate) const ROLE_OWN: i64 = 1;
pub(crate) const ROLE_READ: i64 = 2;

/// scope 常量。
pub(crate) const SCOPE_HR: &str = "hr";
pub(crate) const SCOPE_IT: &str = "it";
pub(crate) const SCOPE_IDENTITY: &str = "identity";
/// 信息中心（a11_info.db，运行日志真源；2026-12-14 定调移交服务器）。
pub(crate) const SCOPE_INFO: &str = "info";

/// PANGU（万物起源 / 初始拥有人）。
const PANGU_ID: i64 = 0;

/// 当前链表名（每个 scope 一条链 + 一条历史表）。
fn chain_table(scope: &str) -> String {
    format!("{scope}_chain")
}
fn history_table(scope: &str) -> String {
    format!("{scope}_chain_history")
}

/// 增量包链的投递目标列：`0` = 公开（全员可拉），非 0 = 只投给该工号（盘古定向分发）。
///
/// 老库已建表时用 `ALTER TABLE` 幂等补列（表名限定在 res schema，不接受外部拼接）。
pub(crate) fn ensure_target_column(db: &rusqlite::Connection, table: &str) -> Result<()> {
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM pragma_table_info(?1,'chain') WHERE name='target_user'",
        params![table],
        |r| r.get(0),
    )?;
    if n == 0 {
        db.execute_batch(&format!(
            "ALTER TABLE chain.{table} ADD COLUMN target_user INTEGER NOT NULL DEFAULT 0"
        ))
        .with_context(|| format!("补 target_user 列失败：chain.{table}"))?;
    }
    Ok(())
}

/// 资源库建表 SQL（纯函数，供生产建表与单测共用，杜绝两份 SQL 漂移）。
fn schema_statements() -> Vec<String> {
    // 认定锚点表 macs / disks 在中心 main（IT 资产副本 it_terminals/monitors/it_assets 已废除）。
    let mut v = vec![a11::db::it_ledger_schema(), concat!(
        "CREATE TABLE IF NOT EXISTS main.block_readers (",
        "scope TEXT NOT NULL,",
        "resource_id INTEGER NOT NULL,",
        "principal_id INTEGER NOT NULL,",
        "role INTEGER NOT NULL,",
        "PRIMARY KEY (scope, resource_id, principal_id)",
        ");",
        "CREATE INDEX IF NOT EXISTS idx_block_readers_principal ",
        "ON block_readers(principal_id, scope);",
    ).to_string()];
    // 三类链：it / identity（hr 链由 api_sync 建）。表结构与 hr_chain 同构。
    for scope in [SCOPE_IT, SCOPE_IDENTITY] {
        let chain = chain_table(scope);
        let hist = history_table(scope);
        v.push(format!(concat!(
            "CREATE TABLE IF NOT EXISTS chain.{chain} (",
            "seq INTEGER PRIMARY KEY AUTOINCREMENT,",
            "start TEXT NOT NULL,",
            "next_id TEXT NOT NULL,",
            "block TEXT NOT NULL,",
            "device_id TEXT NOT NULL DEFAULT '',",
            "uploader TEXT NOT NULL DEFAULT '',",
            "created_at INTEGER NOT NULL,",
            "target_user INTEGER NOT NULL DEFAULT 0",
            ");",
            "CREATE TABLE IF NOT EXISTS chain.{hist} (",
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
    // it_assets 已废除（2026-12-14）：服务器 IT 资源副本就是 it_chain 增量链，
    // 资产明细随流程 0 包进链，不再落地关系表。os_install_time 判定改从链读。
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
        "SELECT COUNT(*) FROM main.block_readers WHERE scope=?1 AND principal_id=?2 AND role=?3",
        params![scope, principal_id, ROLE_READ],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// 拉取某 scope 的当前增量包链（按 seq 升序）。读者需通过 `is_reader` 校验，由调用方做。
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
        // 投递过滤：公开增量包（target_user=0）人人可拉；定向增量包只给目标本人。
        // 盘古指定后「等目标设备出现再下传」= 目标登录前谁都拉不到这几个增量包。
        let mut stmt = db.prepare(&format!(
            "SELECT seq, block FROM chain.{table} \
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
    // 复用 HrBlocks 结构承载任意 scope 的增量包（前端按增量包 resource_id 与 payload 分派）。
    Ok(vec![ServerMsg::HrBlocks { blocks, has_more, cursor }])
}

/// 生成并写入一份身份库全量副本增量包（服务器投影产物，移交后 own=Server）。
///
/// - 内容 = users + departments 视图 JSON（身份库默认协议，见定稿 6.7）；
/// - 形态 = 全量包（`start=0`），写 identity_chain 前先把当前链整表转入历史表，
///   因此链上恒 1 增量包（与 hr_chain 全量包同规律，见定稿 4.5）；
/// - 幂等：同一毫秒内重复生成只保留最新一个增量包。
pub(crate) fn emit_identity_snapshot(state: &AppState) -> Result<()> {
    ensure_tables(state)?;
    let users = crate::query::users_snapshot(state)?;
    let departments = crate::query::departments_snapshot(state)?;
    let snapshot = serde_json::json!({ "users": users, "departments": departments });
    let payload = serde_json::to_vec(&snapshot)?;

    // 包级 resource_id = 身份库固定资源锚点（这是谁的货）。
    // 快照 JSON 作为一个 Insert 变更的载荷，wire 上即 changes[0].payload（前端直读）。
    let now = a11::util::datetime_i64();
    let change = a11::model::RawChange {
        op: ChangeOp::Insert,
        payload,
    };
    let block = a11::model::Delta::from_value(
        RESOURCE_ID_IDENTITY,
        a11::model::SystemTimeId::new(0).to_id(a11::model::IdKind::Delta),
        a11::model::SystemTimeId::new(now).to_id(a11::model::IdKind::Delta),
        &vec![change],
    )?;
    let block_json = serde_json::to_string(&block)?;
    let next_id_wire = block_id_to_wire(block.next_id.time_bits());

    let chain = chain_table(SCOPE_IDENTITY);
    let hist = history_table(SCOPE_IDENTITY);
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    // 全量包：旧链整表转历史，再写入新的增量包（清缓存语义）。
    tx.execute(
        &format!(
            "INSERT INTO chain.{hist} (seq,start,next_id,block,device_id,uploader,created_at,archived_at) \
             SELECT seq,start,next_id,block,device_id,uploader,created_at,?1 FROM chain.{chain}"
        ),
        params![now],
    )?;
    tx.execute(&format!("DELETE FROM chain.{chain}"), [])?;
    tx.execute(
        &format!(
            "INSERT INTO chain.{chain} (start,next_id,block,device_id,uploader,created_at) \
             VALUES ('0',?1,?2,'server','server',?3)"
        ),
        params![next_id_wire, block_json, now],
    )?;
    tx.commit()?;
    drop(db);
    state.audit("identity_snapshot", "server", &format!("全量身份增量包 next_id={next_id_wire}"));
    Ok(())
}

/// 拉取当前身份库全量副本增量包（读者=全体；网页/女娲本地副本）。
///
/// 身份链恒 1 增量包，无需 since 分页；返回 `Blocks` 变体，前端按 resource kind 解码。
pub(crate) fn pull_identity_block(state: &AppState) -> Result<Vec<ServerMsg>> {
    ensure_tables(state)?;
    let chain = chain_table(SCOPE_IDENTITY);
    let db = state.db.lock().unwrap();
    let rows: Vec<String> = {
        let mut stmt = db.prepare(&format!(
            "SELECT block FROM chain.{chain} ORDER BY seq DESC LIMIT 1"
        ))?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    drop(db);
    let blocks = rows
        .into_iter()
        .filter_map(|json| serde_json::from_str::<SystemDelta>(&json).ok())
        .collect();
    Ok(vec![ServerMsg::Blocks { blocks, has_more: false }])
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
        SCOPE_INFO => "信息中心资源",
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
            "SELECT principal_id FROM main.block_readers WHERE scope=?1 AND role=?2",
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
        "INSERT OR REPLACE INTO main.block_readers (scope,resource_id,principal_id,role) \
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
/// 读路径（`is_reader`）每次读增量包都会经过这里，不加标记就是纯白工；
/// 标记**不缓存 owner**，移交后的归属仍每次从 `resources.owner_id` 现读。
pub(crate) fn ensure_scope_resources(state: &AppState) -> Result<()> {
    if *state.scope_ready.lock().unwrap() {
        return Ok(());
    }
    for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY, SCOPE_INFO] {
        scope_resource_id(state, scope)?;
    }
    // own 行与 `resources.owner_id` 必须一致且每个 scope 只有一条（多 own 会让
    // 读清单与判权各认一个主人）。以资源表为准收敛：身份库开天归盘古、移交后
    // 归服务器，两种状态都靠这条收敛成立，不做「恒为服务器」的特判。
    {
        let db = state.db.lock().unwrap();
        for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY, SCOPE_INFO] {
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
                "INSERT OR REPLACE INTO main.block_readers (scope,resource_id,principal_id,role) \
                 VALUES (?1,0,?2,?3)",
                params![scope, owner, ROLE_OWN],
            )?;
            db.execute(
                "DELETE FROM main.block_readers \
                 WHERE scope=?1 AND role=?2 AND resource_id=0 AND principal_id<>?3",
                params![scope, ROLE_OWN, owner],
            )?;
        }
    }
    *state.scope_ready.lock().unwrap() = true;
    Ok(())
}

/// IT 资源增量包上传入口（拥有者设备写权校验 → 存链 → 投影 → 触发身份快照）。
///
/// - 写权唯一路径：与人事增量包共用 `check_write_auth`——登录且设备 owner = 登录者；
///   盘的初始 own=0 放行仅属建库阶段，**1 号不写资源增量包**（它只发流程，见 api_flow）。
/// - 存储与投影：`start=0` 全量包先归档；资产明细随包进链，不再落 it_assets。
/// - 触发：服务器作为读者，增量包落库后立即重投影身份库全量包（见定稿 7.2）。
pub(crate) fn push_it_block(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &SystemDelta,
) -> Result<Vec<ServerMsg>> {
    let uploader =
        crate::api_sync::check_write_auth(state, session, device_id, SCOPE_IT)?;
    ensure_tables(state)?;

    let is_full = block.id.time_bits() == 0;
    // Delta 自定义 serde 直接产出 Web 增量包 JSON，不再中转。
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
                    "INSERT INTO chain.{hist} \
                     (seq,start,next_id,block,device_id,uploader,created_at,archived_at) \
                     SELECT seq,start,next_id,block,device_id,uploader,created_at,?1 FROM chain.{chain}"
                ),
                params![now],
            )?;
            tx.execute(&format!("DELETE FROM chain.{chain}"), [])?;
        }
        tx.execute(
            &format!(
                "INSERT INTO chain.{chain} (start,next_id,block,device_id,uploader,created_at) \
                 VALUES (?1,?2,?3,?4,?5,?6)"
            ),
            params![
                block_id_to_wire(block.id.time_bits()),
                block_id_to_wire(block.next_id.time_bits()),
                payload, device_id, uploader, now
            ],
        )?;
        tx.commit()?;
    }

    // 服务器只存链、不落 IT 资产关系副本（2026-12-14 定调）：
    // it_terminals / it_assets / monitors 已废除，资产信息随 0 包进 it_chain。
    // 增量包落链后只重投影人事副本（users/departments）；设备锚点由握手/确认直接维护。
    {
        let db = state.db.lock().unwrap();
        a11::db::project_sources(&db)?;
    }
    state.audit(
        "it_block_projected",
        &uploader,
        &format!(
            "block_end={} device={}",
            block_id_to_wire(block.next_id.time_bits()),
            device_id
        ),
    );
    // 服务器读者：IT 增量包落库后重投影身份库全量包（幂等，链上恒 1 增量包）。
    emit_identity_snapshot(state)?;
    Ok(vec![])
}

/// IT 增量包拉取入口：读者校验后复用通用链拉取。
pub(crate) fn pull_it_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：设备已确认且其拥有人可读；人的范围由客户端执行。
    if !crate::api_device::can_read_scope(state, session, SCOPE_IT)? {
        return Err(anyhow!("无权读取 IT 资源增量包"));
    }
    let me = to_raw(&session.current_uid()?)?;
    pull_scope_blocks(state, SCOPE_IT, me, since, limit)
}

/// 身份增量包拉取入口：全体可读，仅需登录；链空时首次生成一份（避免空副本）。
pub(crate) fn pull_identity_block_for(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    // 设备这一维（服务器判）：身份副本全员可读，但设备必须确认且其拥有人可读。
    if !crate::api_device::can_read_scope(state, session, SCOPE_IDENTITY)? {
        return Err(anyhow!("无权读取身份副本增量包"));
    }
    ensure_tables(state)?;
    let chain = chain_table(SCOPE_IDENTITY);
    let n: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row(&format!("SELECT COUNT(*) FROM chain.{chain}"), [], |r| r.get(0))?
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
    use a11::model::{Delta, IdKind, RawChange, SystemTimeId, RESOURCE_ID_IT};
    use a11::rusqlite::Connection;

    fn test_block(op: ChangeOp, payload: Vec<u8>) -> SystemDelta {
        Delta::from_value(
            RESOURCE_ID_IT,
            SystemTimeId::new(0).to_id(IdKind::Delta),
            SystemTimeId::new(200).to_id(IdKind::Delta),
            &vec![RawChange { op, payload }],
        )
        .unwrap()
    }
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

            // seed readers：三类 own 挂 0 号，幂等
            for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY] {
                c.execute(
                    "INSERT OR IGNORE INTO main.block_readers \
                     (scope, resource_id, principal_id, role) VALUES (?1, 0, ?2, ?3)",
                    params![scope, PANGU_ID, ROLE_OWN],
                )
                .unwrap();
            }
            let n: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers WHERE role=?1",
                    params![ROLE_OWN],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 3, "三类资源 own 初始挂 0 号");

            let x: i64 = c
                .query_row(
                    "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='block_readers'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(x, 1, "缺少表 main.block_readers");

            for t in ["it_chain", "it_chain_history", "identity_chain", "identity_chain_history"] {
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
            assert_eq!(x, 0, "it_assets 已废除，服务器 IT 副本就是 it_chain 增量链");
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

    /// 移交只改 `resources.owner_id` 一列：增量包链、读者名单都不动（唯一真源）。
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
