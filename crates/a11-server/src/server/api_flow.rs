//! 终端确认流程（女娲 / asset 共用）：**走通用流程引擎，一套实现**。
//!
//! # 定位（2026-12-06 人性化定调）
//!
//! 一道流程把三件事串起来：**谁用这台机器 → IT 认不认 → 认了归谁**。
//!
//! - **发起人 = 第一登录人**（不是 1 号匿名）：用户在女娲登录后，壳在后台采集
//!   本机指纹并以该登录身份提交。payload 里的 `submitter` 就是「提交人自荐的
//!   拥有者」，IT 确认时默认沿用它，可改。
//! - **第一棒 = IT 拥有者**（`receiver_of`）：只有他能拉、能确认。
//! - **确认即入库**（`resolve_flow`）：IT 确认前设备只在 `terminal_requests`
//!   暂存（握手不写台账，见 `api_terminal`）；确认时同一事务把行搬进
//!   `main.terminals` + `res.terminals`，资产块投影进 `it_assets`，然后关单。
//! - **确认后可离线**：设备入库后握手返回 `confirmed`，女娲才签发离线凭据。
//!
//! 旧实现在 `res.flow_cache` 里存「块原文 + 基线游标」，状态机只有 1/2，
//! id 还借用 `IdKind::Resource`（0x0002）——同一个 kind 既是资源实例又是流程实例，
//! 按 kind 查流程会漏、查资源会捞到流程。现在全部并入 `flow_engine`：
//!
//! - 流程 id 用 `IdKind::Flow`（0x0011），与资源 id 域彻底分开；
//! - 状态用引擎的 1..5（流转中 / 办结 / 打回 / 抛弃 / 全盘否定）；
//! - 时间轴落在 `flow_steps`，步骤可审计；块内容放 `payload`（全量、体量小）；
//! - **过你了你已放弃权利**：resolve 后棒回到发起人，流程办结。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{block_id_from_wire, block_id_to_wire, FlowView, RawChange, ServerMsg, SystemDelta};
use a11::util::{to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec};
use crate::state::{AppState, Session};
use crate::util::guid_text_to_blob;

/// 流程 payload：终端确认要带的东西（全量块 + 基线 + 采集设备 + 自荐归属）。
#[derive(serde::Serialize, serde::Deserialize)]
struct ConfirmPayload {
    /// 被确认设备的 machine_guid（线上文本）
    device_id: String,
    /// 基线游标（块的起点 id），供拥有者设备做三方合并的 merge-base。
    base: String,
    block: SystemDelta,
    /// 提交人（登录 uid，raw；0 = 1 号匿名资产工具）
    #[serde(default)]
    submitter: i64,
    /// 提交人自荐的拥有者（raw；通常 = submitter，0 = 未指定）
    #[serde(default)]
    owner_candidate: i64,
    /// 提交时设备在暂存/台账里的 id（0 = 未知）
    #[serde(default)]
    terminal_id: i64,
}

impl ConfirmPayload {
    fn parse(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).map_err(|e| anyhow!("流程载荷无法解析：{e}"))
    }
}

/// 流程接收人 = "IT管理员"账号（IT 资源的拥有人、确认者）。
///
/// 优先按姓名精确匹配 `IT管理员`；找不到时回退 IT 资源的 `resources.owner_id`
/// （移交后即 IT 管理员）；都没有则拒绝发流程——避免发进无人认领的黑洞。
fn receiver_of(state: &AppState) -> Result<i64> {
    let db = state.db.lock().unwrap();
    let admin: Option<i64> = db
        .query_row("SELECT id FROM main.users WHERE name='IT管理员' LIMIT 1", [], |r| r.get(0))
        .ok();
    drop(db);
    if let Some(id) = admin {
        return Ok(id);
    }
    crate::api_resource::resource_owner(state, crate::api_resource::SCOPE_IT)?
        .ok_or_else(|| anyhow!("身份库没有 IT管理员账号且 IT 资源尚无 owner，无法接收流程"))
}

