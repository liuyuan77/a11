//! 盘古定向分发：把一批人事 / IT 内容指定给某个人，等目标设备出现再下传。
//!
//! # 为什么是「流程」
//!
//! 分发不是广播：盘古在本地选好内容、指定一个接收人，内容要一直等到**那个人的
//! 设备上线**才算送到。这与流程的语义完全对上——
//! `initiator = PANGU（11 号）`、`holder = 目标人`、内容增量挂在流程时间轴上，
//! 目标设备出现（登录）→ 拉流程 + 取增量 → 落本地 → 回执 `AckDispatch` 办结。
//! 用户 2026-12-07 定调：「内容大一点的流程」。
//!
//! # 谁能发起
//!
//! 只认 **PANGU（11 号）+ 无设备会话**（盘古通道）。盘古是起源工具，不受设备准入限制；
//! 反过来，任何客户端会话（带设备）都发不了分发，避免「谁都往别人机器塞内容」。
//!
//! # 投递边界
//!
//! 增量进链时写 `target_user = 目标人`；拉取侧（`pull_hr_blocks` / `pull_it_blocks`）
//! 只放行 `target_user=0（公开）` 与 `target_user=我` 的增量。因此目标出现前，
//! 这几条增量对任何人（包括发起人自己）都不可拉——「等设备出现」是真的等。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::json;

use a11::model::{
    block_id_to_wire, DispatchView, RawChange, ServerMsg, Delta,
};
use a11::util::{to_raw, to_wire};

use crate::flow_engine;
use crate::state::{AppState, Session};

/// 分发流程的类型编码（资源类型表里的 code）。
pub(crate) const DISPATCH_TYPE: &str = "content_dispatch";

/// 盘古通道：仅 PANGU（11 号）、且会话没有设备上下文。
///
/// 无设备是刻意的——盘古跑在服务器本机，本来就不该被「设备归属」绑住；
/// 有设备的 PANGU 是「在女娲里登录」，那是普通用户身份，不能发分发。
pub(crate) fn require_pangu_channel(_state: &AppState, session: &Session) -> Result<i64> {
    let me = to_raw(&session.current_uid()?)?;
    if me != a11::db::PANGU_ID {
        return Err(anyhow!("只有盘古（11 号）可以指定下发内容"));
    }
    if session.current_device().is_some() {
        return Err(anyhow!("盘古通道不能带设备身份：请在盘古工具里操作"));
    }
    Ok(me)
}

/// 校验目标：真实用户、不是系统占位号（1 号资产匿名、11 号 PANGU）。
fn require_target(state: &AppState, target: i64) -> Result<()> {
    if target == a11::db::PANGU_ID || target == a11::db::ASSET_ANON_ID {
        return Err(anyhow!("1 号与 11 号是系统占位账号，不能作为内容接收人"));
    }
    let db = state.db.lock().unwrap();
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![target],
        |r| r.get(0),
    )?;
    if n == 0 {
        return Err(anyhow!("目标用户不存在：{}", to_wire(target)));
    }
    Ok(())
}

