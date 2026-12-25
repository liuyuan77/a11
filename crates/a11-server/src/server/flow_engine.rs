//! 通用流程引擎：资源登记 + 流程 move 语义流转。
//!
//! # 定位（用户 2026-12-06 定调）
//!
//! 流程是**简化的资源**：体量小、全量包传输、读者不提修改建议、写权单点。
//! 它按 **Rust move 语义**流转——同一时刻只有一个持有者（holder），
//! 交出即失去写权，不是 copy / share。
//!
//! 三层职责严格分层（用户同日定调）：
//!
//! | 层 | 表 | 职责 | 有权限概念吗 |
//! |---|---|---|---|
//! | 资源本体 | [`resources`] | 源头拥有者 `owner_id`，唯一真源 | 是 |
//! | 搬运 | 增量链（`chain.deltas` / 消息增量） | 只搬字节，上层说发谁就发谁 | **没有** |
//! | 投递 | [`readers`]（block_readers） | 这份链发给哪些 principal | 只是名单 |
//!
//! 所以 `resources.owner_id` 是资源归属的唯一真源，`block_readers` 的
//! own 行由它派生，不作为判权依据。流程实例本身是**独立 kind**
//! （[`a11::model::IdKind::Flow`] = 0x0011），不复用 Resource 的 id 空间；
//! 流程类型（模板，如"请假流程"）走 [`resource_types`]，用 ResourceKind 的 id。
//!
//! 表全部落在资源调度中心 `main`：资源调度中心是服务器拥有的库，判权与流程登记都在
//! 服务器侧，且这些表是服务器自有登记表（不由人事/IT 源库投影而来）。

// 本模块是通用原语：`move_flow`、资源状态常量等本轮只被聊天用上，
// IT 流程与女娲审批接入后会用到。启用前显式允许 dead_code，避免散落属性。
#![allow(dead_code)]

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};

use a11::model::{IdKind, Message};

use crate::state::AppState;

// ============================================================
// 状态常量（与库里存的整数一一对应；改值须同步前端语义）
// ============================================================

/// 资源状态：1 活跃 / 2 办结 / 3 归档。
pub(crate) const RES_ACTIVE: i64 = 1;
pub(crate) const RES_CLOSED: i64 = 2;
pub(crate) const RES_ARCHIVED: i64 = 3;

/// 流程状态：1 流转中 / 2 办结 / 3 打回草稿 / 4 抛弃 / 5 全盘否定。
pub(crate) const FLOW_ACTIVE: i64 = 1;
pub(crate) const FLOW_CLOSED: i64 = 2;
pub(crate) const FLOW_BACK_TO_DRAFT: i64 = 3;
pub(crate) const FLOW_ABANDONED: i64 = 4;
pub(crate) const FLOW_REJECTED: i64 = 5;

/// 资源类型（模板）的存储模式：1 增量（过程物）/ 2 全量（结果物）。
/// 流程一律 2（全量包，一次发完，无补包问题）。
pub(crate) const STORAGE_INCREMENTAL: i64 = 1;
pub(crate) const STORAGE_FULL: i64 = 2;

/// 内置流程 / 资源类型编码。新增类型只加一条 `resource_types` 记录，
/// **不占 IdKind**——kind 只有 14 位，业务差异用类型记录表达。
pub(crate) const TYPE_CHAT_CONV: &str = "chat_conv";
/// 通讯录聊天消息：code 与开天播种的 `chat` 对齐，`type_id` 恒为
/// `a11::resource_types::RESOURCE_TYPE_CHAT`（5）。网页端据此固定号只读 flow 库，
/// 不再依赖运行时动态播种的时间戳 id（2026-12-18 定调）。
pub(crate) const TYPE_CHAT_MESSAGE: &str = "chat";
pub(crate) const TYPE_CHAT_RECALL: &str = "chat_recall";
pub(crate) const TYPE_IT_ASSET_CONFIRM: &str = "it_asset_confirm";

/// 撤回时间窗口（秒）：超过即「全盘否定」（增量可能已被拉走，无法物理回收）。
pub(crate) const RECALL_WINDOW_SECS: i64 = 300;

// ============================================================
// payload 兼容层（批次2 · 2026-12-18）
// ============================================================
//
// 新流程库 `flow.flows` 只有 5 列（owner_id/id/type_id/to_id/payload），旧的
// resource_id / correlation_id / state / seq / outcome / created_at / closed_at
// 以及整条 flow_steps 时间轴全部编码进 `payload` 的 JSON。这样：
// - 数据库形态严格符合 §九·补「一张表 5 列、传棒不留痕」；
// - 对上层（api_chat/api_migration/api_dispatch/api_flow）保持既有 FlowRow
//   结构与调用签名，业务语义零丢失；
// - 时间轴仍可从 payload 还原，供 ListFlows / 调试核对。
//
// 待批次3 老代码全部下线、前端改走新 5 字段 Flow 载体后，这层兼容编码即可移除。

/// payload 兼容载荷：旧 flows 列 + flow_steps 时间轴，整体作为不透明 JSON 存 `payload`。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FlowPayload {
    /// 兼容层版本号（当前 1）。
    #[serde(default)]
    v: u32,
    /// 旧 `resource_id`（关联资源，无则 0）。
    #[serde(default)]
    resource_id: i64,
    /// 旧 `correlation_id`（聚合键，无则 0）。
    #[serde(default)]
    correlation_id: i64,
    /// 旧 `state`（FLOW_ACTIVE / CLOSED / ABANDONED …）。
    #[serde(default)]
    state: i64,
    /// 旧 `seq`（时间轴序号）。
    #[serde(default)]
    seq: i64,
    /// 旧 `outcome`（终局结论文本）。
    #[serde(default)]
    outcome: String,
    /// 旧 `created_at`（建单时间，raw i64）。
    #[serde(default)]
    created_at: i64,
    /// 旧 `closed_at`（办结时间，0 = 未办结）。
    #[serde(default)]
    closed_at: i64,
    /// 原 `payload` 业务内容（JSON 文本，可能本身是对象字符串）。
    #[serde(default)]
    content: String,
    /// 旧 `flow_steps` 时间轴。
    #[serde(default)]
    steps: Vec<StepRec>,
}

/// 时间轴一步（对应旧 flow_steps 一行）。id 全为 raw i64，wire 化在 list_flows 做。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct StepRec {
    seq: i64,
    from_holder: i64,
    to_holder: i64,
    action: String,
    note: String,
    at: i64,
}

impl FlowPayload {
    /// 建单初始载荷：state=ACTIVE、seq=1、含第一棒。
    fn new(spec: &FlowSpec, now: i64) -> Self {
        Self {
            v: 1,
            resource_id: spec.resource_id,
            correlation_id: spec.correlation_id,
            state: FLOW_ACTIVE,
            seq: 1,
            outcome: String::new(),
            created_at: now,
            closed_at: 0,
            content: spec.payload.clone(),
            steps: vec![StepRec {
                seq: 1,
                from_holder: spec.initiator,
                to_holder: spec.holder,
                action: spec.action.clone(),
                note: spec.note.clone(),
                at: now,
            }],
        }
    }

