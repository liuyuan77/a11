//! 命令分发：把一条 `ClientMsg` 路由到对应业务模块。
//!
//! 每个处理函数返回「应直接响应给调用方的 ServerMsg 列表」；
//! 需要推给他人/广播的事件由处理函数内部通过 `state::send_to` /
//! `state::broadcast_users` 投递，不进本函数的返回值。

use std::sync::Arc;

use anyhow::Result;

use a11::model::{ClientMsg, ServerMsg};

use crate::api_admin;
use crate::api_device;
use crate::api_auth;
use crate::api_chat;
use crate::state::{AppState, Session};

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
        // 花名册导入已剥离到 pangu 本地初始化工具（宁少勿错的校验在那边做）
        ClientMsg::ImportUsers { .. } => {
            Err(anyhow::anyhow!("用户导入入口已关闭，请使用 pangu 初始化工具建库导入"))
        }
    }
}