/// 盘古发起一次定向分发：写增量（只投给目标）+ 开一条流程（holder=目标人）。
pub(crate) fn dispatch_content(
    state: &AppState,
    session: &Arc<Session>,
    resource_id: i64,
    target: &str,
    summary: &str,
    delta: &Delta,
) -> Result<Vec<ServerMsg>> {
    let me = require_pangu_channel(state, session)?;
    let target_raw = to_raw(target)?;
    require_target(state, target_raw)?;
    // 分发只支持人事 / IT 两个锚点（去 scope 后直接按 resource_id 判定）。
    if resource_id != crate::api_resource::RES_HR && resource_id != crate::api_resource::RES_IT {
        return Err(anyhow!("分发 resource_id 只能是 hr / it 锚点，收到 {resource_id}"));
    }
    let changes: Vec<RawChange> = delta.into_value()?;
    if changes.is_empty() {
        return Err(anyhow!("内容增量为空：没有可下发的变化"));
    }
    // 服务器按包上 resource_id 路由分发：必须与目标锚点一致，防「张三的货给了李四」。
    let got_raw = delta.resource_id.as_i64();
    if got_raw != resource_id {
        return Err(anyhow!(
            "增量 resource_id({got_raw}) 与目标锚点({resource_id}) 不符"
        ));
    }

    // 单表 deltas 按 resource_id 分区；建表入口统一。
    crate::api_sync::ensure_chain_for(state, resource_id)?;
    let is_full = delta.id.time_bits() == 0;
    let count = changes.len();
    // Delta 自定义 serde 直接产出 Web 增量 JSON，不再中转。
    let payload = serde_json::to_string(delta)?;
    let now = a11::util::datetime_i64();
    let uploader = to_wire(me);
    let rid_wire = block_id_to_wire(delta.resource_id.as_i64());

    let seq: i64 = {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        if is_full {
            tx.execute(
                "INSERT INTO chain.deltas_history \
                 (seq,resource_id,id,next_id,payload,device_id,uploader,created_at,target_user,archived_at) \
                 SELECT seq,resource_id,id,next_id,payload,device_id,uploader,created_at,target_user,?1 \
                 FROM chain.deltas WHERE resource_id=?2",
                params![now, rid_wire],
            )?;
            tx.execute("DELETE FROM chain.deltas WHERE resource_id=?1", params![rid_wire])?;
        }
        tx.execute(
            "INSERT INTO chain.deltas \
             (resource_id,id,next_id,payload,device_id,uploader,created_at,target_user) \
             VALUES (?1,?2,?3,?4,'',?5,?6,?7)",
            params![
                rid_wire,
                block_id_to_wire(delta.id.time_bits()),
                block_id_to_wire(delta.next_id.time_bits()),
                payload, uploader, now, target_raw
            ],
        )?;
        let seq = tx.last_insert_rowid();
        tx.commit()?;
        seq
    };

    let summary = if summary.trim().is_empty() {
        format!("资源 {resource_id} 内容 {count} 项")
    } else {
        summary.trim().to_string()
    };
    let flow_id = flow_engine::open_flow(
        state,
        &flow_engine::FlowSpec {
            type_code: DISPATCH_TYPE.to_string(),
            type_name: "内容分发".to_string(),
            initiator: me,
            holder: target_raw,
            resource_id: 0,
            correlation_id: 0,
            payload: json!({
                "resource_id": resource_id,
                "seq": seq.to_string(),
                "summary": summary,
                "count": count,
            })
            .to_string(),
            action: "dispatch".to_string(),
            note: summary.clone(),
        },
    )?;

    state.audit(
        "content_dispatch",
        &uploader,
        &format!(
            "resource_id={resource_id} target={} delta={}..{} count={} seq={seq} flow={}",
            to_wire(target_raw),
            block_id_to_wire(delta.id.time_bits()),
            block_id_to_wire(delta.next_id.time_bits()),
            count,
            to_wire(flow_id)
        ),
    );

    Ok(vec![ServerMsg::DispatchState {
        items: vec![DispatchView {
            flow_id: to_wire(flow_id),
            resource_id,
            summary,
            sender_id: to_wire(me),
            state: "active".to_string(),
            created_at: to_wire(now),
        }],
    }])
}

/// 目标设备上线后查自己的分发（holder=我）。只返回自己的，别人看不到。
pub(crate) fn list_dispatches(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    let rows: Vec<(i64, i64, String, i64, i64)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, f.state, f.payload, f.created_at, f.initiator_id \
             FROM main.flows f JOIN main.resource_types t ON t.id=f.type_id \
             WHERE t.code=?1 AND f.holder_id=?2 ORDER BY f.created_at DESC LIMIT 100",
        )?;
        stmt.query_map(params![DISPATCH_TYPE, me], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let items = rows
        .into_iter()
        .map(|(id, st, payload, created_at, initiator)| {
            let p: serde_json::Value =
                serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
            DispatchView {
                flow_id: to_wire(id),
                resource_id: p.get("resource_id").and_then(|v| v.as_i64()).unwrap_or(0),
                summary: p
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                sender_id: to_wire(initiator),
                state: flow_engine::state_text(st).to_string(),
                created_at: to_wire(created_at),
            }
        })
        .collect();
    Ok(vec![ServerMsg::DispatchState { items }])
}

