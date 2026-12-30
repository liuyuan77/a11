//! 通讯录、会话与消息：用户列表、建会话、发消息、历史分页、增量。
//!
//! 权限约定：私聊（2 人）任何登录用户可建；群聊（≥3 人）仅管理员可建；
//! 拉历史 / 发消息必须是会话成员。
//!
//! # 聊天 = 流程单即正文（批次2 · 2026-12-18，取代旧的"会话资源+送达游标"）
//!
//! 服务器无聊天库：`a11_message.db`、`messages`、`msg_cursors` 全部废除。
//! 聊天正文就是 `chat_message` 流程单 payload 里的 content（§三·补二 / §八）：
//! - 发送 = 正文存进 `chat` 流程单（内置资源类型号 5），服务器在 flow 库缓存，
//!   闭环时回程交**发件人默认终端**签收；无默认终端则在入库前阻断、错误回网页；
//! - 历史 / 增量 = 网页端只读 flow 库从流程单还原，不靠送达游标、不能改/不能回"收到"（§七）；
//! - 撤回 = 同一事项的第二次流程循环，回程终点同样设在默认终端，按窗口判定，
//!   把 payload 内消息 state 标 2。
//!
//! 长期留存是A11桌面落地时的客户端本地库（消息=发送者/流程 id/流程 payload），
//! 服务器只在途保留、闭环即清。当前 demo 前端的历史/增量仍从流程单读取以维持可用。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::{params, OptionalExtension};

use a11::model::{
    resource::RESOURCE_ID_SERVER_LLM, Delta, Id, IdKind, LlmChatMessageView, Message,
    ServerConversation as Conversation, ServerMsg, SystemTimeId,
};

use crate::flow_engine::{
    self, FlowSpec, FLOW_CLOSED, FLOW_REJECTED, TYPE_CHAT_MESSAGE, TYPE_CHAT_RECALL,
};
use crate::query::{conversations_snapshot, create_conv, users_snapshot};
use crate::state::{send_to, AppState, Session};
use crate::util::{datetime_of_id, now, to_raw, to_wire};

/// 消息 id 的低 48 位是「自 2000-03-01 起的毫秒」，与 `datetime_i64()` 同基准，
/// 撤回窗口可直接相减。这里写死掩码，避免为取一个常量而多引一层模块。
const TIME_MASK_48: i64 = (1i64 << 48) - 1;

/// 消息状态：0 正常 / 2 已撤回（作废）。与 `Message.state` 同口径。
const MSG_OK: i64 = 0;
const MSG_RECALLED: i64 = 2;

/// 校验聊天所依赖的组织表结构就绪（**只校验、不建表**）。
///
/// 会话库 a11_message.db 已于 2026-12-18 废除：正文随流程单在途流转、闭环即清；
/// 群=部门、好友=员工，principal 直接走中心库 departments/department_members/users，
/// 不设独立组表。A11服务不再 ALTER/CREATE，缺结构直接报错要求重建库。
pub(crate) fn ensure_chat_tables(state: &AppState) -> Result<()> {
    let mut ready = state.chat_ready.lock().unwrap();
    if *ready {
        return Ok(());
    }
    let db = state.db.lock().unwrap();
    for table in ["departments", "relations"] {
        let n: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name=?1",
            params![table],
            |r| r.get(0),
        )?;
        if n == 0 {
            return Err(anyhow!("中心库缺少组织表 main.{table}；请用盘古工具重建库"));
        }
    }
    let view: i64 = db.query_row(
        "SELECT COUNT(*) FROM main.sqlite_master WHERE type='view' AND name='department_members'",
        [],
        |r| r.get(0),
    )?;
    if view == 0 {
        return Err(anyhow!("中心库缺少组织视图 main.department_members；请用盘古工具重建库"));
    }
    *ready = true;
    Ok(())
}

/// 会话显示名（群=部门，取 departments.name；私聊部门名为空，前端按成员名拼）。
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

/// 全量用户列表（前端通讯录）。
pub(crate) fn list_users(state: &AppState) -> Result<Vec<ServerMsg>> {
    Ok(vec![ServerMsg::Users {
        users: users_snapshot(state)?,
    }])
}

/// 当前用户参与的会话列表。
pub(crate) fn list_conversations(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let uid = session.current_uid()?;
    Ok(vec![ServerMsg::Conversations {
        conversations: conversations_snapshot(state, &uid)?,
    }])
}

