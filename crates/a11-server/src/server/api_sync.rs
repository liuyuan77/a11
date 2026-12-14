//! 人事增量链的暂存（服务器自己的中转资源）。
//!
//! # 定位（docs/人事库结构模板.md §0A）
//!
//! 服务器只是**数据中转站**，不合并拥有者的增量包：以链表形式逐包追加，
//! 保留完整变化历史。服务器不解读、不改写人事内容，也不扫描人事库全库。
//!
//! - 架构定调（2026-12-14）：增量包的唯一真源是 `chain` 库（a11_chain.db）三条链；
//!   当前仍暂存 `res` schema（服务器中转），下一批迁到 `chain` 库；幂等建表、不碰中心结构。
//! - `push_hr_block`：已登录即可上传；增量包整条 JSON 存链，`start=0` 的全量包
//!   先把当前链搬进历史表再写入，称为"清缓存转历史"。
//! - `pull_hr_blocks`：读者按 seq 游标逐包拉取 + 客户端拼接。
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

use a11::model::{block_id_to_wire, IdKind, RawChange, ServerMsg, SystemDelta};
use a11::terminal::STATE_ABNORMAL;
use a11::util::{guid_text_to_blob, to_raw, to_wire};

use crate::state::{AppState, Session};

/// 当前链表（服务器中转库 res schema）。每个增量包一行，整条 SystemDelta JSON 存储。
const CHAIN_TABLE: &str = "hr_chain";
/// 历史表：全量包（start=0）到达时，当前链整表搬入此处，历史不丢。
const HISTORY_TABLE: &str = "hr_chain_history";

/// 幂等建链表（服务器自己的中转资源，不属于盘古身份库结构）。
fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS chain.{CHAIN_TABLE} (\
             seq INTEGER PRIMARY KEY AUTOINCREMENT,\
             start TEXT NOT NULL,\
             next_id TEXT NOT NULL,\
             block TEXT NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             uploader TEXT NOT NULL DEFAULT '',\
             created_at INTEGER NOT NULL,\
             target_user INTEGER NOT NULL DEFAULT 0\
         );\
         CREATE TABLE IF NOT EXISTS chain.{HISTORY_TABLE} (\
             seq INTEGER NOT NULL,\
             start TEXT NOT NULL,\
             next_id TEXT NOT NULL,\
             block TEXT NOT NULL,\
             device_id TEXT NOT NULL DEFAULT '',\
             uploader TEXT NOT NULL DEFAULT '',\
             created_at INTEGER NOT NULL,\
             target_user INTEGER NOT NULL DEFAULT 0,\
             archived_at INTEGER NOT NULL\
         );"
    ))?;
    // 老库已建表：补投递目标列（0 = 公开，非 0 = 定向给该工号）。
    crate::api_resource::ensure_target_column(&db, CHAIN_TABLE)?;
    crate::api_resource::ensure_target_column(&db, HISTORY_TABLE)?;
    Ok(())
}

/// 按 scope 准备增量包链（hr 归本模块，it / identity 归 api_resource）。
///
/// 盘古分发只关心 hr / it；这里做一次分派，避免调用方自己判断建表入口。
pub(crate) fn ensure_chain_for(state: &AppState, scope: &str) -> Result<()> {
    match scope {
        crate::api_resource::SCOPE_HR => ensure_tables(state),
        crate::api_resource::SCOPE_IT | crate::api_resource::SCOPE_IDENTITY => {
            crate::api_resource::ensure_tables(state)
        }
        other => Err(anyhow!("未知的资源大类 scope={other}")),
    }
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

/// 资源拥有者的「修改终端」：显式绑定优先，否则取名下**首个真实终端**。
///
/// 用户 2026-12-06 定调：「拥有的第一个终端就是资源修改终端」。所以资源没有
/// 显式 `terminal_id` 时按 id 升序取第一台。兜底设备（machine_guid 为空）与
/// 核实异常的设备不参与——否则 0 号会被占位设备或异常设备锁死，永远写不了。
pub(crate) fn owner_primary_terminal(
    db: &rusqlite::Connection,
    owner: i64,
) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT id FROM main.terminals \
             WHERE owner=?1 AND id<>?2 AND length(machine_guid)>0 AND (state & ?3)=0 \
             ORDER BY id LIMIT 1",
            params![owner, a11::terminal::TERMINAL_FALLBACK_ID, STATE_ABNORMAL],
            |r| r.get::<_, i64>(0),
        )
        .ok())
}