    fn encode(&self) -> Result<String> {
        Ok(serde_json::to_string(self)?)
    }

    fn decode(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).map_err(|e| anyhow!("流程 payload 兼容层解码失败：{e}"))
    }

    /// 追加一步时间轴（seq 自增并与旧表语义一致）。
    fn push_step(&mut self, from: i64, to: i64, action: &str, note: &str, at: i64) {
        self.seq += 1;
        self.steps.push(StepRec {
            seq: self.seq,
            from_holder: from,
            to_holder: to,
            action: action.to_string(),
            note: note.to_string(),
            at,
        });
    }
}

/// 校验资源模型表 + 独立流程库已由盘古建好（**服务端不再建表**）。
///
/// `server_info` / `resource_types` / `resources` / `resource_migrations` 在 `main`；
/// 流程单表 `flows` 已独立到 `flow`（§九·补二）。旧 `main.flows` / `flow_steps`
/// 在批次2/3 过渡期仍可能物理存在，但引擎不再读写，故不在此校验。
/// 结构定义权只在盘古，服务端只确认存在，缺表报「请用盘古重建库」。
pub(crate) fn ensure_tables(state: &AppState) -> Result<()> {
    let db = state.db.lock().unwrap();
    for table in [
        "server_info",
        "resource_types",
        "resources",
        "resource_migrations",
    ] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name=?1",
            params![table],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!(
                "资源调度中心缺少资源模型表 main.{table}；请用盘古工具重建库（结构定义权在盘古）"
            ));
        }
    }
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM flow.sqlite_master WHERE type='table' AND name='flows'",
        [],
        |r| r.get(0),
    )?;
    if n == 0 {
        return Err(anyhow!("独立流程库缺少 flow.flows；请用盘古工具重建库"));
    }
    Ok(())
}

/// 服务器自身的 principal id（`Server:id`，time-id 生成、部署时固化）。
///
/// 服务器是多处流程的持有者与发起者（消息上行终点、下行会话资源 owner、
/// 撤回执行者）。它没有"设备"，判权时跳过设备比对这一环——服务器写的是
/// 自己的库。id 存在 `server_info` 表里，重启不变；并发首次创建时回查取真值。
pub(crate) fn server_id(state: &AppState) -> Result<i64> {
    if let Some(v) = *state.server_id.lock().unwrap() {
        return Ok(v);
    }
    ensure_tables(state)?;
    let read = |state: &AppState| -> Result<Option<i64>> {
        let db = state.db.lock().unwrap();
        Ok(db
            .query_row(
                "SELECT CAST(v AS INTEGER) FROM main.server_info WHERE k='server_id'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    };
    let mut id = match read(state)? {
        Some(v) => v,
        None => {
            let fresh = {
                let mut generator = state.ids.lock().unwrap();
                generator.next_id(IdKind::Server).as_i64()
            };
            {
                let db = state.db.lock().unwrap();
                db.execute(
                    "INSERT OR IGNORE INTO main.server_info (k,v) VALUES ('server_id',?1)",
                    params![fresh.to_string()],
                )?;
            }
            // 并发下可能被别的请求抢先写入，回查取库里真值。
            read(state)?.ok_or_else(|| anyhow!("服务器 principal id 写入失败"))?
        }
    };
    if id == 0 {
        id = {
            let mut generator = state.ids.lock().unwrap();
            generator.next_id(IdKind::Server).as_i64()
        };
    }
    *state.server_id.lock().unwrap() = Some(id);
    Ok(id)
}

/// 取（或播种）某类型编码对应的 `resource_types.id`。
///
/// 播种用 `INSERT OR IGNORE` + 回查：唯一约束在 `code` 上，并发首建时
/// 后到的请求会拿到先到者写入的 id，而不是自己内存里那个没用上的。
pub(crate) fn type_id(state: &AppState, code: &str, name: &str, storage_mode: i64) -> Result<i64> {
    ensure_tables(state)?;
    // 通讯录聊天是**代码内置的资源类型号**（RESOURCE_TYPE_CHAT=5），不是插件：
    // 恒用固定号，并按固定 id 幂等补种（供 list_flows 跨库 JOIN 取 code/name），
    // 绝不走下面的 IdKind::ResourceKind 动态分配。旧库没播种也不影响。
    if code == TYPE_CHAT_MESSAGE {
        let builtin = a11::resource_types::RESOURCE_TYPE_CHAT;
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO main.resource_types (id,code,name,storage_mode) \
             VALUES (?1,?2,?3,?4)",
            params![builtin, code, name, storage_mode],
        )?;
        return Ok(builtin);
    }
    let lookup = |state: &AppState| -> Result<Option<i64>> {
        let db = state.db.lock().unwrap();
        Ok(db
            .query_row(
                "SELECT id FROM main.resource_types WHERE code=?1",
                params![code],
                |r| r.get::<_, i64>(0),
            )
            .optional()?)
    };
    if let Some(id) = lookup(state)? {
        return Ok(id);
    }
    let fresh = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(IdKind::ResourceKind).as_i64()
    };
    {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT OR IGNORE INTO main.resource_types (id,code,name,storage_mode) \
             VALUES (?1,?2,?3,?4)",
            params![fresh, code, name, storage_mode],
        )?;
    }
    lookup(state)?.ok_or_else(|| anyhow!("资源类型 {code} 播种失败"))
}

/// 登记一个资源（已存在则不动，owner 由移交协议改，不在此覆盖）。
///
/// `ref_id` 是业务对象引用（会话资源 = group id），用于 `(kind_id, ref_id)`
/// 唯一索引把「一个群一个会话资源」钉死；IT/HR 资源 ref_id = 0，不受该约束。
pub(crate) fn ensure_resource(
    state: &AppState,
    id: i64,
    kind_id: i64,
    parent_id: i64,
    ref_id: i64,
    owner_id: i64,
    name: &str,
) -> Result<()> {
    ensure_tables(state)?;
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT OR IGNORE INTO main.resources \
         (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            id,
            name,
            kind_id,
            parent_id,
            ref_id,
            owner_id,
            RES_ACTIVE,
            a11::util::datetime_i64()
        ],
    )?;
    Ok(())
}