/// 建会话：2 人为私聊（同对用户间复用已有会话），≥3 人为群聊（仅管理员）。
pub(crate) fn create_conversation(
    state: &AppState,
    session: &Arc<Session>,
    name: &str,
    member_ids: Vec<String>,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let mut others: Vec<String> = member_ids;
    others.sort();
    others.dedup();
    others.retain(|m| m != &me);
    if others.is_empty() {
        return Err(anyhow!("请选择成员"));
    }
    let mut others_raw: Vec<i64> = others
        .iter()
        .map(|m| to_raw(m))
        .collect::<Result<Vec<_>>>()?;
    others_raw.sort_unstable();
    others_raw.dedup();

    let mut members_raw = others_raw.clone();
    members_raw.push(me_raw);
    members_raw.sort_unstable();

    {
        let db = state.db.lock().unwrap();
        for m in &members_raw {
            let exists: Option<i64> = db
                .query_row("SELECT 1 FROM users WHERE id=?1", params![m], |r| r.get(0))
                .optional()?;
            if exists.is_none() {
                return Err(anyhow!("成员不存在"));
            }
        }
    }

    let conv = if members_raw.len() == 2 {
        let existing: Option<(i64, String)> = {
            let db = state.db.lock().unwrap();
            let other = others_raw[0];
            db.query_row(
                "SELECT d.id, d.name FROM departments d
                 WHERE d.kind=1
                   AND (SELECT COUNT(*) FROM department_members m WHERE m.dept_id=d.id)=2
                   AND EXISTS (SELECT 1 FROM department_members m WHERE m.dept_id=d.id AND m.user_id=?1)
                   AND EXISTS (SELECT 1 FROM department_members m WHERE m.dept_id=d.id AND m.user_id=?2)
                 LIMIT 1",
                params![me_raw, other],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        };
        if let Some((id_raw, cname)) = existing {
            Conversation {
                id: to_wire(id_raw),
                name: cname,
                members: members_raw.iter().map(|&m| to_wire(m)).collect(),
                created_at: datetime_of_id(id_raw),
            }
        } else {
            create_conv(state, "", &members_raw)?
        }
    } else {
        create_conv(state, name, &members_raw)?
    };

    for m in &conv.members {
        send_to(
            state,
            m,
            ServerMsg::ConversationCreated {
                conversation: conv.clone(),
            },
        );
    }
    // 发起者必须在同步响应里也拿到这份流程单：前端 invoke() 只分发 /api/cmd 的
    // responses，广播事件走另一条 /api/events 轮询线，时序上可能慢一拍甚至漏掉，
    // 导致 conversation_created 迟迟不到 → S.active 空 → 发送按钮一直灰。
    // 这里直接回传，dispatchResponses 当场 handleEvent → openConv；app.js 的
    // conversation_created 处理幂等（判重 + 重复 openConv 无害）， broadcasts 重复安全。
    Ok(vec![ServerMsg::ConversationCreated {
        conversation: conv,
    }])
}

/// 标准会话成员判定：通讯录会话即组织表部门，成员即 `department_members`。
fn is_conv_member(state: &AppState, conv_raw: i64, me_raw: i64) -> Result<bool> {
    let in_db: Option<i64> = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT 1 FROM department_members WHERE dept_id=?1 AND user_id=?2",
            params![conv_raw, me_raw],
            |r| r.get(0),
        )
        .optional()?
    };
    Ok(in_db.is_some())
}

/// 把一条服务器大模型问答存成 `chat` 流程单：复用真人聊天的同一张表与
/// `Message` payload，resource_id 直接用锚点 5，不另建会话资源、不建记忆库。
fn store_server_llm_chat_flow(state: &AppState, msg: &Message) -> Result<i64> {
    flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_CHAT_MESSAGE.to_string(),
            type_name: "消息上行".to_string(),
            initiator: to_raw(&msg.sender_id)?,
            holder: flow_engine::server_id(state)?,
            resource_id: RESOURCE_ID_SERVER_LLM.as_i64(),
            correlation_id: to_raw(&msg.id)?,
            payload: serde_json::to_string(msg)?,
            action: "send".to_string(),
            note: "服务器大模型问答".to_string(),
        },
    )
}