/// 校验写权：**资源绑定的那台终端**才可上传。
///
/// 链路：`资源(scope) → main.resources.{owner_id, terminal_id} → 绑定终端 → 与请求 device 比对`。
///
/// 与旧口径的两处差别（用户 2026-12-06 修正）：
/// - **不再要求「owner 名下唯一设备」**：人有办公机 + 笔记本是常态。权利捆绑在
///   **具体一台**终端上（`terminal_id`；未指定则取 owner 名下第一个真实终端），
///   其它设备天然无写权。要换机走移交，而不是让判权在多台之间摇摆。
/// - **0 号不再无设备放行**：盘古工具是本地直接操作库（不经本接口），不受此限；
///   女娲工具走业务口，0 号也必须先绑一台终端，与普通用户同规则。
///
/// 资源 owner 是服务器（`IdKind::Server`）时拒绝客户端写——它写自己的库。
/// `block_readers` 的 own 行**不参与判权**（只是投递名单）。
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

    let (res_id, owner, explicit) = crate::api_resource::resource_route(state, scope)?;
    // 移交冻结（用户 2026-12-07 定调）：受理后到提交前，该资源的写一律拒绝。
    // 离线端可以本地编辑，但服务器不接收——「未收全之前不许改」。
    if let Some(mid) = crate::api_migration::freezing_migration(state, res_id)? {
        return Err(anyhow!(
            "该资源正在移交中（移交单 {}）：修改已冻结，服务器暂不接收写入；\
             离线端的改动请等移交完成后重试",
            to_wire(mid)
        ));
    }
    if ((owner >> 48) & 0x3FFF) as u16 == IdKind::Server.to_u16() {
        return Err(anyhow!("该资源由服务器拥有，客户端不可写"));
    }
    // 权限分工（用户 2026-12-07 定调）：**服务器按设备权限收数据，人的权限由客户端判**。
    // 因此这里不再要求「登录者==资源拥有者」——被授权的使用者在拥有人那台机器上
    // 提交的改动，服务器照收（设备归属与绑定终端吻合即可）；「这个人该不该写」
    // 由客户端依据登录用户权限在推送前自检。设备边界仍然必须守死。
    //
    // 显式绑定优先；**不再回退「名下第一个终端」**（用户 2026-12-06 定调）：
    // 设备经 IT 确认入库后，由拥有人登录时勾选「哪些资源用这台机器改」，
    // 写权只认那条绑定。未绑定就写不了，提示去绑定，而不是偷偷挑一台。
    let bound = explicit.ok_or_else(|| {
        anyhow!(
            "该资源尚未绑定修改终端（owner={}）。请登录后完成「资源绑定」，把资源勾选到要用的这台设备",
            to_wire(owner)
        )
    })?;

    let (tid, dev_owner, _state_bits) = {
        let db = state.db.lock().unwrap();
        recognized_device(&db, device_id)?
    };
    if tid != bound {
        return Err(anyhow!(
            "该资源的修改终端是 {}，当前设备 {} 无写权；换机请由修改终端发起移交",
            to_wire(bound),
            to_wire(tid)
        ));
    }
    if dev_owner != owner {
        return Err(anyhow!(
            "设备归属与资源拥有者不一致（terminal={}，设备 owner={}，资源 owner={}）",
            tid,
            to_wire(dev_owner),
            to_wire(owner)
        ));
    }
    Ok(me)
}

