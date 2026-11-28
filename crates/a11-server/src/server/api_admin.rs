//! 管理：改角色、身份证查阅（人事资源）。
//!
//! 花名册导入已从服务端剥离：解析与校验在 hongmeng（a11-core::roster），
//! 入库走 pangu 本地初始化工具，server 不再依赖 xlsx 解析。

use anyhow::{anyhow, Result};
use rusqlite::params;
use std::sync::Arc;

use a11::model::{IdCardRecord, ServerMsg};
use a11::model::IdCard;

use crate::db::{can_view_idcards, is_admin, role_of};
use crate::state::{broadcast_users, AppState, Session};
use crate::util::{to_raw, to_wire};

/// 改角色（仅管理员）。role ∈ user / admin / hr（hr = 人事，可查阅身份证）。
pub(crate) fn set_role(
    state: &AppState,
    session: &Arc<Session>,
    user_id: &str,
    role: &str,
) -> Result<Vec<ServerMsg>> {
    if !matches!(role, "user" | "admin" | "hr") {
        return Err(anyhow!("未知角色：{role}"));
    }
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

/// 身份证查阅（仅 admin / hr）：敏感数据独立资源（id_cards 表），
/// 不进全员快照；每次查阅写审计（谁在何时查过）。
pub(crate) fn idcard_query(
    state: &AppState,
    session: &Arc<Session>,
) -> Result<Vec<ServerMsg>> {
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    let role = {
        let db = state.db.lock().unwrap();
        role_of(&db, me_raw)?
    };
    if !can_view_idcards(&role) {
        state.audit("idcard_denied", &me, "身份证查阅被拒绝（非 admin/hr）");
        return Err(anyhow!("仅管理员 / 人事可查阅身份证信息"));
    }
    let items: Vec<IdCardRecord> = {
        let db = state.db.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT u.id, u.name, c.id_card_i64 FROM users u \
             JOIN id_cards c ON c.user_id = u.id \
             WHERE c.id_card_i64 <> 0 ORDER BY u.name",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, name, card)| IdCardRecord {
                id: to_wire(id),
                name,
                card: IdCard::from_i64(card).to_string(),
            })
            .collect()
    };
    let n = items.len();
    state.audit(
        "idcard_query",
        &me,
        &format!("身份证查阅（{n} 条，角色 {role}）"),
    );
    Ok(vec![ServerMsg::IdCards { items }])
}
