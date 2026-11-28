//! 命令分发：把一条 `ClientMsg` 路由到对应业务模块。
//!
//! 每个处理函数返回「应直接响应给调用方的 ServerMsg 列表」；
//! 需要推给他人/广播的事件由处理函数内部通过 `state::send_to` /
//! `state::broadcast_users` 投递，不进本函数的返回值。

use std::sync::Arc;

use anyhow::{anyhow, Result};

use a11::model::{ClientMsg, ServerMsg};

use crate::api_admin;
use crate::api_device;
use crate::api_auth;
use crate::api_chat;
use crate::db::{must_change_pwd, PANGU_USERNAME};
use crate::query::{conversations_snapshot, users_snapshot};
use crate::state::{AppState, Session};
use crate::util::to_raw;

/// 处理单条客户端命令。
pub(crate) fn handle_msg(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    msg: ClientMsg,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    match msg {
        // 账号
        ClientMsg::Register { username, password } => {
            api_auth::register(state, &username, &password)
        }
        ClientMsg::Login { username, password } => {
            api_auth::login(state, token, session, &username, &password, peer_ip)
        }
        ClientMsg::Logout => api_auth::logout(state, token, session),
        ClientMsg::Resume => resume(state, session),
        ClientMsg::ChangePassword { old_password, new_password } => {
            api_auth::change_password(state, session, &old_password, &new_password)
        }

        // 通讯录
        ClientMsg::ListUsers => api_chat::list_users(state),

        // 会话与消息
        ClientMsg::ListConversations => api_chat::list_conversations(state, session),
        ClientMsg::CreateConversation { name, member_ids } => {
            api_chat::create_conversation(state, session, &name, member_ids)
        }
        ClientMsg::SendMessage { conv_id, content } => {
            api_chat::send_message(state, session, &conv_id, &content)
        }
        ClientMsg::ListMessages {
            conv_id,
            before,
            limit,
        } => api_chat::list_messages(state, session, &conv_id, &before, limit),
        ClientMsg::PullBlocks { since, limit } => {
            api_chat::pull_blocks(state, session, &since, limit)
        }

        // 设备线：nvwa 直连握手（免登录，认定状态机）
        ClientMsg::DeviceHello { .. } => api_device::device_hello(state, &msg, peer_ip),

        // 管理
        ClientMsg::SetRole { user_id, role } => {
            api_admin::set_role(state, session, &user_id, &role)
        }
        // 身份证查阅：仅 admin / hr（敏感数据独立资源，查阅写审计）
        ClientMsg::IdCardQuery {} => api_admin::idcard_query(state, session),
        // 单人信息录入（仅 admin）：网页端没有 Excel 导入，一个人一个人新建并检查严密
        ClientMsg::CreateUser { .. } => api_admin::create_user(state, session, &msg),
    }
}

/// 页面刷新后的会话恢复：凭 Cookie 对应的会话判断登录态。
///
/// 已登录 → 重新下发一份与登录时相同的 Ready（用户/会话快照 + 创世引导标志），
/// 前端据此恢复工作台；未登录 → 返回错误，前端静默停留在登录页。
/// 这里不重新绑定会话、不清除失败计数、也不写登录审计，纯读操作。
fn resume(state: &AppState, session: &Arc<Session>) -> Result<Vec<ServerMsg>> {
    let uid = session
        .current_uid()
        .map_err(|_| anyhow!("尚未登录"))?;
    let users = users_snapshot(state)?;
    let me = users
        .iter()
        .find(|u| u.id == uid)
        .cloned()
        .ok_or_else(|| anyhow!("登录用户已不存在，请重新登录"))?;
    let conversations = conversations_snapshot(state, &uid)?;

    // 与 login 保持同一判定：创世账号且库中仍只有 PANGU 一人时进入单人录入引导。
    let needs_enroll = me.username == PANGU_USERNAME && users.len() < 2;
    let must_change = {
        let raw = to_raw(&uid)?;
        let db = state.db.lock().unwrap();
        must_change_pwd(&db, raw)?
    };

    Ok(vec![ServerMsg::Ready {
        me,
        users,
        conversations,
        needs_enroll,
        must_change_password: must_change,
    }])
}