/// 上传一个压缩后的增量包。start="0" 是全量包：当前链整表转历史，以此为新链起点。
pub(crate) fn push_hr_block(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &SystemDelta,
) -> Result<Vec<ServerMsg>> {
    let uploader = check_write_auth(state, session, device_id, crate::api_resource::SCOPE_HR)?;
    ensure_tables(state)?;

    let is_full = block.id.time_bits() == 0;
    // Delta 自定义 serde 直接产出 Web 增量包 JSON，不再中转。
    let payload = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    let count: usize = block.into_value::<Vec<RawChange>>()?.len();

    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    if is_full {
        // 清缓存转历史：当前链整表搬迁，历史不丢。
        tx.execute(
            &format!(
                "INSERT INTO chain.{HISTORY_TABLE} \
                 (seq,start,next_id,block,device_id,uploader,created_at,archived_at) \
                 SELECT seq,start,next_id,block,device_id,uploader,created_at,?1 \
                 FROM chain.{CHAIN_TABLE}"
            ),
            params![now],
        )?;
        tx.execute(&format!("DELETE FROM chain.{CHAIN_TABLE}"), [])?;
    }
    tx.execute(
        &format!(
            "INSERT INTO chain.{CHAIN_TABLE} (start,next_id,block,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)"
        ),
        params![
            block_id_to_wire(block.id.time_bits()),
            block_id_to_wire(block.next_id.time_bits()),
            payload, device_id, uploader, now
        ],
    )?;
    tx.commit()?;
    drop(db);

    state.audit(
        "hr_block_push",
        &uploader,
        &format!(
            "start={} next_id={} count={} device={} full={}",
            block_id_to_wire(block.id.time_bits()),
            block_id_to_wire(block.next_id.time_bits()),
            count, device_id, is_full
        ),
    );

    Ok(vec![ServerMsg::HrBlockPushed {
        start: block_id_to_wire(block.id.time_bits()),
        next_id: block_id_to_wire(block.next_id.time_bits()),
        count,
        archived: is_full,
    }])
}

/// 逐包拉取。`since` 为空从链头开始；返回按 seq 升序的增量包。
pub(crate) fn pull_hr_blocks(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    session.current_uid()?; // 读者需登录
    // 设备这一维（服务器判）：人事全员可读，但设备必须确认且其拥有人可读。
    if !crate::api_device::can_read_scope(state, session, crate::api_resource::SCOPE_HR)? {
        return Err(anyhow!("无权读取人事资源增量包"));
    }
    ensure_tables(state)?;
    let me = to_raw(&session.current_uid()?)?;
    let cursor: i64 = if since.is_empty() { 0 } else { since.parse().unwrap_or(0) };
    let take = (limit.clamp(1, 200) + 1) as i64;
    let rows: Vec<(i64, String)> = {
        let db = state.db.lock().unwrap();
        // 投递过滤：公开增量包人人可拉；盘古定向增量包只给目标本人（等其设备出现再下传）。
        let mut stmt = db.prepare(&format!(
            "SELECT seq, block FROM chain.{CHAIN_TABLE} \
             WHERE seq > ?1 AND (target_user=0 OR target_user=?2) ORDER BY seq LIMIT ?3"
        ))?;
        stmt.query_map(params![cursor, me, take], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = rows.len() > limit.clamp(1, 200);
    // 游标 = 本次最后一个增量包的链序号（定向增量包会让序号跳号，不能靠计数）。
    let cursor = rows
        .iter()
        .take(limit.clamp(1, 200))
        .last()
        .map(|(s, _)| s.to_string())
        .unwrap_or_default();
    let blocks = rows
        .into_iter()
        .take(limit.clamp(1, 200))
        .filter_map(|(_, json)| serde_json::from_str::<SystemDelta>(&json).ok())
        .collect();
    Ok(vec![ServerMsg::HrBlocks { blocks, has_more, cursor }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::{ChangeOp, Delta, ResourceId, SystemTimeId};

    fn sample_block(id: &str) -> SystemDelta {
        let raw = id.parse::<i64>().unwrap_or(0);
        Delta::from_value(
            ResourceId::new(a11::model::Id::from_raw(1)),
            SystemTimeId::new(raw).to_id(IdKind::Delta),
            SystemTimeId::new(999).to_id(IdKind::Delta),
            &vec![RawChange::new(ChangeOp::Update, 1, b"{}".to_vec())],
        )
        .unwrap()
    }

    #[test]
    fn is_full_detection() {
        let full = sample_block("0");
        let incr = sample_block("100");
        assert_eq!(full.id.time_bits(), 0);
        assert_ne!(incr.id.time_bits(), 0);
    }
}