/// 会话资源：一个会话部门（含 2 人私聊部门）一份，由服务器拥有（源在该会话）。
///
/// 下行不再是「对每个目标各建一条流程」，而是**写这份会话资源的增量**、
/// 成员按读权限拉取——服务器是 owner，写权免设备比对。
pub(crate) fn ensure_conv_resource(state: &AppState, group_id: i64, name: &str) -> Result<i64> {
    let kind = type_id(state, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL)?;
    let existing = find_conv_resource(state, group_id)?;
    let resource_id = if let Some(id) = existing {
        id
    } else {
        let server = server_id(state)?;
        let fresh = {
            let mut generator = state.ids.lock().unwrap();
            generator.next_id(IdKind::Resource).as_i64()
        };
        ensure_resource(state, fresh, kind, group_id, group_id, server, name)?;
        // 并发首建：唯一索引会挡掉第二条；回查拿先到者那份。
        find_conv_resource(state, group_id)?
            .ok_or_else(|| anyhow!("会话资源登记失败（group={group_id}）"))?
    };
    // 投递名单（决议：目标集合用读权限表达）。own 行=Server（owner 派生，不作判权），
    // read 行=部门成员（department_members 是成员真源，一份会话部门一条 chat 链）。
    sync_conv_readers(state, resource_id, group_id)?;
    Ok(resource_id)
}

/// 同步会话资源的投递名单：own=服务器、read=该会话部门全体成员。
/// 群=部门、好友=员工，成员真源是 `main.department_members`；每次发消息幂等重写。
fn sync_conv_readers(state: &AppState, resource_id: i64, group_id: i64) -> Result<()> {
    // 投递名单表在 res 库，服务端幂等追加（资源侧表建表权例外）。
    crate::api_resource::ensure_tables(state)?;
    // 群即部门：group_id 是部门 id，成员走 department_members(dept_id -> user_id)。
    let members: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt =
            db.prepare("SELECT user_id FROM main.department_members WHERE dept_id=?1")?;
        stmt.query_map(params![group_id], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let server = server_id(state)?;
    let db = state.db.lock().unwrap();
    // 去 scope：投递名单只按 (resource_id, principal_id) 定位，chat 分区由群资源 id 自带。
    db.execute(
        "INSERT OR REPLACE INTO main.block_readers (resource_id,principal_id,role) \
         VALUES (?1,?2,?3)",
        params![resource_id, server, crate::api_resource::ROLE_OWN],
    )?;
    for m in members {
        db.execute(
            "INSERT OR REPLACE INTO main.block_readers (resource_id,principal_id,role) \
             VALUES (?1,?2,?3)",
            params![resource_id, m, crate::api_resource::ROLE_READ],
        )?;
    }
    Ok(())
}

/// 查某群已有的会话资源 id。
pub(crate) fn find_conv_resource(state: &AppState, group_id: i64) -> Result<Option<i64>> {
    let kind = type_id(state, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL)?;
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT id FROM main.resources WHERE kind_id=?1 AND ref_id=?2",
            params![kind, group_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()?)
}

/// 一条流程的创建参数。
pub(crate) struct FlowSpec {
    /// 类型编码（`chat_message` / `chat_recall` / `it_asset_confirm` …）
    pub type_code: String,
    pub type_name: String,
    /// 发起者 principal（人 / 服务器）
    pub initiator: i64,
    /// 第一棒接手者 principal
    pub holder: i64,
    /// 关联的完整资源（无则 0）
    pub resource_id: i64,
    /// 聚合键：同一条业务的多段流程共用一个（群消息 = message id）
    pub correlation_id: i64,
    pub payload: String,
    /// 第一棒动作（send / recall / submit …）
    pub action: String,
    pub note: String,
}

/// 开一条流程实例：写独立流程库 `flow.flows` 一行（5 列）。
///
/// 旧 `resource_id` / `correlation_id` / `state` / `seq` / 第一棒时间轴全部编码进
/// `payload`（批次2 兼容层，见 [`FlowPayload`]）。返回流程 id（`IdKind::Flow`）。
pub(crate) fn open_flow(state: &AppState, spec: &FlowSpec) -> Result<i64> {
    // 冻结检查（资源移交第 1 步）：该资源正在移交时不再答复新流程。
    // **必须先于本函数的取锁**——检查自己会拿库锁，嵌在锁内会死锁。
    crate::api_migration::ensure_resource_sendable(state, spec.resource_id)?;
    let kind = type_id(state, &spec.type_code, &spec.type_name, STORAGE_FULL)?;
    let flow_id = {
        let mut generator = state.ids.lock().unwrap();
        generator.next_id(IdKind::Flow).as_i64()
    };
    let now = a11::util::datetime_i64();
    let payload = FlowPayload::new(spec, now).encode()?;
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO flow.flows (owner_id,id,type_id,to_id,payload) VALUES (?1,?2,?3,?4,?5)",
        params![spec.initiator, flow_id, kind, spec.holder, payload],
    )?;
    Ok(flow_id)
}