/// 还原「该发问人 + 锚点 5」的成对问答（人↔终端）：只收「本人提问 + 紧随的服务端答复」，
/// 中间夹入他人消息即断配，多人共用同一服务端模型时不串历史、不串上下文。
fn server_llm_thread(
    state: &AppState,
    me_raw: i64,
    server_raw: i64,
) -> Result<Vec<(String, String, String)>> {
    let (all, _) = flow_engine::list_chat_messages(state, RESOURCE_ID_SERVER_LLM.as_i64(), None, 200)?;
    let mut out = Vec::new();
    let mut awaiting_reply = false;
    for m in all {
        let sender = to_raw(&m.sender_id)?;
        let text = m.content.trim();
        if text.is_empty() {
            continue;
        }
        if sender == me_raw {
            awaiting_reply = true;
            out.push(("user".to_string(), text.to_string(), m.created_at));
        } else if sender == server_raw {
            if awaiting_reply {
                awaiting_reply = false;
                out.push(("assistant".to_string(), text.to_string(), m.created_at));
            }
        } else {
            awaiting_reply = false;
        }
    }
    Ok(out)
}

/// 推理上下文：有界历史（最多 6 条 / 1600 字符），不含本条提问；
/// 有知识库命中时收紧（4 条 / 600 字），给 4096 窗口留出资料与输出空间。
fn server_llm_history(
    state: &AppState,
    me_raw: i64,
    server_raw: i64,
    compact: bool,
) -> Result<Vec<serde_json::Value>> {
    let max_msgs = if compact { 4 } else { 6 };
    let max_chars = if compact { 600 } else { 1600 };
    let thread = server_llm_thread(state, me_raw, server_raw)?;
    let mut picked: Vec<(String, String)> = Vec::new();
    let mut chars = 0usize;
    for (role, content, _) in thread.into_iter().rev() {
        let len = content.chars().count();
        if !picked.is_empty() && (picked.len() >= max_msgs || chars + len > max_chars) {
            break;
        }
        chars += len;
        picked.push((role, content));
    }
    picked.reverse();
    Ok(picked
        .into_iter()
        .map(|(role, content)| serde_json::json!({"role": role, "content": content}))
        .collect())
}

/// 「大模型」界面（人↔终端）历史：当前人与服务端大模型的成对问答视图。
pub(crate) fn server_llm_history_cmd(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let me_raw = to_raw(&session.current_uid()?)?;
    let server = flow_engine::server_id(state)?;
    let messages = server_llm_thread(state, me_raw, server)?
        .into_iter()
        .enumerate()
        .map(|(i, (role, content, created_at))| LlmChatMessageView {
            seq: (i + 1) as i64,
            role,
            content,
            time_text: created_at,
        })
        .collect();
    Ok(vec![ServerMsg::ServerLlmMessages { messages }])
}