/// 设备此刻在哪：台账命中 → (id, true)；暂存命中 → (id, false)。
///
/// 这是「IT 不确认不入库」的执行点：只有 `terminals` 里的设备才算已入库；
/// 暂存行只能走流程，不能写资源、不能绑定、不能离线。
fn device_state(state: &AppState, machine_guid: &str) -> Result<(i64, bool)> {
    if machine_guid.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    let guid = guid_text_to_blob(machine_guid.trim());
    let db = state.db.lock().unwrap();
    let in_ledger: Option<i64> = db
        .query_row(
            "SELECT id FROM main.terminals WHERE machine_guid=?1",
            params![guid],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = in_ledger {
        return Ok((id, true));
    }
    let pending: Option<i64> = db
        .query_row(
            "SELECT id FROM main.terminal_requests \
             WHERE machine_guid=?1 AND state IN (0,2)",
            params![guid],
            |r| r.get(0),
        )
        .ok();
    match pending {
        Some(id) => Ok((id, false)),
        None => Err(anyhow!(
            "设备尚未握手登记（未确认也不在暂存），请让女娲先完成设备握手再提交"
        )),
    }
}

/// 同一设备、同一发起人仍在流转的确认单。
///
/// 用户反复登录会反复后台提交；这里**更新原单**而不是新建，
/// 免得 `flows` 只增不减、`pull_flows` 撞 200 条上限。
fn active_flow_of_same(state: &AppState, machine_guid: &str, initiator: i64) -> Result<Option<i64>> {
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, f.payload FROM main.flows f \
             JOIN main.resource_types t ON t.id=f.type_id \
             WHERE t.code=?1 AND f.state=?2 AND f.initiator_id=?3 \
             ORDER BY f.id DESC LIMIT 100",
        )?;
        stmt.query_map(
            params![
                flow_engine::TYPE_IT_ASSET_CONFIRM,
                flow_engine::FLOW_ACTIVE,
                initiator
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    for (id, raw) in rows {
        if let Ok(p) = ConfirmPayload::parse(&raw) {
            if p.device_id == machine_guid {
                return Ok(Some(id));
            }
        }
    }
    Ok(None)
}

/// 把同一设备此前仍在流转、且**不是自己**的确认流程作废。
///
/// 换人登录（第一登录人变了）时，旧单必须让位：同设备只留最新一份待确认。
/// 直接改状态而不走 `abandon_flow`，是因为新发起人不是旧单的 initiator，
/// 引擎的权限校验（by==holder||by==initiator）会拒绝——这是系统级的取代，
/// 不是人工作废。只改状态与时间轴，**不删行**（作废是事实，不是抹除）。
fn supersede_others(state: &AppState, machine_guid: &str, by: i64, keep: i64) -> Result<usize> {
    #[allow(clippy::type_complexity)]
    let pending: Vec<(i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, f.payload FROM main.flows f \
             JOIN main.resource_types t ON t.id=f.type_id \
             WHERE t.code=?1 AND f.state=?2 ORDER BY f.id DESC LIMIT 500",
        )?;
        let rows = stmt.query_map(
            params![flow_engine::TYPE_IT_ASSET_CONFIRM, flow_engine::FLOW_ACTIVE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        rows.collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut n = 0usize;
    for (id, raw) in pending {
        if id == keep {
            continue;
        }
        if let Ok(p) = ConfirmPayload::parse(&raw) {
            if p.device_id == machine_guid {
                let now = a11::util::datetime_i64();
                let db = state.db.lock().unwrap();
                let seq: i64 = db
                    .query_row(
                        "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .unwrap_or(1);
                db.execute(
                    "UPDATE main.flows SET state=?1, seq=?2, outcome=?3, closed_at=?4 WHERE id=?5",
                    params![
                        flow_engine::FLOW_ABANDONED,
                        seq,
                        "superseded：同设备已有新的登录人提交，本条作废",
                        now,
                        id
                    ],
                )?;
                db.execute(
                    "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
                     VALUES (?1,?2,?3,?3,'abandon','同设备新提交取代',?4)",
                    params![id, seq, by, now],
                )?;
                n += 1;
            }
        }
    }
    Ok(n)
}

/// 提交终端确认流程（女娲登录后在后台自动发；asset 应急通道同接口）。
pub(crate) fn submit_flow(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &SystemDelta,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    let count: usize = block.into_value::<Vec<RawChange>>()?.len();
    if count == 0 {
        return Err(anyhow!("流程不能为空（无采集变更）"));
    }
    let guid = device_id.trim();
    // 必须先握手：没有暂存行/台账行就无从确认这是哪台机器。
    let (tid, in_ledger) = device_state(state, guid)?;

    let receiver = receiver_of(state)?;
    let it_res = crate::api_resource::scope_resource_id(state, crate::api_resource::SCOPE_IT)?;
    // 1 号是资产工具匿名号：不猜归属，必须由 IT 确认时指定。
    let owner_candidate = if me_raw == a11::db::ASSET_ANON_ID { 0 } else { me_raw };

    let payload = serde_json::to_string(&ConfirmPayload {
        device_id: guid.to_string(),
        base: block_id_to_wire(block.id.time_bits()),
        block: block.clone(),
        submitter: me_raw,
        owner_candidate,
        terminal_id: tid,
    })?;

    // ① 自己已有同设备在途单 → 更新内容，不新建（反复登录不刷单）。
    if let Some(fid) = active_flow_of_same(state, guid, me_raw)? {
        {
            let db = state.db.lock().unwrap();
            let seq: i64 = db.query_row(
                "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
                params![fid],
                |r| r.get(0),
            )?;
            db.execute(
                "UPDATE main.flows SET payload=?1, seq=?2 WHERE id=?3",
                params![payload, seq, fid],
            )?;
            db.execute(
                "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
                 VALUES (?1,?2,?3,?3,'resubmit',?4,?5)",
                params![fid, seq, me_raw, format!("重新采集提交（changes={count}）"),
                        a11::util::datetime_i64()],
            )?;
        }
        // 暂存行同步提交人：IT 确认时的默认归属要跟着最新提交走。
        if !in_ledger {
            let db = state.db.lock().unwrap();
            db.execute(
                "UPDATE main.terminal_requests SET submitter=?1, last_seen=?2, state=0 WHERE id=?3",
                params![me_raw, a11::util::datetime_i64(), tid],
            )?;
        }
        return Ok(vec![ServerMsg::FlowSubmitted {
            flow_id: to_wire(fid),
            state: flow_engine::state_text(flow_engine::FLOW_ACTIVE).to_string(),
        }]);
    }

    // ② 让别人（上一个登录人）的在途单作废，同设备只留这一份。
    let superseded = supersede_others(state, guid, me_raw, 0)?;
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: flow_engine::TYPE_IT_ASSET_CONFIRM.to_string(),
            type_name: "终端确认".to_string(),
            initiator: me_raw,
            holder: receiver,
            resource_id: it_res,
            correlation_id: 0,
            payload,
            action: "submit".to_string(),
            note: if superseded > 0 {
                format!(
                    "资产采集提交，待 IT 确认（changes={count}，作废旧单 {superseded} 条）"
                )
            } else {
                format!("资产采集提交，待 IT 确认（changes={count}）")
            },
        },
    )?;
    // 暂存行记提交人（台账行已在库，归属由 IT 确认时定）。
    if !in_ledger {
        let db = state.db.lock().unwrap();
        db.execute(
            "UPDATE main.terminal_requests SET submitter=?1, last_seen=?2 WHERE id=?3",
            params![me_raw, a11::util::datetime_i64(), tid],
        )?;
    }
    state.audit(
        "flow_submitted",
        &me,
        &format!(
            "flow={} device={guid} changes={count}",
            to_wire(flow_id),
        ),
    );
    Ok(vec![ServerMsg::FlowSubmitted {
        flow_id: to_wire(flow_id),
        state: flow_engine::state_text(flow_engine::FLOW_ACTIVE).to_string(),
    }])
}

/// IT 拥有者拉取「轮到我」的流程：holder = 自己、状态流转中、type = 终端确认。
///
/// 拉取只是**读**（读者不提建议、不改内容），不移动 holder——棒还在自己手里，
/// 直到 `resolve_flow` 交出结果。
pub(crate) fn pull_flows(
    state: &AppState,
    session: &Arc<Session>,
    since: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    flow_engine::ensure_tables(state)?;
    let cursor = block_id_from_wire(since.trim()).unwrap_or(0);
    let take = limit.clamp(1, 200) as i64;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, i64, i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, f.initiator_id, f.created_at, f.payload \
             FROM main.flows f JOIN main.resource_types t ON t.id=f.type_id \
             WHERE t.code=?1 AND f.holder_id=?2 AND f.state=?3 AND f.id>?4 \
             ORDER BY f.id LIMIT ?5",
        )?;
        stmt.query_map(
            params![
                flow_engine::TYPE_IT_ASSET_CONFIRM,
                me,
                flow_engine::FLOW_ACTIVE,
                cursor,
                take + 1
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let has_more = rows.len() as i64 > take;
    let mut flows = Vec::new();
    for (id, sender, created_at, raw) in rows.into_iter().take(take as usize) {
        let p = ConfirmPayload::parse(&raw)?;
        flows.push(FlowView {
            id: to_wire(id),
            sender_id: to_wire(sender),
            device_id: p.device_id,
            block: p.block,
            base: p.base,
            created_at: created_at.to_string(),
        });
    }
    Ok(vec![ServerMsg::Flows { flows, has_more }])
}

/// 确认归属：参数优先，其次提交人自荐，最后流程发起人。
///
/// 「IT 确认时可以改拥有者」落在这里：前端下拉选人 → `owner` 带上线上 id；
/// 留空则默认归提交人（1 号匿名提交时无自荐，必须显式指定，否则拒绝）。
fn decide_owner(
    db: &rusqlite::Connection,
    requested: Option<i64>,
    payload: &ConfirmPayload,
    initiator: i64,
) -> Result<i64> {
    let owner = match requested {
        Some(o) if o != 0 => o,
        _ if payload.owner_candidate != 0 => payload.owner_candidate,
        _ if payload.submitter != 0 && payload.submitter != a11::db::ASSET_ANON_ID => payload.submitter,
        _ if initiator != a11::db::ASSET_ANON_ID => initiator,
        _ => {
            return Err(anyhow!(
                "这次提交没有自荐拥有者（1 号匿名通道），确认时必须指定 owner"
            ))
        }
    };
    if owner == 0 {
        return Err(anyhow!("拥有者不能是 0 号（盘古是万物起源，不是设备主人）"));
    }
    // 1 号是 asset 报送的占位账号（用户 2026-12-07 定调）：
    // 没有客户端登录权，也就不能成为任何设备的拥有者。
    if owner == a11::db::ASSET_ANON_ID {
        return Err(anyhow!(
            "1 号是占位账号（无客户端登录权），不能作为设备拥有者；请指定一个真实用户"
        ));
    }
    let exists: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![owner],
        |r| r.get(0),
    )?;
    if exists == 0 {
        return Err(anyhow!("拥有者 {} 不存在于身份库用户表", to_wire(owner)));
    }
    Ok(owner)
}

/// 确认并入库：块进 it 链 + 设备落台账 + 资产投影 + 关单。
///
/// # 判权
///
/// 确认动作由**人**做，人多设备是常态（办公机 + 笔记本），所以**不查
/// 「owner 名下唯一设备」**。安全边界由 `holder_id` 承担：`holder != me`
/// 直接拒绝，非持棒者一条都写不进去。`device_id` 只要求非空（记录在哪台机器上确认）。
///
/// # 入库（用户 2026-12-06 定调）
///
/// 确认前设备只在 `terminal_requests` 暂存。确认时同一事务完成：
/// 搬行进 `main.terminals`（owner = 刚定的归属）→ 同步 `res.terminals` 锚点
/// → 暂存行置 1（已入库）→ 关单。之后握手才会返回 confirmed、才允许离线。
pub(crate) fn resolve_flow(
    state: &AppState,
    session: &Arc<Session>,
    flow_id: &str,
    device_id: &str,
    block: &SystemDelta,
    owner_wire: &str,
) -> Result<Vec<ServerMsg>> {
    let uploader = session.current_uid()?;
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    let me_raw = to_raw(&session.current_uid()?)?;
    let flow_raw = block_id_from_wire(flow_id.trim())
        .ok_or_else(|| anyhow!("流程 id 非法：{flow_id}"))?;
    flow_engine::ensure_tables(state)?;
    crate::api_resource::ensure_tables(state)?;

    let requested = match owner_wire.trim() {
        "" => None,
        s => Some(
            block_id_from_wire(s)
                .ok_or_else(|| anyhow!("拥有者 id 非法：{owner_wire}"))?,
        ),
    };

    let block_json = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    let (subject, owner) = {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        // 只有当前 holder 能关自己的单（move 语义：不是你的就写不了）。
        let row: Option<(i64, i64, i64, String)> = tx
            .query_row(
                "SELECT f.holder_id, f.state, f.initiator_id, f.payload \
                 FROM main.flows f JOIN main.resource_types t ON t.id=f.type_id \
                 WHERE f.id=?1 AND t.code=?2",
                params![flow_raw, flow_engine::TYPE_IT_ASSET_CONFIRM],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .ok();
        let (holder, fstate, initiator, raw) =
            row.ok_or_else(|| anyhow!("流程不存在或类型不符"))?;
        if holder != me_raw {
            return Err(anyhow!("流程当前不在你手里（过你了你已放弃权利）"));
        }
        if fstate != flow_engine::FLOW_ACTIVE {
            return Err(anyhow!("流程已办结，不能重复提交"));
        }
        let payload = ConfirmPayload::parse(&raw)?;
        let owner = decide_owner(&tx, requested, &payload, initiator)?;
        let guid = guid_text_to_blob(&payload.device_id);

        // ① 设备是否已入库；未入库则从暂存搬行（同一事务，要么全成要么全退）。
        let known: Option<i64> = tx
            .query_row(
                "SELECT id FROM main.terminals WHERE machine_guid=?1",
                params![guid],
                |r| r.get(0),
            )
            .ok();
        let tid = match known {
            Some(id) => {
                // 已在台账：确认动作可改归属（IT 改拥有者），锚点不动。
                tx.execute(
                    "UPDATE main.terminals SET owner=?1, audit=?2 WHERE id=?3",
                    params![
                        owner,
                        append_audit(
                            &tx,
                            id,
                            &serde_json::json!({
                                "type": "owner_changed_on_confirm",
                                "at": now, "by": me_raw, "owner": owner
                            })
                            .to_string(),
                        )?,
                        id
                    ],
                )?;
                id
            }
            None => {
                #[allow(clippy::type_complexity)]
                let req: Option<(i64, Vec<u8>, Vec<u8>, i64)> = tx
                    .query_row(
                        "SELECT id, machine_guid, system_uuid, cpu FROM main.terminal_requests \
                         WHERE machine_guid=?1 AND state IN (0,2)",
                        params![guid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                    )
                    .ok();
                let (id, mguid, uuid, cpu_i) = req.ok_or_else(|| {
                    anyhow!("设备既不在台账也不在待确认暂存，无法确认入库")
                })?;
                let dept: i64 = tx
                    .query_row(
                        "SELECT dept_id FROM main.department_members WHERE user_id=?1 LIMIT 1",
                        params![owner],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                let audit = serde_json::json!([{
                    "type": "approved", "at": now, "by": me_raw, "owner": owner
                }])
                .to_string();
                tx.execute(
                    "INSERT INTO main.terminals \
                     (id,machine_guid,system_uuid,cpu,department,owner,owner_suffix,\
                      state,edit_mask,last_hello,audit) \
                     VALUES (?1,?2,?3,?4,?5,?6,'',0,0,?7,?8)",
                    params![id, mguid, uuid, cpu_i, dept, owner, now, audit],
                )?;
                // 锚点同步进 IT 源库（与握手续报同一函数，保证同构）。
                crate::api_terminal::publish_terminal_to_it_source(
                    &tx, id, &mguid, &uuid, cpu_i,
                )?;
                id
            }
        };
        // ② 暂存行结案（若存在）：记下确认人与归属，供审计与前端查状态。
        tx.execute(
            "UPDATE main.terminal_requests SET state=1, owner_id=?1, decided_at=?2, decided_by=?3 \
             WHERE machine_guid=?4 AND state<>1",
            params![owner, now, me_raw, guid],
        )?;
        // ③ 归属写进 IT 源库：投影方向是「源库 → 身份副本」，只在副本改 owner
        //    会被下一次 project_sources 覆盖回 0，所以两处必须同值。
        tx.execute(
            "UPDATE res.terminals SET owner=?1, \
             department=(SELECT department FROM main.terminals WHERE id=?2) WHERE id=?2",
            params![owner, tid],
        )?;
        // ④ 合并结果按增量块追加进 it 链（与 push_it_block 同存储语义，不解读）。
        tx.execute(
            "INSERT INTO res.it_chain (start,next_id,block,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                block_id_to_wire(block.id.time_bits()),
                block_id_to_wire(block.next_id.time_bits()),
                block_json, device_id, uploader, now
            ],
        )?;
        // ④ 关单，棒回发起人。
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq),0)+1 FROM main.flow_steps WHERE flow_id=?1",
            params![flow_raw],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE main.flows SET holder_id=?1, state=?2, seq=?3, outcome=?4, closed_at=?5 \
             WHERE id=?6",
            params![
                initiator,
                flow_engine::FLOW_CLOSED,
                seq,
                format!("确认完成：设备 {} 入库，owner={}", to_wire(tid), to_wire(owner)),
                now,
                flow_raw
            ],
        )?;
        tx.execute(
            "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
             VALUES (?1,?2,?3,?4,'back','确认入库，交出即失去写权',?5)",
            params![flow_raw, seq, me_raw, initiator, now],
        )?;
        tx.commit()?;
        (payload.device_id, owner)
    };

    // ⑤ 投影（事务外，与 push_it_block 一致）：资产明细 + 源库字段 + 身份副本。
    let assets = crate::api_resource::project_it_block(block)?;
    crate::api_resource::store_projected_assets(state, &assets)?;
    crate::api_resource::store_projected_source_terminals(state, block)?;
    {
        let db = state.db.lock().unwrap();
        a11::db::project_sources(&db)?;
    }
    crate::api_resource::emit_identity_snapshot(state)?;

    state.audit(
        "flow_resolved",
        &uploader,
        &format!(
            "flow={flow_id} device={subject} owner={} merged block next_id={}",
            to_wire(owner),
            block.next_id
        ),
    );
    Ok(vec![ServerMsg::FlowResolved {
        flow_id: flow_id.to_string(),
    }])
}

/// 读取并追加一台设备的审计流水（确认改归属时留痕）。
fn append_audit(
    tx: &rusqlite::Transaction<'_>,
    tid: i64,
    event: &str,
) -> Result<String> {
    let old: String = tx.query_row(
        "SELECT audit FROM main.terminals WHERE id=?1",
        params![tid],
        |r| r.get(0),
    )?;
    let mut list: Vec<serde_json::Value> = serde_json::from_str(&old).unwrap_or_default();
    if let Ok(v) = serde_json::from_str(event) {
        list.push(v);
    }
    if list.len() > 50 {
        list = list.split_off(list.len() - 50);
    }
    Ok(serde_json::to_string(&list).unwrap_or_else(|_| "[]".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::{ChangeOp, ClientMsg, Delta, IdKind, RawChange, SystemTimeId};
    use std::time::Duration;

    fn sample_block() -> SystemDelta {
        Delta::from_value(
            a11::model::ResourceId::new(a11::model::Id::from_raw(1)),
            SystemTimeId::new(100).to_id(IdKind::Delta),
            SystemTimeId::new(101).to_id(IdKind::Delta),
            &vec![RawChange::new(ChangeOp::Update, 1, b"{}".to_vec())],
        )
        .unwrap()
    }

    /// 一台设备的采集块（resource = 设备 id，payload 含终端资产列）。
    fn device_block(tid: i64, now: i64) -> SystemDelta {
        let payload = serde_json::json!({
            "__rid": tid,
            "terminal_id": tid,
            "cpu_model": "i7-12700",
            "brand_model": "Dell OptiPlex",
            "terminal_kind": 3,
            "memory": "16GB",
            "gpu": "Intel UHD",
            "os_version": "Windows 11",
            "os_install_time": now,
        });
        Delta::from_value(
            a11::model::RESOURCE_ID_IT,
            SystemTimeId::new(now - 1).to_id(IdKind::Delta),
            SystemTimeId::new(now).to_id(IdKind::Delta),
            &vec![RawChange {
                op: ChangeOp::Update,
                payload: payload.to_string().into_bytes(),
            }],
        )
        .unwrap()
    }

    fn slim_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_flow_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_identity.db");
        let mut ids = SystemTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        let cfg = crate::config::SecurityConfig {
            tls: false,
            tls_cert: String::new(),
            tls_key: String::new(),
            public_https: false,
            allowed_origins: Vec::new(),
            session_ttl: Duration::from_secs(3600),
            login_max_fail: 5,
            pangu_login_max_fail: 3,
            ip_login_max_fail: 20,
            login_lock: Duration::from_secs(60),
            audit_log: String::new(),
        };
        (AppState::new(conn, ids, cfg, None), dir)
    }

    fn add_user(state: &AppState, id: i64, name: &str) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.users (id,password,name,phone,email) VALUES (?1,'x',?2,'','')",
            params![id, name],
        )
        .unwrap();
    }

    fn session_of(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-test", &s, uid.to_string());
        s
    }

    fn hello_msg(guid: &str) -> ClientMsg {
        ClientMsg::TerminalHello {
            machine_guid: guid.to_string(),
            system_uuid: "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee".to_string(),
            cpu: "BFEBFBFF000A0655".to_string(),
            cpu_model: "i7-12700".to_string(),
            macs: vec!["AA-BB-CC-DD-EE-FF".to_string()],
            disk_serials: vec!["DISK001".to_string()],
            brand_model: "Dell OptiPlex".to_string(),
            terminal_kind: 3,
            memory: "16GB".to_string(),
            gpu: "Intel UHD".to_string(),
            disk_capacity: "512GB".to_string(),
            os_version: "Windows 11".to_string(),
            os_install_time: "2026-01-02 03:04:05".to_string(),
            monitors: String::new(),
        }
    }

    fn ack_tid(out: &[ServerMsg]) -> i64 {
        match &out[0] {
            ServerMsg::TerminalAck { terminal_id, .. } => terminal_id.parse().unwrap(),
            _ => panic!("期望 TerminalAck"),
        }
    }

    /// 提交 → IT 改 owner 确认 → 设备入库、归属生效、资源可绑定。
    #[test]
    fn confirm_admits_device_and_sets_owner() {
        let (st, dir) = slim_state("confirm_admit");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "IT管理员");
        add_user(&st, 300, "李四");
        let it_res =
            crate::api_resource::scope_resource_id(&st, crate::api_resource::SCOPE_IT).unwrap();
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "UPDATE main.resources SET owner_id=200 WHERE id=?1",
                params![it_res],
            )
            .unwrap();
        }

        // ① 握手：只进暂存
        let guid = "11111111-2222-3333-4444-555555555555";
        let tid = ack_tid(&crate::api_terminal::terminal_hello(&st, &hello_msg(guid), "127.0.0.1").unwrap());
        {
            let db = st.db.lock().unwrap();
            let n: i64 = db
                .query_row("SELECT COUNT(*) FROM main.terminals WHERE id=?1", params![tid], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "确认前不得入台账");
        }

        // ② 张三（第一登录人）提交
        let s100 = session_of(&st, "100");
        let block = device_block(tid, a11::util::datetime_i64());
        let out = submit_flow(&st, &s100, guid, &block).unwrap();
        let flow_id = match &out[0] {
            ServerMsg::FlowSubmitted { flow_id, .. } => flow_id.clone(),
            _ => panic!("期望 FlowSubmitted"),
        };
        {
            // 暂存行记下提交人，供 IT 默认归属
            let db = st.db.lock().unwrap();
            let sub: i64 = db
                .query_row(
                    "SELECT submitter FROM main.terminal_requests WHERE id=?1",
                    params![tid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(sub, 100, "暂存应记住提交人");
        }

        // ③ IT 管理员确认并把 owner **改成李四**（默认是提交人张三，这里验证可改）
        let s200 = session_of(&st, "200");
        resolve_flow(
            &st,
            &s200,
            &flow_id,
            "99999999-8888-7777-6666-555555555555",
            &block,
            &to_wire(300),
        )
        .unwrap();

        {
            let db = st.db.lock().unwrap();
            let owner: i64 = db
                .query_row("SELECT owner FROM main.terminals WHERE id=?1", params![tid], |r| r.get(0))
                .unwrap();
            assert_eq!(owner, 300, "确认后设备归属 = IT 指定的人（不是默认提交人）");
            let n: i64 = db
                .query_row("SELECT COUNT(*) FROM res.terminals WHERE id=?1", params![tid], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 1, "锚点应同步进 IT 源库");
            let (state, req_owner): (i64, i64) = db
                .query_row(
                    "SELECT state, owner_id FROM main.terminal_requests WHERE id=?1",
                    params![tid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(state, 1, "暂存应置已入库");
            assert_eq!(req_owner, 300);
            let fstate: i64 = db
                .query_row(
                    "SELECT state FROM main.flows WHERE id=?1",
                    params![block_id_from_wire(&flow_id).unwrap()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fstate, flow_engine::FLOW_CLOSED, "确认后流程应办结");
        }

        // ④ 入库后可离线：再握手应 confirmed
        let out = crate::api_terminal::terminal_hello(&st, &hello_msg(guid), "127.0.0.1").unwrap();
        match &out[0] {
            ServerMsg::TerminalAck { status, offline_allowed, .. } => {
                assert_eq!(status, a11::terminal::STATUS_CONFIRMED);
                assert!(*offline_allowed, "入库后允许离线");
            }
            _ => panic!(),
        }

        // ⑤ 李四（确认后的拥有者）把自己的资源绑到这台设备；张三绑不上
        let mine = {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.resources \
                 (id,name,kind_id,ref_id,owner_id,terminal_id,state,created_at) \
                 VALUES (7001,'李四的资源',1,0,300,0,1,0)",
                [],
            )
            .unwrap();
            7001
        };
        let s300 = session_of(&st, "300");
        // 未绑定时：列得出来（等着勾选）
        assert!(crate::api_resource::list_unbound_resources(&st, &s300).unwrap().len() >= 1);
        // 设备已归李四，张三有资源也绑不上这台机器
        assert!(crate::api_resource::bind_resource(&st, &s100, &mine.to_string(), guid).is_err());
        crate::api_resource::bind_resource(&st, &s300, &mine.to_string(), guid).unwrap();
        {
            let db = st.db.lock().unwrap();
            let t: i64 = db
                .query_row("SELECT terminal_id FROM main.resources WHERE id=?1", params![mine], |r| r.get(0))
                .unwrap();
            assert_eq!(t, tid, "绑定后修改终端 = 当前设备");
        }
        // IT 的资源不归李四，绑不上
        assert!(crate::api_resource::bind_resource(&st, &s300, &to_wire(it_res), guid).is_err());

        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 1 号匿名通道没有自荐归属：确认时必须显式指定 owner，否则拒绝。
    #[test]
    fn anon_submit_requires_owner_on_confirm() {
        let (st, dir) = slim_state("anon_owner");
        add_user(&st, 200, "IT管理员");
        let guid = "22222222-3333-4444-5555-666666666666";
        let tid = ack_tid(&crate::api_terminal::terminal_hello(&st, &hello_msg(guid), "127.0.0.1").unwrap());
        let s1 = session_of(&st, "1");
        let block = device_block(tid, a11::util::datetime_i64());
        let out = submit_flow(&st, &s1, guid, &block).unwrap();
        let flow_id = match &out[0] {
            ServerMsg::FlowSubmitted { flow_id, .. } => flow_id.clone(),
            _ => panic!(),
        };
        let s200 = session_of(&st, "200");
        let confirm = resolve_flow(&st, &s200, &flow_id, "33333333-4444-5555-6666-777777777777", &block, "");
        assert!(confirm.is_err(), "1 号无自荐，必须指定拥有者");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn payload_roundtrip_keeps_block_and_owner() {
        let raw = serde_json::to_string(&ConfirmPayload {
            device_id: "guid-1".to_string(),
            base: "100".to_string(),
            block: sample_block(),
            submitter: 42,
            owner_candidate: 42,
            terminal_id: 7,
        })
        .unwrap();
        let p = ConfirmPayload::parse(&raw).unwrap();
        assert_eq!(p.device_id, "guid-1");
        assert_eq!(p.base, "100");
        assert_eq!(p.block.id.time_bits(), 100);
        let changes: Vec<RawChange> = p.block.into_value().unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(p.submitter, 42);
        assert_eq!(p.owner_candidate, 42);
    }

    #[test]
    fn legacy_payload_without_submitter_still_parses() {
        // 旧版 asset 发的载荷没有新增字段：默认 0，不能因此解析失败。
        let raw = serde_json::json!({
            "device_id": "g", "base": "1",
            "block": {"resource_id": "1", "id": "1", "next_id": "2", "payload": "[]"}
        })
        .to_string();
        let p = ConfirmPayload::parse(&raw).unwrap();
        assert_eq!(p.submitter, 0);
        assert_eq!(p.owner_candidate, 0);
    }

    /// 1 号是占位账号：即使 IT 在确认时手填 1 号，也不许成为设备拥有者。
    #[test]
    fn anon_1_cannot_be_device_owner() {
        let (st, dir) = slim_state("owner_rule");
        add_user(&st, 100, "张三");
        let payload = ConfirmPayload {
            device_id: "g".to_string(),
            base: "1".to_string(),
            block: sample_block(),
            submitter: a11::db::ASSET_ANON_ID,
            owner_candidate: 0,
            terminal_id: 1,
        };
        let db = st.db.lock().unwrap();
        let e = decide_owner(&db, Some(a11::db::ASSET_ANON_ID), &payload, a11::db::ASSET_ANON_ID)
            .unwrap_err();
        assert!(e.to_string().contains("占位"), "{e}");
        // 0 号（盘古）同样不行
        assert!(decide_owner(&db, Some(0), &payload, 0).is_err());
        // 真实用户可以
        assert_eq!(decide_owner(&db, Some(100), &payload, 0).unwrap(), 100);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flow_states_are_distinct() {
        assert_ne!(flow_engine::FLOW_ACTIVE, flow_engine::FLOW_CLOSED);
        assert_ne!(flow_engine::FLOW_REJECTED, flow_engine::FLOW_CLOSED);
        assert_eq!(a11::db::ASSET_ANON_ID, 1);
    }
}
