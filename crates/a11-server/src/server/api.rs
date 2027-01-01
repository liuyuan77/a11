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
use crate::api_session;
use crate::api_dispatch;
use crate::api_notice;
use crate::api_terminal;
use crate::api_auth;
use crate::api_chat;
use crate::api_flow;
use crate::api_migration;
use crate::api_sync;
use crate::api_resource;
use crate::api_md;
use crate::query::{conversations_snapshot, departments_snapshot, users_snapshot};
use crate::state::{AppState, DeviceRole, Session};

/// 处理单条客户端命令。
pub(crate) fn handle_msg(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    msg: ClientMsg,
    peer_ip: &str,
) -> Result<Vec<ServerMsg>> {
    // 只读会话的写闸门（用户 2026-12-07 定调：被授权使用只给读，写权唯一属设备拥有人）。
    // 两个例外：① 设备未确认时必须能提交确认，否则永远无法入库（死锁）；
    // ② 被授权人必须能把自己从授权名单里退出。
    if needs_write(&msg) {
        let pending_submit = matches!(&msg, ClientMsg::SubmitFlow { .. })
            && session
                .current_device()
                .map(|d| d.role == DeviceRole::Pending)
                .unwrap_or(false);
        let self_revoke = matches!(&msg, ClientMsg::RevokeDeviceUser { .. });
        // 设备未确认也要能收自己的内容（否则「等内容出现」永远卡住）；
        // 被授权人（granted）不行——那不是他的机器，收到内容等于越权落地。
        let pending_ack = matches!(&msg, ClientMsg::AckDispatch { .. })
            && session
                .current_device()
                .map(|d| d.role == DeviceRole::Owner || d.role == DeviceRole::Pending)
                .unwrap_or(true);
        if !pending_submit && !self_revoke && !pending_ack {
            session.require_writable()?;
        }
    }
    match msg {
        // 账号
        ClientMsg::Login {
            id,
            password,
            machine_guid,
        } => api_auth::login(state, token, session, &id, &password, &machine_guid, peer_ip),
        ClientMsg::Logout => api_auth::logout(state, token, session),
        ClientMsg::AcceptTakeover { request_id } => {
            api_session::decide(state, token, session, &request_id, true)
        }
        ClientMsg::RejectTakeover { request_id } => {
            api_session::decide(state, token, session, &request_id, false)
        }
        ClientMsg::CancelLoginWait { request_id } => api_session::cancel(state, session, &request_id),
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
        ClientMsg::PullDeltas { cursors, limit } => {
            api_chat::pull_blocks(state, session, &cursors, limit)
        }
        // 撤回 = 第二轮流程（拥有人开单 → 服务器处理与判定 → 回起点）
        ClientMsg::RecallMessage {
            conv_id,
            message_id,
        } => api_chat::recall_message(state, session, &conv_id, &message_id),
        // 资源移交（双边：提出 → 受理 → 排空/封存/快照 → 确认收全 → 提交；可拒收/复活）
        ClientMsg::ProposeMigration {
            resource_id,
            to_owner,
            to_terminal,
            machine_guid,
            note,
        } => api_migration::propose_migration(
            state,
            session,
            &resource_id,
            &to_owner,
            &to_terminal,
            &machine_guid,
            &note,
        ),
        ClientMsg::AcceptMigration {
            migration_id,
            machine_guid,
        } => api_migration::accept_migration(state, session, &migration_id, &machine_guid),
        ClientMsg::RejectMigration {
            migration_id,
            reason,
        } => api_migration::reject_migration(state, session, &migration_id, &reason),
        ClientMsg::SealMigration {
            migration_id,
            machine_guid,
            delta,
        } => api_migration::seal_migration(state, session, &migration_id, &machine_guid, &delta),
        ClientMsg::ConfirmMigration {
            migration_id,
            machine_guid,
            cursor,
        } => api_migration::confirm_migration(state, session, &migration_id, &machine_guid, &cursor),
        ClientMsg::CommitMigration {
            migration_id,
            machine_guid,
        } => api_migration::commit_migration(state, session, &migration_id, &machine_guid),
        ClientMsg::CancelMigration {
            migration_id,
            reason,
        } => api_migration::cancel_migration(state, session, &migration_id, &reason),
        ClientMsg::ReviveMigration {
            resource_id,
            reason,
        } => api_migration::revive_migration(state, session, &resource_id, &reason),
        ClientMsg::ListMigrations {} => api_migration::list_migrations(state, session),

        // 人事增量链（拥有者上传 / 读者拉取；服务器只暂存、不合并）
        ClientMsg::PushHrDelta { machine_guid, delta } => {
            api_sync::push_hr_block(state, session, &machine_guid, &delta)
        }
        ClientMsg::PullHrDeltas { since, limit } => {
            api_sync::pull_hr_blocks(state, session, &since, limit)
        }

        // IT 资源增量 + 资源调度中心副本增量（服务器读者投影底座）
        ClientMsg::PushItDelta { machine_guid, delta } => {
            api_resource::push_it_block(state, session, &machine_guid, &delta)
        }
        ClientMsg::PullItDeltas { since, limit } => {
            api_resource::pull_it_blocks(state, session, &since, limit)
        }
        ClientMsg::PullIdentityDelta {} => api_resource::pull_identity_block_for(state, session),

        // 资源类型清单（A11桌面按 resource_types.id 装载插件；只读，无需写闸门）
        ClientMsg::ListResourceTypes {} => api_resource::list_resource_types(state),
        // 插件全量修改包分发（按权限过滤 + 版本差量；供两阶段同步启用）
        ClientMsg::PullPluginPackages { local } => {
            api_resource::pull_plugin_packages(state, session, &local)
        }

        // 终端确认流程（1 号发 / IT 拥有者拉 / 拥有者设备合并回写）；服务器只缓存转发
        ClientMsg::SubmitFlow { machine_guid, delta } => {
            api_flow::submit_flow(state, session, &machine_guid, &delta)
        }
        ClientMsg::PullFlows { since, limit } => {
            api_flow::pull_flows(state, session, &since, limit)
        }
        ClientMsg::ResolveFlow {
            flow_id,
            machine_guid,
            delta,
            owner,
        } => api_flow::resolve_flow(state, session, &flow_id, &machine_guid, &delta, &owner),

        // 资源绑定（拥有人登录后勾选「哪些资源用这台设备改」）
        ClientMsg::ListUnboundResources {} => {
            api_resource::list_unbound_resources(state, session)
        }
        ClientMsg::BindResource {
            resource_id,
            machine_guid,
        } => api_resource::bind_resource(state, session, &resource_id, &machine_guid),

        // 设备使用授权（拥有人把本机开放给他人只读使用；授权不转移写权）
        ClientMsg::GrantDeviceUser { user_id } => {
            api_device::grant_device_user(state, session, &user_id)
        }
        ClientMsg::RevokeDeviceUser { user_id } => {
            api_device::revoke_device_user(state, session, &user_id)
        }
        ClientMsg::ListDeviceUsers {} => api_device::list_device_users(state, session),

        // 盘古定向分发（PANGU 通道）：内容定向给某人，等其设备出现再下传。
        ClientMsg::DispatchContent {
            resource_id,
            target,
            summary,
            delta,
        } => api_dispatch::dispatch_content(state, session, resource_id, &target, &summary, &delta),
        ClientMsg::ListDispatches {} => api_dispatch::list_dispatches(state, session),
        ClientMsg::AckDispatch { flow_id } => {
            api_dispatch::ack_dispatch(state, session, &flow_id)
        }
        // 部门公告：一张流程单 + 同层级并行签收
        ClientMsg::SendNotice { dept_id, content, logic } => {
            api_notice::send_notice(state, session, &dept_id, &content, &logic)
        }
        ClientMsg::AckNotice { message_id } => api_notice::ack_notice(state, session, &message_id),
        ClientMsg::CloseNotice { message_id } => api_notice::close_notice(state, session, &message_id),
        ClientMsg::PullNotices {} => api_notice::pull_notices(state, session),
        ClientMsg::PullReturns {} => api_notice::pull_returns(state, session),

        // 服务器文档（md）：网页版查看/编辑，需登录
        ClientMsg::MdList {} => api_md::md_list(session),
        ClientMsg::MdRead { path } => api_md::md_read(session, &path),
        ClientMsg::MdRender { text } => api_md::md_render(session, &text),
        ClientMsg::MdWrite { path, content } => api_md::md_write(session, &path, &content),
        ClientMsg::MdDelete { path } => api_md::md_delete(session, &path),

        // 设备线：nvwa 直连握手（免登录，认定状态机）
        ClientMsg::TerminalHello { .. } => api_terminal::terminal_hello(state, &msg, peer_ip),

        // 管理（权限全员一致，写权即改权）
        // 身份证查阅：敏感数据独立资源，查阅写审计
        ClientMsg::IdCardQuery {} => api_admin::idcard_query(state, session),
        // 单人信息录入：网页端没有 Excel 导入，一个人一个人新建并检查严密
        ClientMsg::CreateUser { .. } => api_admin::create_user(state, session, &msg),

        // 设备大模型选项：中心库 terminals.llm_option 的唯一写入口与已安装设备清单
        ClientMsg::ReportLlmOption { option } => {
            crate::api_llm_device::report_llm_option(state, session, &option)
        }
        ClientMsg::ListLlmDevices => crate::api_llm_device::list_llm_devices(state, session),
        // 「大模型」界面（人↔终端）专用：不进通讯录人对人会话与消息事件
        ClientMsg::ServerLlmChat { content } => {
            crate::api_chat::server_llm_message(state, session, &content)
        }
        ClientMsg::ServerLlmHistory => crate::api_chat::server_llm_history_cmd(state, session),
    }
}

