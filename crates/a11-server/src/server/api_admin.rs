//! 管理：改角色。
//!
//! 花名册导入已从服务端剥离：解析与校验在鸿蒙（a11-core::roster），
//! 入库走「盘古」本地初始化工具，server 不再依赖 xlsx 解析。

use anyhow::{anyhow, Result};
use rusqlite::params;
use std::sync::Arc;

use a11::model::ServerMsg;

use crate::db::{is_admin, role_of};
use crate::state::{broadcast_users, AppState, Session};
use crate::util::to_raw;

/// 改角色（仅管理员）。改完广播最新用户列表。
pub(crate) fn set_role(
    state: &AppState,
    session: &Arc<Session>,
    user_id: &str,
    role: &str,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let target_raw = to_raw(user_id)?;
    {
        let db = state.db.lock().unwrap();
        if !is_admin(&role_of(&db, me_raw)?) {
            return Err(anyhow!("仅管理员可修改角色"));
        }
        db.execute(
            "UPDATE users SET role=?1 WHERE id=?2",
            params![role, target_raw],
        )?;
    }
    state.audit("set_role", &me, &format!("将用户 {user_id} 角色改为 {role}"));
    broadcast_users(state);
    Ok(vec![ServerMsg::Ok {
        message: "角色已更新".to_string(),
    }])
}
