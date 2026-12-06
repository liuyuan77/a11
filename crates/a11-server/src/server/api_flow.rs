//! 终端确认流程（asset / nvwa 共用）：**走通用流程引擎，一套实现**。
//!
//! # 定位（2026-12-06 统一）
//!
//! 旧实现在 `res.flow_cache` 里存「块原文 + 基线游标」，状态机只有 1/2，
//! id 还借用 `IdKind::Resource`（0x0002）——同一个 kind 既是资源实例又是流程实例，
//! 按 kind 查流程会漏、查资源会捞到流程。现在全部并入 `flow_engine`：
//!
//! - 流程 id 用 `IdKind::Flow`（0x0011），与资源 id 域彻底分开；
//! - 状态用引擎的 1..5（流转中 / 办结 / 打回 / 抛弃 / 全盘否定）；
//! - 时间轴落在 `flow_steps`，步骤可审计；块内容放 `payload`（全量、体量小）；
//! - 写权按 `resources.owner_id` 判（见 `api_resource`），不再另设 receiver 列；
//! - **过你了你已放弃权利**：resolve 后棒回到发起人（1 号），流程办结。
//!
//! wire 命令名保持不变（asset / nvwa 不必重新发版）：入口仍是
//! `submit_flow` / `pull_flows` / `resolve_flow`，只是内部换成 move 语义。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{block_id_from_wire, FlowView, ServerMsg, WireBlock};
use a11::util::{to_raw, to_wire};

use crate::flow_engine::{self, FlowSpec};
use crate::state::{AppState, Session};

/// 流程 payload：终端确认要带的东西（全量块 + 基线 + 采集设备）。
#[derive(serde::Serialize, serde::Deserialize)]
struct ConfirmPayload {
    device_id: String,
    /// 基线游标（块的起点 id），供拥有者设备做三方合并的 merge-base。
    base: String,
    block: WireBlock,
}

impl ConfirmPayload {
    fn parse(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).map_err(|e| anyhow!("流程载荷无法解析：{e}"))
    }
}

/// 流程接收人 = "IT管理员"账号（IT 资源的拥有人、合并者）。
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

/// 把同一设备此前仍在流转的确认流程全部作废（发起人有权作废自己的单）。
///
/// 为什么必须做：`asset` 每次采集都会走一遍 `submit_flow`，而确认动作由人（IT
/// 管理员）在女娲侧做，可能滞后很久。若不去重，每次采集都新开一条 `active`，
/// `flows` 只增不减、`pull_flows` 永远撞 200 条上限，且同设备的旧快照与最新
/// 快照混在一起等人确认——「过你了你放弃权利」就成了「过你了还堆着」。
///
/// 取代关系只改状态与时间轴，**不删行**（与消息撤回同一哲学：作废是事实，
/// 不是抹除），审计可回溯「这条是被哪次提交取代的」。
fn supersede_same_device(state: &AppState, device_id: &str, by: i64) -> Result<usize> {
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
        // payload 是流程自带的载体，解析失败只跳过这一条，不影响新单签发。
        if let Ok(p) = ConfirmPayload::parse(&raw) {
            if p.device_id == device_id {
                flow_engine::abandon_flow(
                    state,
                    id,
                    by,
                    "superseded：同设备重复提交，由最新一条取代",
                )?;
                n += 1;
            }
        }
    }
    Ok(n)
}