/// 写命令清单：只读会话（被授权人 / 设备未确认）的写一律拦在这里。
///
/// 不在此列的都是只读或账号自身动作：登录/登出/恢复/改自己密码、通讯录与会话读取、
/// 各类增量拉取、流程查询、资源与设备名单查询。
fn needs_write(msg: &ClientMsg) -> bool {
    matches!(
        msg,
        ClientMsg::SendMessage { .. }
            | ClientMsg::ServerLlmChat { .. }
            | ClientMsg::CreateConversation { .. }
            | ClientMsg::RecallMessage { .. }
            | ClientMsg::MdWrite { .. }
            | ClientMsg::MdDelete { .. }
            | ClientMsg::CreateUser { .. }
            | ClientMsg::ProposeMigration { .. }
            | ClientMsg::AcceptMigration { .. }
            | ClientMsg::RejectMigration { .. }
            | ClientMsg::SealMigration { .. }
            | ClientMsg::ConfirmMigration { .. }
            | ClientMsg::CommitMigration { .. }
            | ClientMsg::CancelMigration { .. }
            | ClientMsg::ReviveMigration { .. }
            | ClientMsg::PushHrDelta { .. }
            | ClientMsg::PushItDelta { .. }
            | ClientMsg::SubmitFlow { .. }
            | ClientMsg::ResolveFlow { .. }
            | ClientMsg::BindResource { .. }
            | ClientMsg::GrantDeviceUser { .. }
            | ClientMsg::RevokeDeviceUser { .. }
            | ClientMsg::DispatchContent { .. }
            | ClientMsg::AckDispatch { .. }
            | ClientMsg::SendNotice { .. }
            | ClientMsg::AckNotice { .. }
            | ClientMsg::CloseNotice { .. }
            | ClientMsg::ReportLlmOption { .. }
    )
}

/// 页面刷新后的会话恢复：凭 Cookie 对应的会话判断登录态。
///
/// 已登录 → 重新下发一份与登录时相同的 Ready（用户/会话快照），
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
    let departments = departments_snapshot(state)?;

    // 与人登录时同一口径：只下发本人可读锚点，客户端照单执行，不取交集。
    let read_resources = a11::util::to_raw(&uid)
        .map(|raw| api_device::readable_resources(state, raw).unwrap_or_default())
        .unwrap_or_default();

    Ok(vec![ServerMsg::Ready {
        me,
        users,
        departments,
        conversations,
        device: session
            .current_device()
            .as_ref()
            .map(|d| api_device::device_info(state, d)),
        server_now_ms: state.now_ms(),
        read_resources,
    }])
}