/// 目标设备把内容落到本地后回执：流程办结，holder 交回发起人（0 号）。
pub(crate) fn ack_dispatch(
    state: &AppState,
    session: &Arc<Session>,
    flow_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    let fid = to_raw(flow_id)?;
    let (holder, st, initiator): (i64, i64, i64) = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT holder_id, state, initiator_id FROM main.flows \
             WHERE id=?1 AND type_id=(SELECT id FROM main.resource_types WHERE code=?2)",
            params![fid, DISPATCH_TYPE],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("没有这条分发流程"))?
    };
    if holder != me {
        return Err(anyhow!("这条分发不属于你（未到你的环节）"));
    }
    if st != flow_engine::FLOW_ACTIVE {
        return Err(anyhow!("这条分发已办结或已作废"));
    }
    flow_engine::close_flow(
        state,
        fid,
        flow_engine::FLOW_CLOSED,
        "acknowledged",
        me,
        initiator,
        "ack",
        "内容已落到本地",
    )?;
    state.audit(
        "content_dispatch_ack",
        &to_wire(me),
        &format!("flow={} 已落本地，流程办结", to_wire(fid)),
    );
    Ok(vec![ServerMsg::DispatchAcked {
        flow_id: to_wire(fid),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use a11::model::{ChangeOp, Delta, IdKind, SystemTimeId, RESOURCE_ID_HR};
    use a11::util::to_raw;
    use crate::api_resource::{RES_HR, RES_SCHEDULE};

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_dispatch_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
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

    fn session(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-dispatch", &s, uid.to_string());
        s
    }

    fn sample_block(now: i64) -> Delta {
        Delta::from_value(
            RESOURCE_ID_HR,
            SystemTimeId::new(now - 1).to_id(IdKind::Delta),
            SystemTimeId::new(now).to_id(IdKind::Delta),
            &vec![RawChange::new(
                ChangeOp::Update,
                100,
                br#"{"kind":"user","__rid":100}"#.to_vec(),
            )],
        )
        .unwrap()
    }

    /// 定向：只有目标拉得到，别人（含发起人）拉不到。
    #[test]
    fn only_target_can_pull_dispatched_block() {
        let (st, dir) = test_state("target");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        let pangu = session(&st, "11");
        let now = 1_700_000_000_000i64;

        let r = dispatch_content(&st, &pangu, RES_HR, "100", "张三的人事档案", &sample_block(now))
            .unwrap();
        let flow_id = match &r[0] {
            ServerMsg::DispatchState { items } => items[0].flow_id.clone(),
            _ => panic!("期望 DispatchState"),
        };

        // 链上只有一行，target_user=100
        {
            let db = st.db.lock().unwrap();
            let (n, target): (i64, i64) = db
                .query_row(
                    "SELECT COUNT(*), MAX(target_user) FROM chain.deltas WHERE resource_id=?1",
                    params![block_id_to_wire(RES_HR)],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(n, 1);
            assert_eq!(target, 100, "增量必须只投给目标人");
            let holder: i64 = db
                .query_row("SELECT holder_id FROM main.flows WHERE id=?1", params![to_raw(&flow_id).unwrap()], |r| r.get(0))
                .unwrap();
            assert_eq!(holder, 100, "流程持棒人 = 目标人");
        }

        // 目标拉得到；非目标拉不到；发起人自己也拉不到
        let (t_blocks, _) = pull_blocks(&st, RES_HR, 100);
        assert_eq!(t_blocks.len(), 1, "目标应拉到 1 增量");
        let (other_blocks, _) = pull_blocks(&st, RES_HR, 200);
        assert_eq!(other_blocks.len(), 0, "非目标不应拉到定向增量");
        let (pangu_blocks, _) = pull_blocks(&st, RES_HR, a11::db::PANGU_ID);
        assert_eq!(pangu_blocks.len(), 0, "发起人也不应拉到（内容只给目标）");

        // 目标回执 → 流程办结，holder 回发起人
        let s100 = session(&st, "100");
        ack_dispatch(&st, &s100, &flow_id).unwrap();
        {
            let db = st.db.lock().unwrap();
            let (holder, state): (i64, i64) = db
                .query_row(
                    "SELECT holder_id, state FROM main.flows WHERE id=?1",
                    params![to_raw(&flow_id).unwrap()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(state, flow_engine::FLOW_CLOSED);
            assert_eq!(holder, a11::db::PANGU_ID, "办结后棒回发起人");
        }
        // 重复回执被拒（已办结）
        assert!(ack_dispatch(&st, &s100, &flow_id).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 发起权限：不是 PANGU / 带设备 / 目标非法，都发不出去。
    #[test]
    fn only_pangu_channel_can_dispatch() {
        let (st, dir) = test_state("auth");
        add_user(&st, 100, "张三");
        let now = 1_700_000_000_000i64;
        let b = sample_block(now);

        assert!(dispatch_content(&st, &session(&st, "100"), RES_HR, "100", "", &b).is_err());
        assert!(dispatch_content(&st, &session(&st, "11"), RES_SCHEDULE, "100", "", &b).is_err());
        assert!(dispatch_content(&st, &session(&st, "11"), RES_HR, "0", "", &b).is_err());
        assert!(dispatch_content(&st, &session(&st, "11"), RES_HR, "1", "", &b).is_err());
        assert!(dispatch_content(&st, &session(&st, "11"), RES_HR, "999", "", &b).is_err());

        // PANGU 带设备 = 在女娲里登录，不是盘古通道
        let s0 = session(&st, "11");
        s0.bind_device(crate::state::DeviceCtx {
            guid: "11111111-2222-3333-4444-555555555555".to_string(),
            terminal_id: 1,
            owner: 0,
            role: crate::state::DeviceRole::Owner,
        });
        assert!(dispatch_content(&st, &s0, RES_HR, "100", "", &b).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 公开增量与定向增量并存：目标能看到全部，别人只看得到公开的。
    #[test]
    fn public_and_targeted_blocks_mix() {
        let (st, dir) = test_state("mix");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        let pangu = session(&st, "11");
        let now = 1_700_000_000_000i64;

        // 先往链上放一个公开增量（模拟日常链），再定向一条增量给 100。
        crate::api_sync::ensure_chain_for(&st, RES_HR).unwrap();
        {
            let db = st.db.lock().unwrap();
            let json = serde_json::to_string(&sample_block(now)).unwrap();
            db.execute(
                "INSERT INTO chain.deltas (resource_id,id,next_id,payload,device_id,uploader,created_at,target_user) \
                 VALUES (?1,?2,?3,?4,'','1',0,0)",
                params![
                    block_id_to_wire(RESOURCE_ID_HR.as_i64()),
                    now.to_string(),
                    (now + 1).to_string(),
                    json
                ],
            )
            .unwrap();
        }
        dispatch_content(&st, &pangu, RES_HR, "100", "定向", &sample_block(now + 10)).unwrap();

        let (b100, _) = pull_blocks(&st, RES_HR, 100);
        let (b200, _) = pull_blocks(&st, RES_HR, 200);
        assert_eq!(b100.len(), 2, "目标：公开 + 定向");
        assert_eq!(b200.len(), 1, "非目标：只有公开增量");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn pull_blocks(state: &AppState, resource_id: i64, me: i64) -> (Vec<Delta>, String) {
        let msgs = crate::api_resource::pull_scope_blocks(state, resource_id, me, "", 200).unwrap();
        match &msgs[0] {
            ServerMsg::HrDeltas { deltas, cursor, .. } => (deltas.clone(), cursor.clone()),
            _ => panic!("期望 HrBlocks"),
        }
    }
}