/// 1 号匿名用户提交终端确认流程：开一条流程，第一棒交给 IT 管理员。
pub(crate) fn submit_flow(
    state: &AppState,
    session: &Arc<Session>,
    device_id: &str,
    block: &WireBlock,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    if me_raw != a11::db::ASSET_ANON_ID {
        return Err(anyhow!("只有 1 号资产工具匿名用户可以发终端确认流程"));
    }
    if device_id.trim().is_empty() {
        return Err(anyhow!("设备未认可：缺少 device_id"));
    }
    if block.changes.is_empty() {
        return Err(anyhow!("流程不能为空（无采集变更）"));
    }

    let receiver = receiver_of(state)?;
    let it_res = crate::api_resource::scope_resource_id(state, crate::api_resource::SCOPE_IT)?;
    // 同一设备的旧单先作废：只保留最新快照待确认。
    let superseded = supersede_same_device(state, device_id.trim(), me_raw)?;
    let payload = serde_json::to_string(&ConfirmPayload {
        device_id: device_id.trim().to_string(),
        base: block.id.clone(),
        block: block.clone(),
    })?;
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
                    "资产采集提交，待 IT 确认（changes={}，作废旧单 {} 条）",
                    block.changes.len(),
                    superseded
                )
            } else {
                format!("资产采集提交，待 IT 确认（changes={}）", block.changes.len())
            },
        },
    )?;
    state.audit(
        "flow_submitted",
        &me,
        &format!(
            "flow={} device={} changes={}",
            to_wire(flow_id),
            device_id,
            block.changes.len()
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

/// 拥有者在其设备完成合并后回写结果：**块进 it 链 + 关单（同一事务）**。
///
/// # 判权（2026-12-06 放宽，与「写资源」分开）
///
/// 确认动作由**人**做，人多设备是常态（办公机 + 笔记本），所以这里**不查
/// 「owner 名下唯一设备」**——那样 IT 管理员一旦有两台设备就永远确认不了。
/// 安全边界由 `holder_id` 承担：下手查出的 `holder != me` 直接拒绝，
/// 非持棒者一条都写不进去。`device_id` 只要求非空（记录在哪台机器上确认）。
///
/// 资源块的写入（`push_it_block`）仍走 `check_write_auth(scope=it)` 的唯一设备
/// 比对——那是资源归属的路由，与"谁来确认"是两件事。
pub(crate) fn resolve_flow(
    state: &AppState,
    session: &Arc<Session>,
    flow_id: &str,
    device_id: &str,
    block: &WireBlock,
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

    let block_json = serde_json::to_string(block)?;
    let now = a11::util::datetime_i64();
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        // 只有当前 holder 能关自己的单（move 语义：不是你的就写不了）。
        let row: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT f.holder_id, f.state, f.initiator_id \
                 FROM main.flows f JOIN main.resource_types t ON t.id=f.type_id \
                 WHERE f.id=?1 AND t.code=?2",
                params![flow_raw, flow_engine::TYPE_IT_ASSET_CONFIRM],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .ok();
        let (holder, fstate, initiator) =
            row.ok_or_else(|| anyhow!("流程不存在或类型不符"))?;
        if holder != me_raw {
            return Err(anyhow!("流程当前不在你手里（过你了你已放弃权利）"));
        }
        if fstate != flow_engine::FLOW_ACTIVE {
            return Err(anyhow!("流程已办结，不能重复提交"));
        }
        // 合并结果按增量块追加进 it 链（与 push_it_block 同存储语义，不解读）。
        tx.execute(
            "INSERT INTO res.it_chain (start,end,block,device_id,uploader,created_at) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![block.id, block.end, block_json, device_id, uploader, now],
        )?;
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
                "确认完成：合并且棒回发起人",
                now,
                flow_raw
            ],
        )?;
        tx.execute(
            "INSERT INTO main.flow_steps (flow_id,seq,from_holder,to_holder,action,note,at) \
             VALUES (?1,?2,?3,?4,'back','确认完成，交出即失去写权',?5)",
            params![flow_raw, seq, me_raw, initiator, now],
        )?;
        tx.commit()?;
    }
    state.audit(
        "flow_resolved",
        &uploader,
        &format!("flow={flow_id} merged block end={}", block.end),
    );
    Ok(vec![ServerMsg::FlowResolved {
        flow_id: flow_id.to_string(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::WireChange;
    use a11::sync::ChangeOp;

    fn sample_block() -> WireBlock {
        WireBlock {
            id: "100".to_string(),
            end: "101".to_string(),
            changes: vec![WireChange {
                op: ChangeOp::Update.as_u8(),
                resource: a11::model::block_id_to_wire(1),
                payload: "e30=".to_string(),
            }],
        }
    }

    #[test]
    fn payload_roundtrip_keeps_block_and_base() {
        let raw = serde_json::to_string(&ConfirmPayload {
            device_id: "guid-1".to_string(),
            base: "100".to_string(),
            block: sample_block(),
        })
        .unwrap();
        let p = ConfirmPayload::parse(&raw).unwrap();
        assert_eq!(p.device_id, "guid-1");
        assert_eq!(p.base, "100");
        assert_eq!(p.block.id, "100");
        assert_eq!(p.block.changes.len(), 1);
    }

    #[test]
    fn flow_states_are_distinct() {
        assert_ne!(flow_engine::FLOW_ACTIVE, flow_engine::FLOW_CLOSED);
        assert_ne!(flow_engine::FLOW_REJECTED, flow_engine::FLOW_CLOSED);
        assert_eq!(a11::db::ASSET_ANON_ID, 1);
    }
}