/// 服务器定制大模型问答：复用 chat_message 流程单承载提问与答复，
/// 两条单均「上行即闭环、回程交发件人默认终端签收」；仅通过
/// ServerLlmChat 专用命令在「大模型」界面呈现，不进通讯录人对人消息事件。
pub(crate) fn server_llm_message(
    state: &AppState,
    session: &Arc<Session>,
    content: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    if !crate::llm::enabled() {
        return Err(anyhow!("服务端大模型未启用（a11_server_llm.json enabled=false）"));
    }
    ensure_chat_tables(state)?;
    let terminal = {
        let db = state.db.lock().unwrap();
        crate::api_sync::owner_primary_terminal(&db, me_raw)?
    }
    .ok_or_else(|| anyhow!("你没有默认终端，无法与服务器大模型对话（回程需交默认终端签收）"))?;

    let server = flow_engine::server_id(state)?;
    let conv_wire = a11::util::to_wire(RESOURCE_ID_SERVER_LLM.as_i64());
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    let sender_name: String = {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT name FROM users WHERE id=?1",
            params![me_raw],
            |r| r.get(0),
        )?
    };
    let model_name = crate::llm::display_name();

    // 服务器侧知识库分流：/kb 指令管理文档；普通提问先检索 Top-K 再推理。
    // 知识库异常只降级为普通问答，不影响既有大模型通道。
    let kb_cfg = crate::kb::KbConfig::load(&dir);
    let reply = if content.trim_start().starts_with("/kb") {
        match crate::kb::handle_command(content, &me, &kb_cfg, &dir) {
            Ok(r) => r,
            Err(e) => format!("知识库操作失败：{e}"),
        }
    } else {
        let (hits, ctx) = crate::kb::retrieve(content, &kb_cfg, &dir).unwrap_or_else(|e| {
            eprintln!("[a11-server] 知识库检索降级：{e}");
            (Vec::new(), String::new())
        });
        let mut msgs = server_llm_history(state, me_raw, server, !hits.is_empty())?;
        if !ctx.is_empty() {
            msgs.insert(0, serde_json::json!({"role": "system", "content": ctx}));
        }
        msgs.push(serde_json::json!({"role": "user", "content": content}));
        let mut ans = crate::llm::chat(msgs).map_err(|e| anyhow!(e))?;
        if !hits.is_empty() {
            let mut seen: Vec<String> = Vec::new();
            for h in &hits {
                if !seen.contains(&h.title) { seen.push(h.title.clone()); }
            }
            let sources = seen.iter().map(|t| format!("《{t}》")).collect::<Vec<_>>().join("、");
            ans.push_str(&format!("\n\n来源：{sources}"));
        }
        ans
    };

    let ask_id = state.new_id(IdKind::Resource);
    let ask = Message {
        id: ask_id.clone(),
        conv_id: conv_wire.clone(),
        sender_id: me.clone(),
        sender_name,
        content: content.to_string(),
        created_at: now(),
        state: MSG_OK,
        notice: None,
    };
    let ask_flow = store_server_llm_chat_flow(state, &ask)?;
    flow_engine::close_flow(
        state,
        ask_flow,
        FLOW_CLOSED,
        "sent",
        server,
        terminal,
        "ack",
        "回程交发件人默认终端签收",
    )?;

    let ans_id = state.new_id(IdKind::Resource);
    let ans = Message {
        id: ans_id.clone(),
        conv_id: conv_wire,
        sender_id: to_wire(server),
        sender_name: model_name,
        content: reply,
        created_at: now(),
        state: MSG_OK,
        notice: None,
    };
    let ans_flow = store_server_llm_chat_flow(state, &ans)?;
    flow_engine::close_flow(
        state,
        ans_flow,
        FLOW_CLOSED,
        "sent",
        server,
        terminal,
        "ack",
        "回程交发件人默认终端签收",
    )?;

    state.audit(
        "server_llm_chat",
        &me,
        &format!(
            "ask={ask_id} answer={ans_id} flow={} answer_flow={}",
            to_wire(ask_flow),
            to_wire(ans_flow)
        ),
    );
    Ok(vec![ServerMsg::ServerLlmMessages {
        messages: vec![
            LlmChatMessageView {
                seq: ask_flow,
                role: "user".to_string(),
                content: ask.content,
                time_text: ask.created_at,
            },
            LlmChatMessageView {
                seq: ans_flow,
                role: "assistant".to_string(),
                content: ans.content,
                time_text: ans.created_at,
            },
        ],
    }])
}