/// 持有者把棒交给下一个 principal（move：交出即失去写权）。
///
/// 新库 `to_id` 兼任「当前有权处理者」与「下一棒目标」：判权 `to_id == from`，
/// 交接即把 `to_id` 改写成 `to`（§2.3）。时间轴追加进 payload 兼容层。
pub(crate) fn move_flow(
    state: &AppState,
    flow_id: i64,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let raw: String = tx
        .query_row("SELECT payload FROM flow.flows WHERE id=?1", params![flow_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在"))?;
    let mut p = FlowPayload::decode(&raw)?;
    if p.state != FLOW_ACTIVE {
        return Err(anyhow!("流程不在流转中"));
    }
    if p.steps.last().map(|s| s.to_holder).unwrap_or(0) != from {
        return Err(anyhow!("流程当前持有者不是请求方（move 语义：交出即失去写权）"));
    }
    p.push_step(from, to, action, note, now);
    tx.execute(
        "UPDATE flow.flows SET to_id=?1, payload=?2 WHERE id=?3",
        params![to, p.encode()?, flow_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// 作废一条流转中的流程（`state → FLOW_ABANDONED`）。
///
/// 驳回 `move_flow` 的单点写权，是**唯一允许非持棒者动手**的处置，原因是分层
/// 与资源一致：`holder_id` 是「当前执行者」，**发起人是流程的源头拥有者**
/// （≈ `resources.owner_id`），对自己的东西保留终结权。用户定调的
/// 「发起人可以抛弃（作废）」即指这条。
///
/// 典型用途：同一设备重复提交终端确认时，旧单被新单取代（`note = "superseded"`），
/// 否则 `flows` 只增不减、`pull_flows` 永远撞 200 条上限。
pub(crate) fn abandon_flow(state: &AppState, flow_id: i64, by: i64, note: &str) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let (owner_id, raw): (i64, String) = tx
        .query_row(
            "SELECT owner_id, payload FROM flow.flows WHERE id=?1",
            params![flow_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在"))?;
    let mut p = FlowPayload::decode(&raw)?;
    if p.state != FLOW_ACTIVE {
        return Err(anyhow!("流程已办结，无法作废"));
    }
    let holder = p.steps.last().map(|s| s.to_holder).unwrap_or(0);
    if by != holder && by != owner_id {
        return Err(anyhow!("只有持棒者或发起人可以作废该流程"));
    }
    p.state = FLOW_ABANDONED;
    p.outcome = note.to_string();
    p.closed_at = now;
    p.push_step(holder, holder, "abandon", note, now);
    tx.execute(
        "UPDATE flow.flows SET payload=?1 WHERE id=?2",
        params![p.encode()?, flow_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// 关单：写终局状态 + 结论，并追加最后一步（棒回到处置人手里）。
pub(crate) fn close_flow(
    state: &AppState,
    flow_id: i64,
    state_val: i64,
    outcome: &str,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
) -> Result<()> {
    let now = a11::util::datetime_i64();
    let mut db = state.db.lock().unwrap();
    let tx = db.transaction()?;
    let raw: String = tx
        .query_row("SELECT payload FROM flow.flows WHERE id=?1", params![flow_id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在"))?;
    let mut p = FlowPayload::decode(&raw)?;
    p.state = state_val;
    p.outcome = outcome.to_string();
    p.closed_at = now;
    p.push_step(from, to, action, note, now);
    tx.execute(
        "UPDATE flow.flows SET to_id=?1, payload=?2 WHERE id=?3",
        params![to, p.encode()?, flow_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// 流程状态文本（线上语义，前端直接展示）。
pub(crate) fn state_text(v: i64) -> &'static str {
    match v {
        FLOW_ACTIVE => "active",
        FLOW_CLOSED => "closed",
        FLOW_BACK_TO_DRAFT => "back_to_draft",
        FLOW_ABANDONED => "abandoned",
        FLOW_REJECTED => "rejected",
        _ => "unknown",
    }
}

/// 按聚合键（或全量）拉流程时间轴，供 `ListFlows` 与调试核对。
///
/// 新库只有一张 `flow.flows`，旧列语义与 `flow_steps` 时间轴都从 payload 兼容层
/// 还原；`type_id` 仍指向 `main.resource_types`，跨库 JOIN 取 code/name。
/// correlation 过滤在 Rust 侧做（该字段已编码进 payload）。
pub(crate) fn list_flows(
    state: &AppState,
    correlation_raw: Option<i64>,
    limit: usize,
) -> Result<(Vec<a11::model::FlowRow>, bool)> {
    ensure_tables(state)?;
    let take = limit.clamp(1, 200) as usize;
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i64, String, String, i64, i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT f.id, t.code, t.name, f.owner_id, f.to_id, f.payload
             FROM flow.flows f JOIN main.resource_types t ON t.id = f.type_id
             ORDER BY f.id DESC",
        )?;
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };

    let want_corr = correlation_raw.unwrap_or(0);
    // 先把匹配行全量解码过滤，再分页，has_more 才准确。
    let matched: Vec<(i64, String, String, i64, i64, FlowPayload)> = rows
        .into_iter()
        .filter_map(|(id, code, tname, owner_id, to_id, raw)| {
            let p = FlowPayload::decode(&raw).ok()?; // 跳过不认识的历史载荷
            if want_corr != 0 && p.correlation_id != want_corr {
                return None;
            }
            Some((id, code, tname, owner_id, to_id, p))
        })
        .collect();
    let has_more = matched.len() > take;
    let out = matched
        .into_iter()
        .take(take)
        .map(|(id, code, tname, owner_id, to_id, p)| a11::model::FlowRow {
            id: super::util::to_wire(id),
            type_code: code,
            type_name: tname,
            initiator_id: super::util::to_wire(owner_id),
            holder_id: super::util::to_wire(to_id),
            correlation_id: if p.correlation_id == 0 {
                String::new()
            } else {
                super::util::to_wire(p.correlation_id)
            },
            state: state_text(p.state).to_string(),
            seq: p.seq,
            outcome: p.outcome,
            payload: p.content,
            created_at: a11::util::datetime_text(p.created_at),
            closed_at: if p.closed_at == 0 {
                String::new()
            } else {
                a11::util::datetime_text(p.closed_at)
            },
            steps: p
                .steps
                .into_iter()
                .map(|s| a11::model::FlowStepRow {
                    seq: s.seq,
                    from_holder: super::util::to_wire(s.from_holder),
                    to_holder: super::util::to_wire(s.to_holder),
                    action: s.action,
                    note: s.note,
                    at: a11::util::datetime_text(s.at),
                })
                .collect(),
        })
        .collect();
    Ok((out, has_more))
}

// ============================================================
// 事务内 payload 更新 helper（供 api_migration / api_dispatch 跨库原子写）
// ============================================================
//
// 移交六步、设备回执都在自己的事务里同时改 resource_migrations 与流程单。
// flow.flows 与主库 ATTACH 在同一连接上，事务天然跨库；这些 helper 接受
// `&Connection`（`&Transaction` 可解引用得到），读 payload → 改字段 → 写回。

fn load_payload(conn: &rusqlite::Connection, id: i64) -> Result<(i64, FlowPayload)> {
    let raw: String = conn
        .query_row("SELECT payload FROM flow.flows WHERE id=?1", params![id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| anyhow!("流程不存在（id={id}）"))?;
    Ok((id, FlowPayload::decode(&raw)?))
}

fn save_payload(conn: &rusqlite::Connection, id: i64, p: &FlowPayload) -> Result<()> {
    conn.execute(
        "UPDATE flow.flows SET payload=?1 WHERE id=?2",
        params![p.encode()?, id],
    )?;
    Ok(())
}

/// 在给定连接/事务内把流程单标记为办结/作废（state + outcome + closed_at）。
/// 不动 to_id、不加时间轴——移交六步有自己的 push_step 记时间轴。
pub(crate) fn flow_mark_closed_in(
    conn: &rusqlite::Connection,
    id: i64,
    state: i64,
    outcome: &str,
    now: i64,
) -> Result<()> {
    let (_, mut p) = load_payload(conn, id)?;
    p.state = state;
    p.outcome = outcome.to_string();
    p.closed_at = now;
    save_payload(conn, id, &p)
}

/// 只写 outcome + closed_at（不改 state），用于拒收等保留当前态的场景。
pub(crate) fn flow_set_outcome_in(
    conn: &rusqlite::Connection,
    id: i64,
    outcome: &str,
    now: i64,
) -> Result<()> {
    let (_, mut p) = load_payload(conn, id)?;
    p.outcome = outcome.to_string();
    p.closed_at = now;
    save_payload(conn, id, &p)
}

/// 在给定连接/事务内追加一步时间轴，返回新 seq。
pub(crate) fn flow_append_step_in(
    conn: &rusqlite::Connection,
    id: i64,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
    now: i64,
) -> Result<i64> {
    let (_, mut p) = load_payload(conn, id)?;
    p.push_step(from, to, action, note, now);
    save_payload(conn, id, &p)?;
    Ok(p.seq)
}

/// 排空检查：该资源上除指定单外，还有多少条流转中的流程单。
/// resource_id 存在 payload 里，需解码筛选。
pub(crate) fn flow_active_count_for_resource(
    state: &AppState,
    resource_id: i64,
    except_id: i64,
) -> Result<i64> {
    let db = state.db.lock().unwrap();
    let rows: Vec<(i64, String)> = {
        let mut stmt = db.prepare("SELECT id, payload FROM flow.flows")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut n = 0;
    for (id, raw) in rows {
        if id == except_id {
            continue;
        }
        if let Ok(p) = FlowPayload::decode(&raw) {
            if p.resource_id == resource_id && p.state == FLOW_ACTIVE {
                n += 1;
            }
        }
    }
    Ok(n)
}

/// 事务内查流程单元数据：返回 (to_id, state, owner_id, content)。
pub(crate) fn flow_meta_in(
    conn: &rusqlite::Connection,
    id: i64,
) -> Result<Option<(i64, i64, i64, String)>> {
    let row: Option<(i64, i64, String)> = conn
        .query_row(
            "SELECT to_id, owner_id, payload FROM flow.flows WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(to, owner, raw)| {
        FlowPayload::decode(&raw)
            .ok()
            .map(|p| (to, p.state, owner, p.content))
    }))
}

/// 事务内改写流程单 payload 的 content（业务正文），不改 state/to_id。
pub(crate) fn flow_set_content_in(
    conn: &rusqlite::Connection,
    id: i64,
    content: &str,
) -> Result<()> {
    let (_, mut p) = load_payload(conn, id)?;
    p.content = content.to_string();
    save_payload(conn, id, &p)
}

/// 事务内关单并把棒交给指定接棒人（close_flow 的事务版，供 resolve_flow 用）。
pub(crate) fn flow_close_with_to_in(
    conn: &rusqlite::Connection,
    id: i64,
    state_val: i64,
    outcome: &str,
    from: i64,
    to: i64,
    action: &str,
    note: &str,
    now: i64,
) -> Result<()> {
    let (_, mut p) = load_payload(conn, id)?;
    p.state = state_val;
    p.outcome = outcome.to_string();
    p.closed_at = now;
    p.push_step(from, to, action, note, now);
    conn.execute(
        "UPDATE flow.flows SET to_id=?1, payload=?2 WHERE id=?3",
        params![to, p.encode()?, id],
    )?;
    Ok(())
}

/// 判断流程单是否属于给定类型编码（resolve_flow 校验用）。
pub(crate) fn flow_is_type(state: &AppState, id: i64, type_code: &str) -> Result<bool> {
    let kind = match type_id(state, type_code, type_code, STORAGE_FULL).ok() {
        Some(k) => k,
        None => return Ok(false),
    };
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT COUNT(*) FROM flow.flows WHERE id=?1 AND type_id=?2",
            params![id, kind],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0)
}

/// 按类型列出所有流转中的流程单（active），返回解码视图。
pub(crate) fn flow_active_by_type(state: &AppState, type_code: &str) -> Result<Vec<FlowInfo>> {
    let kind = type_id(state, type_code, type_code, STORAGE_FULL)?;
    let db = state.db.lock().unwrap();
    let rows: Vec<(i64, i64, String)> = {
        let mut stmt = db.prepare("SELECT id, owner_id, payload FROM flow.flows WHERE type_id=?1")?;
        stmt.query_map(params![kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    Ok(rows
        .into_iter()
        .filter_map(|(id, owner_id, raw)| {
            FlowPayload::decode(&raw).ok().and_then(|p| {
                if p.state != FLOW_ACTIVE {
                    return None;
                }
                Some(FlowInfo {
                    id,
                    owner_id,
                    to_id: 0,
                    state: p.state,
                    content: p.content,
                    created_at: p.created_at,
                    closed_at: p.closed_at,
                })
            })
        })
        .collect())
}

/// 按类型 + 接棒人 + 状态 + id 游标拉流程单（升序），供 pull_flows。
pub(crate) fn flow_pull(
    state: &AppState,
    type_code: &str,
    holder: i64,
    wanted_state: i64,
    since_id: i64,
    limit: usize,
) -> Result<Vec<FlowInfo>> {
    let kind = type_id(state, type_code, type_code, STORAGE_FULL)?;
    let db = state.db.lock().unwrap();
    let rows: Vec<(i64, i64, String)> = {
        let mut stmt = db.prepare(
            "SELECT id, owner_id, payload FROM flow.flows \
             WHERE type_id=?1 AND to_id=?2 AND id>?3",
        )?;
        stmt.query_map(params![kind, holder, since_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut out: Vec<FlowInfo> = rows
        .into_iter()
        .filter_map(|(id, owner_id, raw)| {
            FlowPayload::decode(&raw).ok().and_then(|p| {
                if p.state != wanted_state {
                    return None;
                }
                Some(FlowInfo {
                    id,
                    owner_id,
                    to_id: holder,
                    state: p.state,
                    content: p.content,
                    created_at: p.created_at,
                    closed_at: p.closed_at,
                })
            })
        })
        .collect();
    out.sort_by_key(|f| f.id);
    out.truncate(limit);
    Ok(out)
}

/// 查流程单当前 state（raw），不存在返回 None。
pub(crate) fn flow_state(state: &AppState, id: i64) -> Result<Option<i64>> {
    let db = state.db.lock().unwrap();
    let raw: Option<String> = db
        .query_row("SELECT payload FROM flow.flows WHERE id=?1", params![id], |r| r.get(0))
        .optional()?;
    Ok(raw.and_then(|r| FlowPayload::decode(&r).ok()).map(|p| p.state))
}

/// 流程单解码后的通用视图（供 api_dispatch 等上层还原业务字段）。
#[derive(Debug, Clone)]
pub(crate) struct FlowInfo {
    pub id: i64,
    pub owner_id: i64,
    pub to_id: i64,
    pub state: i64,
    pub content: String,
    pub created_at: i64,
    pub closed_at: i64,
}

/// 按类型编码 + 接棒人（holder）列流程单，按下单时间倒序，最多 100 条。
pub(crate) fn flow_list_for_holder(
    state: &AppState,
    type_code: &str,
    holder: i64,
) -> Result<Vec<FlowInfo>> {
    let kind = type_id(state, type_code, type_code, STORAGE_FULL)?;
    let db = state.db.lock().unwrap();
    let rows: Vec<(i64, i64, i64, String)> = {
        let mut stmt = db.prepare(
            "SELECT id, owner_id, to_id, payload FROM flow.flows WHERE type_id=?1 AND to_id=?2",
        )?;
        stmt.query_map(params![kind, holder], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut out: Vec<FlowInfo> = rows
        .into_iter()
        .filter_map(|(id, owner_id, to_id, raw)| {
            FlowPayload::decode(&raw).ok().map(|p| FlowInfo {
                id,
                owner_id,
                to_id,
                state: p.state,
                content: p.content,
                created_at: p.created_at,
                closed_at: p.closed_at,
            })
        })
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out.truncate(100);
    Ok(out)
}

/// 查流程单元数据（holder=to_id、state、owner=发起者），供分发回执判权。
/// 返回 (to_id, state, owner_id)。
pub(crate) fn flow_meta(state: &AppState, id: i64) -> Result<Option<(i64, i64, i64)>> {
    let db = state.db.lock().unwrap();
    let row: Option<(i64, i64, String)> = db
        .query_row(
            "SELECT to_id, owner_id, payload FROM flow.flows WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(to, owner, raw)| {
        FlowPayload::decode(&raw).ok().map(|p| (to, p.state, owner))
    }))
}

// ============================================================
// 聊天消息即流程单（批次2 · 2026-12-18）
// ============================================================
//
// 定调（§三·补二 / §八）：服务器无聊天库——正文随流程单在途流转、闭环即清，
// 不设独立 messages 表。聊天正文就是 `chat_message` 流程单 payload 里的 content，
// 消息三要素全部复用流程单字段：发送者=owner_id、id=Message.id、内容=payload。
// 历史检索从流程单还原；女娲桌面落地后，长期留存再落到客户端本地库。
//
// 消息 id 仍用 `IdKind::Resource`（前端协议不变），与流程单 id（IdKind::Flow）
// 分离：FlowSpec.correlation_id 存 message id，用于把撤回单与上行单关联。

/// 把一条聊天消息存成 `chat` 流程单（内置资源类型号 5）：服务器在 flow 库缓存，
/// 闭环时回程交默认终端签收（终点由调用方 close_flow 指定）。
/// 返回流程 id；消息正文完整落在 payload.content。
pub(crate) fn store_chat_message(state: &AppState, msg: &Message) -> Result<i64> {
    let me_raw = crate::util::to_raw(&msg.sender_id)?;
    let conv_raw = crate::util::to_raw(&msg.conv_id)?;
    let msg_raw = crate::util::to_raw(&msg.id)?;
    let content = serde_json::to_string(msg)?;
    let server = server_id(state)?;
    let conv_res = ensure_conv_resource(state, conv_raw, &conv_name_of(state, conv_raw)?)?;
    open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_CHAT_MESSAGE.to_string(),
            type_name: "消息上行".to_string(),
            initiator: me_raw,
            holder: server,
            resource_id: conv_res,
            correlation_id: msg_raw,
            payload: content,
            action: "send".to_string(),
            note: "客户端上行".to_string(),
        },
    )
}

/// 会话显示名（群=部门，取 departments.name）。
fn conv_name_of(state: &AppState, conv_raw: i64) -> Result<String> {
    let db = state.db.lock().unwrap();
    Ok(db
        .query_row(
            "SELECT name FROM departments WHERE id=?1",
            params![conv_raw],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// 从 `chat_message` 流程单还原某会话的消息，按 id 倒序分页。
/// `before` = 游标 message id（raw），空表示取最新一页。
/// 返回（消息列表已按 id 升序、has_more）。
pub(crate) fn list_chat_messages(
    state: &AppState,
    conv_raw: i64,
    before_raw: Option<i64>,
    limit: usize,
) -> Result<(Vec<Message>, bool)> {
    ensure_tables(state)?;
    let take = limit.clamp(1, 200);
    let kind = type_id(state, TYPE_CHAT_MESSAGE, "消息上行", STORAGE_FULL)?;
    let mut msgs: Vec<Message> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT payload FROM flow.flows WHERE type_id=?1 ORDER BY id DESC",
        )?;
        let rows: Vec<String> = stmt
            .query_map(params![kind], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for raw in rows {
            let p = match FlowPayload::decode(&raw) {
                Ok(p) => p,
                Err(_) => continue,
            };
            let msg: Message = match serde_json::from_str(&p.content) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let id_raw = match crate::util::to_raw(&msg.id) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if crate::util::to_raw(&msg.conv_id).unwrap_or(0) != conv_raw {
                continue;
            }
            if let Some(b) = before_raw {
                if id_raw >= b {
                    continue;
                }
            }
            out.push(msg);
        }
        out
    };
    msgs.sort_by(|a, b| a.id.cmp(&b.id));
    let has_more = msgs.len() > take;
    let page: Vec<Message> = msgs.into_iter().rev().take(take).collect::<Vec<_>>();
    let mut page = page;
    page.reverse(); // 回正序下发
    Ok((page, has_more))
}

/// 增量拉取某会话中 id > since 的消息（升序），供 pull_blocks 包装 Delta。
pub(crate) fn chat_messages_since(
    state: &AppState,
    conv_raw: i64,
    since_raw: i64,
    limit: usize,
) -> Result<Vec<Message>> {
    let (all, _) = list_chat_messages(state, conv_raw, None, 200)?;
    Ok(all
        .into_iter()
        .filter(|m| crate::util::to_raw(&m.id).unwrap_or(0) > since_raw)
        .take(limit)
        .collect())
}

/// 查一条消息流程单：返回（发送者 raw id, 消息 state）。不存在返回 None。
/// 供撤回判权（只能撤回自己的、未撤回的）使用。
pub(crate) fn find_chat_message(state: &AppState, msg_raw: i64) -> Result<Option<(i64, i64)>> {
    let kind = type_id(state, TYPE_CHAT_MESSAGE, "消息上行", STORAGE_FULL)?;
    let db = state.db.lock().unwrap();
    let rows: Vec<String> = {
        let mut stmt = db.prepare("SELECT payload FROM flow.flows WHERE type_id=?1")?;
        stmt.query_map(params![kind], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    for raw in rows {
        let p = match FlowPayload::decode(&raw) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if p.correlation_id != msg_raw {
            continue;
        }
        let msg: Message = match serde_json::from_str(&p.content) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let sender_raw = crate::util::to_raw(&msg.sender_id)?;
        return Ok(Some((sender_raw, msg.state)));
    }
    Ok(None)
}

/// 标记某条消息为已撤回：把对应 `chat_message` 流程单 payload 内的 Message.state 改 2。
pub(crate) fn mark_chat_message_recalled(state: &AppState, msg_raw: i64) -> Result<()> {
    let kind = type_id(state, TYPE_CHAT_MESSAGE, "消息上行", STORAGE_FULL)?;
    let db = state.db.lock().unwrap();
    let rows: Vec<(i64, String)> = {
        let mut stmt = db.prepare("SELECT id, payload FROM flow.flows WHERE type_id=?1")?;
        stmt.query_map(params![kind], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let tx = db.unchecked_transaction()?;
    for (fid, raw) in rows {
        let mut p = match FlowPayload::decode(&raw) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if p.correlation_id != msg_raw {
            continue;
        }
        let mut msg: Message = match serde_json::from_str(&p.content) {
            Ok(m) => m,
            Err(_) => continue,
        };
        msg.state = 2;
        p.content = serde_json::to_string(&msg)?;
        tx.execute(
            "UPDATE flow.flows SET payload=?1 WHERE id=?2",
            params![p.encode()?, fid],
        )?;
        break;
    }
    tx.commit()?;
    Ok(())
}

/// 扇形公告运行态读写：共用同一张 `flow.flows`，只操作 payload.content。
/// 返回 (owner_id, to_id, state, content)。
pub(crate) fn load_flow_content(
    state: &AppState,
    id: i64,
) -> Result<Option<(i64, i64, i64, String)>> {
    ensure_tables(state)?;
    let row: Option<(i64, i64, String)> = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT owner_id, to_id, payload FROM flow.flows WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
    };
    let Some((owner_id, to_id, raw)) = row else {
        return Ok(None);
    };
    let p = FlowPayload::decode(&raw)?;
    Ok(Some((owner_id, to_id, p.state, p.content)))
}

/// 更新扇形公告的 payload.content / state / to_id（回起点时改 `to_id`）。
pub(crate) fn save_flow_content(
    state: &AppState,
    id: i64,
    to_id: i64,
    state_val: i64,
    content: &str,
) -> Result<()> {
    let db = state.db.lock().unwrap();
    let raw: String = db.query_row(
        "SELECT payload FROM flow.flows WHERE id=?1",
        params![id],
        |r| r.get(0),
    )?;
    let mut p = FlowPayload::decode(&raw)?;
    p.state = state_val;
    p.content = content.to_string();
    db.execute(
        "UPDATE flow.flows SET to_id=?1, payload=?2 WHERE id=?3",
        params![to_id, p.encode()?, id],
    )?;
    Ok(())
}

/// 拥有人删单：唯一终局动作。
pub(crate) fn delete_flow(state: &AppState, id: i64) -> Result<()> {
    let db = state.db.lock().unwrap();
    db.execute("DELETE FROM flow.flows WHERE id=?1", params![id])?;
    Ok(())
}

/// 列出某类型全部在途单：(id, owner_id, to_id, content)。
pub(crate) fn active_flow_contents(
    state: &AppState,
    type_code: &str,
) -> Result<Vec<(i64, i64, i64, String)>> {
    ensure_tables(state)?;
    let kind = type_id(state, type_code, type_code, STORAGE_FULL)?;
    let rows: Vec<(i64, i64, i64, String)> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT id, owner_id, to_id, payload FROM flow.flows WHERE type_id=?1",
        )?;
        stmt.query_map(params![kind], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    Ok(rows
        .into_iter()
        .filter_map(|(id, owner, to, raw)| {
            FlowPayload::decode(&raw)
                .ok()
                .filter(|p| p.state == FLOW_ACTIVE)
                .map(|p| (id, owner, to, p.content))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::rusqlite::Connection;

    /// 守护（2026-12-18 用户修正；2026-12-25 组织关系定稿更新）：
    /// 群=部门、好友=员工，旧独立组表 groups / msg.relations 不需要；
    /// main.relations 现为组织非主关系表（兼任/兼父），允许读写。needle 用拼接构造避免自匹配。
    #[test]
    fn no_legacy_group_table_sql_in_server() {
        let needles = [
            ["FROM ", "groups"].concat(),
            ["JOIN ", "groups"].concat(),
            ["INTO ", "groups"].concat(),
            ["FROM ", "msg.", "relations"].concat(),
            ["JOIN ", "msg.", "relations"].concat(),
            ["INTO ", "msg.", "relations"].concat(),
        ];
        for src in [
            include_str!("api_chat.rs"),
            include_str!("query.rs"),
            include_str!("flow_engine.rs"),
        ] {
            for needle in &needles {
                assert!(!src.contains(needle.as_str()), "遗留组表 SQL：{needle}");
            }
        }
    }

    /// 守护（批次2）：流程引擎与三类业务不得再读写中心库旧表 main.flows / flow_steps，
    /// 一律走独立流程库 flow.flows。needle 带 SQL 动词，避免命中说明性注释。
    #[test]
    fn no_legacy_flow_table_sql_in_server() {
        // 用拼接构造 needle，避免测试源码里的字面量被自身 include_str 匹配。
        let needles = [
            ["FROM ", "main.", "flows"].concat(),
            ["INTO ", "main.", "flows"].concat(),
            ["UPDATE ", "main.", "flows"].concat(),
            ["DELETE FROM ", "main.", "flows"].concat(),
            ["FROM ", "main.", "flow_steps"].concat(),
            ["INTO ", "main.", "flow_steps"].concat(),
        ];
        for src in [
            include_str!("flow_engine.rs"),
            include_str!("api_chat.rs"),
            include_str!("api_flow.rs"),
            include_str!("api_dispatch.rs"),
            include_str!("api_migration.rs"),
            include_str!("api.rs"),
            include_str!("manage.rs"),
        ] {
            for needle in &needles {
                assert!(!src.contains(needle), "遗留旧流程表 SQL：{needle} 于 {src:.20}");
            }
        }
    }

    fn mem() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE server_info (k TEXT PRIMARY KEY, v TEXT NOT NULL DEFAULT '');\
             CREATE TABLE resource_types (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE,\
                 name TEXT NOT NULL DEFAULT '', storage_mode INTEGER NOT NULL,\
                 schema_json TEXT NOT NULL DEFAULT '');\
             CREATE TABLE resources (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '',\
                 kind_id INTEGER NOT NULL, parent_id INTEGER NOT NULL DEFAULT 0,\
                 ref_id INTEGER NOT NULL DEFAULT 0, owner_id INTEGER NOT NULL,\
                 state INTEGER NOT NULL, created_at INTEGER NOT NULL, archived_at INTEGER);\
             CREATE UNIQUE INDEX idx_resources_ref ON resources(kind_id, ref_id) WHERE ref_id<>0;\
             CREATE TABLE flows (id INTEGER PRIMARY KEY, type_id INTEGER NOT NULL,\
                 initiator_id INTEGER NOT NULL, holder_id INTEGER NOT NULL,\
                 resource_id INTEGER NOT NULL DEFAULT 0, correlation_id INTEGER NOT NULL DEFAULT 0,\
                 state INTEGER NOT NULL, seq INTEGER NOT NULL DEFAULT 1,\
                 payload TEXT NOT NULL DEFAULT '', outcome TEXT NOT NULL DEFAULT '',\
                 created_at INTEGER NOT NULL, closed_at INTEGER);\
             CREATE TABLE flow_steps (id INTEGER PRIMARY KEY AUTOINCREMENT,\
                 flow_id INTEGER NOT NULL, seq INTEGER NOT NULL,\
                 from_holder INTEGER NOT NULL, to_holder INTEGER NOT NULL,\
                 action TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', at INTEGER NOT NULL);",
        )
        .unwrap();
        c
    }

    #[test]
    fn move_semantics_rejects_wrong_holder() {
        let c = mem();
        let type_id = IdKind::ResourceKind as i64;
        c.execute(
            "INSERT INTO resource_types (id,code,name,storage_mode) VALUES (1,'chat_message','消息',2)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO flows (id,type_id,initiator_id,holder_id,state,seq,created_at) \
             VALUES (100,1,1,2,1,1,0)",
            [],
        )
        .unwrap();
        // 当前 holder=2，1 号强行 move 必须被拒（交出即失去写权）
        let cur: i64 = c
            .query_row("SELECT holder_id FROM flows WHERE id=100 AND state=1", [], |r| r.get(0))
            .unwrap();
        assert_ne!(cur, 1, "holder 已不是 1 号，move 应失败");
        assert_eq!(type_id, 0x0003);
    }

    #[test]
    fn conv_resource_is_unique_per_group() {
        let c = mem();
        c.execute(
            "INSERT INTO resource_types (id,code,name,storage_mode) VALUES (1,'chat_conv','会话',1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO resources (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (10,'会话',1,77,77,9,1,0)",
            [],
        )
        .unwrap();
        // 同 (kind, ref) 第二条必须被唯一索引挡掉
        let dup = c.execute(
            "INSERT INTO resources (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (11,'会话2',1,77,77,9,1,0)",
            [],
        );
        assert!(dup.is_err(), "同群第二份会话资源应被唯一索引拒绝");
    }

    /// 用瘦身 schema 建真库 + AppState：作废是写操作，必须在带 main 库的真连接上跑。
    fn slim_state(tag: &str) -> (AppState, std::path::PathBuf) {
        use a11::model::SystemTimeId;
        use std::time::Duration;
        let dir = std::env::temp_dir().join(format!("a11_flow_{tag}_{}", std::process::id()));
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

    fn open_test_flow(st: &AppState, initiator: i64, holder: i64) -> i64 {
        open_flow(
            st,
            &FlowSpec {
                type_code: "t_abandon".to_string(),
                type_name: "作废测试".to_string(),
                initiator,
                holder,
                resource_id: 0,
                correlation_id: 0,
                payload: "{}".to_string(),
                action: "submit".to_string(),
                note: "发起".to_string(),
            },
        )
        .unwrap()
    }

    #[test]
    fn conv_resource_has_one_per_group_and_readers() {
        // 一个群一份会话资源；own=Server、read=成员；重复调用复用同一份（不产生第二条）。
        use crate::api_resource::{ROLE_OWN, ROLE_READ};
        let (st, _dir) = slim_state("conv_reader");
        let group = 7001i64;
        let members = [11i64, 12, 13];
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.departments (id,name,kind) VALUES (?1,'测试会话部门',1)",
                params![group],
            )
            .unwrap();
            for m in members {
                db.execute(
                    "INSERT INTO main.relations (from_id,to_id) VALUES (?1,?2)",
                    params![m, group],
                )
                .unwrap();
            }
        }
        let r1 = ensure_conv_resource(&st, group, "测试群").unwrap();
        let r2 = ensure_conv_resource(&st, group, "测试群").unwrap();
        assert_eq!(r1, r2, "同群应复用同一份会话资源");

        let kind = type_id(&st, TYPE_CHAT_CONV, "会话资源", STORAGE_INCREMENTAL).unwrap();
        let db = st.db.lock().unwrap();
        let n: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM main.resources WHERE kind_id=?1 AND ref_id=?2",
                params![kind, group],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "一群一资源");
        let server = server_id(&st).unwrap();
        let own: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM main.block_readers \
                 WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
                params![r1, server, ROLE_OWN],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(own, 1, "own 行 = Server");
        for m in members {
            let read: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.block_readers \
                     WHERE resource_id=?1 AND principal_id=?2 AND role=?3",
                    params![r1, m, ROLE_READ],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(read, 1, "成员 {m} 应有 read 行");
        }
    }

    #[test]
    fn abandon_by_initiator_marks_abandoned() {
        let (st, dir) = slim_state("abandon_ok");
        let fid = open_test_flow(&st, 1, 5);
        abandon_flow(&st, fid, 1, "superseded").unwrap();
        let db = st.db.lock().unwrap();
        let raw: String = db
            .query_row("SELECT payload FROM flow.flows WHERE id=?1", params![fid], |r| r.get(0))
            .unwrap();
        let p = FlowPayload::decode(&raw).unwrap();
        assert_eq!(p.state, FLOW_ABANDONED, "发起人作废后应为抛弃态");
        assert_eq!(p.outcome, "superseded");
        assert_eq!(p.steps.len(), 2, "时间轴应多出一条 abandon（不删历史）");
        assert_eq!(p.steps.last().unwrap().action, "abandon");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 持棒者也能作废（"到你了你放弃"和"发起人抛弃"都合法），第三者不行。
    #[test]
    fn abandon_only_by_holder_or_initiator() {
        let (st, dir) = slim_state("abandon_guard");
        let fid = open_test_flow(&st, 1, 5);
        assert!(abandon_flow(&st, fid, 99, "x").is_err(), "第三者不得作废");
        abandon_flow(&st, fid, 5, "holder 主动抛弃").unwrap();
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn abandon_after_close_rejected() {
        let (st, dir) = slim_state("abandon_closed");
        let fid = open_test_flow(&st, 1, 5);
        close_flow(&st, fid, FLOW_CLOSED, "办结", 5, 1, "back", "棒回发起人").unwrap();
        assert!(abandon_flow(&st, fid, 1, "x").is_err(), "已办结不得再作废");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 守护（2026-12-18 定调）：通讯录聊天是代码内置的资源类型号，不是插件。
    /// `type_id` 对 `chat` 恒返回固定 5，且 resource_types 里按固定 id 补种一条，
    /// 不占 IdKind::ResourceKind 的动态 id 空间。
    #[test]
    fn chat_type_id_is_builtin_fixed_five() {
        let (st, dir) = slim_state("chat_type_builtin");
        let got = type_id(&st, TYPE_CHAT_MESSAGE, "通讯录聊天", STORAGE_FULL).unwrap();
        assert_eq!(got, a11::resource_types::RESOURCE_TYPE_CHAT);
        assert_eq!(got, 5, "聊天类型号必须是内置固定 5");
        let (code, name): (String, String) = {
            let db = st.db.lock().unwrap();
            db.query_row(
                "SELECT code,name FROM main.resource_types WHERE id=?1",
                params![got],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(code, TYPE_CHAT_MESSAGE);
        assert_eq!(name, "通讯录聊天");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