/// 服务器一收到即闭环，这一刻就是"安全发出"，与对方读没读无关。
/// 随后走下行：消息写进**会话资源**的增量（owner = `Server:id`），
/// 成员按读权限拉取——服务器是会话资源的 owner，写权免设备比对。
pub(crate) fn send_message(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    content: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    let content = content.trim().to_string();
    if content.is_empty() {
        return Err(anyhow!("消息不能为空"));
    }
    ensure_chat_tables(state)?;
    let (members_raw, sender_name) = {
        let db = state.db.lock().unwrap();
        let in_conv: Option<i64> = db
            .query_row(
                "SELECT 1 FROM department_members WHERE dept_id=?1 AND user_id=?2",
                params![conv_raw, me_raw],
                |r| r.get(0),
            )
            .optional()?;
        if in_conv.is_none() {
            return Err(anyhow!("你不是该会话成员"));
        }
        let mut stmt = db.prepare("SELECT user_id FROM department_members WHERE dept_id=?1")?;
        let members = stmt
            .query_map(params![conv_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let sender_name: String = db.query_row(
            "SELECT name FROM users WHERE id=?1",
            params![me_raw],
            |r| r.get(0),
        )?;
        (members, sender_name)
    };

    // 默认终端 = 本条消息流程的回程终点。无默认终端时在流程库接收**之前**阻断，
    // 错误由调用方统一回原网页（2026-12-18 定调）：网页无设备、不能 ack，
    // 回程必须有 BindDevice 的默认终端承接，否则不让这条单进 flow 库。
    let terminal = {
        let db = state.db.lock().unwrap();
        crate::api_sync::owner_primary_terminal(&db, me_raw)?
    };
    let terminal = terminal
        .ok_or_else(|| anyhow!("你没有默认终端，无法发送消息（回程需交默认终端签收）"))?;

    let id = state.new_id(IdKind::Resource);
    let msg = Message {
        id: id.clone(),
        conv_id: conv_id.to_string(),
        sender_id: me.clone(),
        sender_name,
        content,
        created_at: now(),
        state: MSG_OK,
        notice: None,
    };

    // 上行即闭环：聊天正文存进 `chat` 流程单 payload（服务器不留独立正文表）。
    // 服务器先在 flow 库缓存这张单，闭环时回程交**发件人的默认终端**签收，
    // 与对方读没读无关（终端签收后再由客户端本地库承载长期留存）。
    let flow_id = flow_engine::store_chat_message(state, &msg)?;
    let server = flow_engine::server_id(state)?;
    flow_engine::close_flow(
        state,
        flow_id,
        FLOW_CLOSED,
        "sent",
        server,
        terminal,
        "ack",
        "回程交发件人默认终端签收",
    )?;

    // 实时推送：只对**在线**会话推一次，离线者由客户端本地库/后续增量承载。
    // 服务器无送达游标（§七），这里只做在线即时投送，不记任何送达事实。
    for &m in &members_raw {
        let mid = to_wire(m);
        let token_of = {
            let online = state.online.lock().unwrap();
            online.get(&mid).cloned()
        };
        if let Some(t) = token_of {
            let target = {
                let sessions = state.sessions.lock().unwrap();
                sessions.get(&t).cloned()
            };
            if let Some(s) = target {
                s.push(ServerMsg::Message { message: msg.clone() });
            }
        }
    }
    state.audit(
        "chat_upstream_closed",
        &me,
        &format!("message={id} flow={} conv={conv_id}", to_wire(flow_id)),
    );
    Ok(vec![ServerMsg::MessageAck {
        message_id: id,
        flow_id: to_wire(flow_id),
    }])
}

/// 撤回消息 = **同一张流程单上追加回程**（批次2 定调，§三·补二 / §八）。
///
/// 服务器不再持有送达游标（`msg_cursors` 已随聊天库废除）——"已送达哪些设备"
/// 本就不是服务器该留的事实（§七）。撤回只按时间窗口判定：
/// - 认可 `recalled`：窗口内 → 在同一张单 payload 把消息 state 标 2（语义撤回）；
/// - 全盘否定 `rejected`：超过撤回窗口 → 拒绝，正文不改。
///
/// 撤回动作本身仍开一条 `chat_recall` 流程单记录回程（发起人 → 服务器 → 回起点），
/// 保持"所有流程都有回程"的一致语义。
pub(crate) fn recall_message(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    message_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    let msg_raw = to_raw(message_id)?;
    ensure_chat_tables(state)?;

    let (sender_raw, msg_state) =
        flow_engine::find_chat_message(state, msg_raw)?.ok_or_else(|| anyhow!("消息不存在"))?;
    if sender_raw != me_raw {
        return Err(anyhow!("只能撤回自己发的消息"));
    }
    if msg_state == MSG_RECALLED {
        return Err(anyhow!("消息已撤回"));
    }

    // 撤回是同一事项的**第二次流程循环**：首个处理方仍为服务器判窗口，回程终点
    // 同样设在发件人的默认终端（与上行一致，网页不签收）。无默认终端则阻断。
    let terminal = {
        let db = state.db.lock().unwrap();
        crate::api_sync::owner_primary_terminal(&db, me_raw)?
    };
    let terminal = terminal
        .ok_or_else(|| anyhow!("你没有默认终端，无法撤回消息（回程需交默认终端签收）"))?;

    let server = flow_engine::server_id(state)?;
    let conv_res =
        flow_engine::ensure_conv_resource(state, conv_raw, &conv_name_of(state, conv_raw)?)?;
    // 第二轮：拥有人开单，首个处理方为服务器。
    let flow_id = flow_engine::open_flow(
        state,
        &FlowSpec {
            type_code: TYPE_CHAT_RECALL.to_string(),
            type_name: "消息撤回".to_string(),
            initiator: me_raw,
            holder: server,
            resource_id: conv_res,
            correlation_id: msg_raw,
            payload: format!("{{\"conv\":\"{conv_id}\",\"message\":\"{message_id}\"}}"),
            action: "recall".to_string(),
            note: "发起撤回".to_string(),
        },
    )?;

    // 服务器作为当前处理方判定：只按时间窗口（服务器不留送达事实，§七）。
    let elapsed_ms = a11::util::datetime_i64() - (msg_raw & TIME_MASK_48);
    let detail;
    let (verdict, outcome, flow_state) = if elapsed_ms > flow_engine::RECALL_WINDOW_SECS * 1000 {
        detail = format!(
            "超过撤回窗口（{} 秒），不可撤回",
            flow_engine::RECALL_WINDOW_SECS
        );
        ("rejected", "全盘否定：超时窗口已过", FLOW_REJECTED)
    } else {
        detail = "窗口内，语义撤回".to_string();
        ("recalled", "认可：同一张单追加撤回回程", FLOW_CLOSED)
    };

    let action = if verdict == "rejected" { "reject" } else { "back" };
    // 回程终点 = 默认终端（第二次循环按默认终端设定实施），不再是发起人本人。
    flow_engine::close_flow(
        state, flow_id, flow_state, outcome, server, terminal, action, &detail,
    )?;
    if verdict == "recalled" {
        // 回程写回同一张单的 payload：把上行 chat_message 单里的消息 state 标 2。
        flow_engine::mark_chat_message_recalled(state, msg_raw)?;
    }

    // 广播给其他在线成员（自己拿命令回执，避免同一事件到达两次）。
    let members: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare("SELECT user_id FROM department_members WHERE dept_id=?1")?;
        stmt.query_map(params![conv_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let notice = ServerMsg::MessageRecalled {
        conv_id: conv_id.to_string(),
        message_id: message_id.to_string(),
        state: verdict.to_string(),
        detail: detail.clone(),
    };
    for m in &members {
        if *m == me_raw {
            continue;
        }
        send_to(state, &to_wire(*m), notice.clone());
    }
    state.audit(
        "chat_recall",
        &me,
        &format!("message={message_id} verdict={verdict} flow={}", to_wire(flow_id)),
    );
    Ok(vec![notice])
}

/// 历史消息分页：按 id 倒序取 `limit` 条，多取一条判断 has_more，回正序下发。
pub(crate) fn list_messages(
    state: &AppState,
    session: &Arc<Session>,
    conv_id: &str,
    before: &str,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let conv_raw = to_raw(conv_id)?;
    // 必须是通讯录会话成员才能拉历史（大模型对话走 ServerLlmHistory）
    if !is_conv_member(state, conv_raw, me_raw)? {
        return Err(anyhow!("你不是该会话成员"));
    }
    let before_raw: Option<i64> = if before.is_empty() {
        None
    } else {
        Some(to_raw(before)?)
    };
    // 历史从 chat_message 流程单还原（服务器不留独立正文表）；已回 id 升序。
    let (rows, has_more) =
        flow_engine::list_chat_messages(state, conv_raw, before_raw, limit)?;
    Ok(vec![ServerMsg::Messages {
        conv_id: conv_id.to_string(),
        messages: rows,
        has_more,
    }])
}

/// 增量：**一个群（含 2 人私聊）一份会话资源**，下行按会话资源分增量。
///
/// 每条增量自带包级 `resource_id` = 该群的会话资源 id（`ensure_conv_resource` 登记），
/// 服务器据此分发、终端据此验身份；客户端 `cursors` 按该 id 记 `next_id` 作为
/// **客户端本地留存进度**（非服务器送达真相，§七）。消息正文从流程单还原，
/// 服务器不推进任何送达游标。
pub(crate) fn pull_blocks(
    state: &AppState,
    session: &Arc<Session>,
    cursors: &std::collections::HashMap<String, String>,
    limit: usize,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let per = limit.clamp(1, 200);

    // 当前用户可见的会话（会话部门 kind=1，成员走 department_members 视图；会话资源走 kind_id/ref_id）。
    let conversations: Vec<i64> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT d.id FROM departments d \
             JOIN department_members m ON m.dept_id=d.id \
             WHERE m.user_id=?1 AND d.kind=1",
        )?;
        stmt.query_map(params![me_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    let mut blocks: Vec<Delta> = Vec::new();
    let mut has_more = false;
    for conv_raw in conversations {
        // 会话资源尚未登记（该群还没发过消息）则跳过——没有内容可同步。
        let conv_res = match flow_engine::find_conv_resource(state, conv_raw)? {
            Some(id) => id,
            None => continue,
        };
        let res_wire = a11::model::block_id_to_wire(conv_res);
        let since_raw: i64 = cursors
            .get(&res_wire)
            .map(|s| to_raw(s))
            .transpose()?
            .unwrap_or(0);

        // 从流程单还原增量消息（服务器不留送达游标）。
        let collected: Vec<Message> =
            flow_engine::chat_messages_since(state, conv_raw, since_raw, per + 1)?;
        if collected.is_empty() {
            continue;
        }
        if collected.len() > per {
            has_more = true;
        }
        let page = &collected[..collected.len().min(per)];

        let start = SystemTimeId::new(since_raw).to_id(IdKind::Delta);
        let end = SystemTimeId::new(to_raw(&page.last().unwrap().id)?).to_id(IdKind::Delta);
        // payload 直接是消息 JSON 数组（不套 RawChange、不展开 changes）。
        // 发方与收方按此约定：收方 JSON.parse(payload) 即得 Vec<Message>。
        let owner = Id::from_raw(conv_res);
        let cs = Delta::from_value(owner, start, end, page)
            .map_err(|e| anyhow!("聊天负载编码失败：{e}"))?;
        blocks.push(cs);
    }
    Ok(vec![ServerMsg::Deltas { deltas: blocks, has_more }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::model::SystemTimeId;
    use std::time::Duration;

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_chat_{tag}_{}", std::process::id()));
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
            "INSERT INTO main.users (id,password,name) VALUES (?1,'x',?2)",
            params![id, name],
        )
        .unwrap();
    }

    fn session(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-chat", &s, uid.to_string());
        s
    }

    /// 建一个 2 人会话（部门=conv），加两名成员。
    fn setup_conv(state: &AppState, conv: i64, users: &[i64]) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.departments (id,name,kind) VALUES (?1,'测试会话',1)",
            params![conv],
        )
        .unwrap();
        for &u in users {
            db.execute(
                "INSERT INTO main.relations (from_id,to_id) VALUES (?1,?2)",
                params![u, conv],
            )
            .unwrap();
        }
    }

    fn add_terminal(state: &AppState, id: i64, owner: i64) {
        let guid = a11::util::guid_text_to_blob("00112233445566778899aabbccddeeff");
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminals (id,machine_guid,owner,state) VALUES (?1,?2,?3,0)",
            params![id, guid, owner],
        )
        .unwrap();
    }

    /// 查某条流程单闭环后的 to_id（回程终点）。
    fn flow_to_id(state: &AppState, flow_id: i64) -> i64 {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT to_id FROM flow.flow_targets WHERE id=?1 ORDER BY to_id LIMIT 1",
            params![flow_id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// 守护（2026-12-19）：create_conversation 必须在同步响应里回传 ConversationCreated，
    /// 否则前端 invoke() 只分发 /api/cmd responses，广播事件走另一条轮询线可能慢一拍，
    /// 导致 S.active 迟迟为空、发送按钮一直灰。
    #[test]
    fn create_conversation_returns_created_in_sync_response() {
        let (st, dir) = test_state("conv_sync");
        add_user(&st, 100, "甲");
        add_user(&st, 101, "乙");
        let s = session(&st, "100");
        let out = create_conversation(&st, &s, "", vec![to_wire(101)]).unwrap();
        let hit = out.iter().any(|m| matches!(m, ServerMsg::ConversationCreated { .. }));
        assert!(hit, "同步响应必须含 ConversationCreated：{out:?}");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 守护（2026-12-30 定调）：通讯录会话只承载人对人，服务号不再注入会话列表；
    /// 大模型对话（人↔终端）只走 ServerLlmChat / ServerLlmHistory 专用命令。
    #[test]
    fn service_llm_conv_not_in_contacts() {
        let (st, dir) = test_state("service_llm_no_contacts");
        add_user(&st, 100, "甲");
        setup_conv(&st, 200, &[100]);
        let me = to_wire(100);
        let svc = to_wire(RESOURCE_ID_SERVER_LLM.as_i64());
        let s = session(&st, "100");
        let convs = conversations_snapshot(&st, &me).unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].id, to_wire(200));
        assert!(!convs.iter().any(|c| c.id == svc), "通讯录不得含服务号会话");
        assert!(
            list_messages(&st, &s, &svc, "", 30).is_err(),
            "服务号不得走通讯录历史通道"
        );
        assert!(list_messages(&st, &s, &to_wire(200), "", 30).is_ok());
        assert!(matches!(
            server_llm_history_cmd(&st, &s).unwrap()[0],
            ServerMsg::ServerLlmMessages { .. }
        ));
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 守护（2026-12-18 定调）：无默认终端时发送必须在流程库接收前阻断，错误回原网页。
    #[test]
    fn send_blocked_without_default_terminal() {
        let (st, dir) = test_state("send_no_terminal");
        add_user(&st, 100, "甲");
        setup_conv(&st, 200, &[100]);
        let s = session(&st, "100");
        let conv = to_wire(200);
        let err = send_message(&st, &s, &conv, "你好").unwrap_err();
        assert!(err.to_string().contains("默认终端"), "错误应提示默认终端：{err}");
        // 库里不得留下任何 chat 流程单（接收前阻断）
        let n: i64 = {
            let db = st.db.lock().unwrap();
            db.query_row(
                "SELECT COUNT(*) FROM flow.flows f JOIN main.resource_types t \
                 ON t.id=f.type_id WHERE t.code='chat'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(n, 0, "无默认终端时不得写入任何 chat 流程单");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 守护：有默认终端时可发送，闭环回程终点=默认终端（不是服务器自己）。
    #[test]
    fn send_return_path_ends_at_default_terminal() {
        let (st, dir) = test_state("send_with_terminal");
        add_user(&st, 100, "甲");
        setup_conv(&st, 200, &[100]);
        add_terminal(&st, 5001, 100);
        let s = session(&st, "100");
        let conv = to_wire(200);
        let out = send_message(&st, &s, &conv, "你好").unwrap();
        let fid = out.iter().find_map(|m| match m {
            ServerMsg::MessageAck { flow_id, .. } => to_raw(flow_id).ok(),
            _ => None,
        })
        .expect("应返回 MessageAck");
        assert_eq!(flow_to_id(&st, fid), 5001, "回程终点必须是发件人默认终端");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 守护：撤回是第二次流程循环，回程终点同样设在默认终端。
    #[test]
    fn recall_return_path_ends_at_default_terminal() {
        let (st, dir) = test_state("recall_terminal");
        add_user(&st, 100, "甲");
        setup_conv(&st, 200, &[100]);
        add_terminal(&st, 5001, 100);
        let s = session(&st, "100");
        let conv = to_wire(200);
        let out = send_message(&st, &s, &conv, "你好").unwrap();
        let mid = out.iter().find_map(|m| match m {
            ServerMsg::MessageAck { message_id, .. } => Some(message_id.clone()),
            _ => None,
        })
        .expect("应返回 MessageAck");
        recall_message(&st, &s, &conv, &mid).unwrap();
        // 撤回单是 chat_recall 类型的最后一条；其 to_id 应为默认终端。
        let db = st.db.lock().unwrap();
        let (rid, to_id): (i64, i64) = db
            .query_row(
                "SELECT f.id,ft.to_id FROM flow.flows f \
                 JOIN main.resource_types t ON t.id=f.type_id \
                 JOIN flow.flow_targets ft ON ft.owner_id=f.owner_id AND ft.id=f.id \
                 WHERE t.code='chat_recall' ORDER BY f.id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        drop(db);
        assert!(rid > 0);
        assert_eq!(to_id, 5001, "撤回回程终点必须是默认终端");
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_conv_uses_kind_one_and_relations_keep_primary_dept() {
        let (st, _dir) = test_state("conv_kind");
        let uid = 5001i64;
        let org = (IdKind::Department as i64) << 48 | 9101;
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.departments (id,name,parent_id,kind) VALUES (?1,'研发部',?2,0)",
                params![org, a11::model::DEPARTMENT_ROOT_ID],
            )
            .unwrap();
            db.execute(
                "INSERT INTO main.users (id,password,name,primary_dept) VALUES (?1,'x','测试用户',?2)",
                params![uid, org],
            )
            .unwrap();
        }
        let c = create_conv(&st, "项目群", &[uid]).unwrap();
        let cid = a11::util::to_raw(&c.id).unwrap();
        let (kind, primary): (i64, i64) = {
            let db = st.db.lock().unwrap();
            let kind: i64 = db
                .query_row("SELECT kind FROM main.departments WHERE id=?1", params![cid], |r| r.get(0))
                .unwrap();
            let primary: i64 = db
                .query_row("SELECT primary_dept FROM main.users WHERE id=?1", params![uid], |r| r.get(0))
                .unwrap();
            let rel: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM main.relations WHERE from_id=?1 AND to_id=?2",
                    params![uid, cid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(rel, 1, "会话成员应写 relations");
            (kind, primary)
        };
        assert_eq!(kind, 1, "会话部门 kind=1");
        assert_eq!(primary, org, "建会话不得覆写用户主部门");
        let convs = conversations_snapshot(&st, &to_wire(uid)).unwrap();
        // 会话快照 = 1 个 kind=1 会话，不含组织部门，也不含大模型服务号
        assert_eq!(convs.len(), 1, "会话快照只含 kind=1 会话");
        assert_eq!(convs[0].id, c.id);
    }
}
