//! 管理：改角色、花名册导入入库（含导入守卫与预览）。
//!
//! # 一次性导入：宁少勿错（用户 2026-11-27 定调）
//!
//! Excel 导入只在服务器启用时使用一次，之后入口永久关闭，故「正确性优先于完整性」：
//! 任何一行只要有一处不合规就整行不导入并给出中文原因，后续由「人员录入」逐个补录。
//! 服务端对确认导入的行**二次复核**（与解析阶段完全相同的规则），防前端篡改。

use std::sync::Arc;

use anyhow::{anyhow, Result};
use rusqlite::params;

use a11::model::{IdCard, IdKind, ImportUser, ServerMsg};

use crate::db::{is_admin, is_pangu, role_of, PANGU_USERNAME};
use crate::import;
use crate::state::{broadcast_users, AppState, Session};
use crate::util::{hash_password, now, to_raw};

/// 导入入口守卫：登录者必须是 PANGU，且用户数 < 2（服务端仅 PANGU）。
fn check_import_allowed(state: &AppState, session: &Arc<Session>) -> Result<()> {
    let uid = session.current_uid()?;
    if !is_pangu(&uid) {
        return Err(anyhow!("仅创世账号 PANGU 可执行用户导入"));
    }
    let count: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?
    };
    if count >= 2 {
        return Err(anyhow!("用户数已 ≥ 2，用户导入入口已关闭"));
    }
    Ok(())
}

/// 上传 xlsx → 解析花名册 → 返回预览（不写库）。
///
/// `skipped_rows` 逐行给出未导入原因，供前端展示与复制清单。
pub(crate) fn import_preview(
    state: &AppState,
    session: &Arc<Session>,
    bytes: &[u8],
) -> Result<serde_json::Value> {
    check_import_allowed(state, session)?;
    let (mut users, skipped) = import::parse_roster(bytes)?;
    // 服务端重新推导登录名 / 初始密码（前端只负责展示与回传原始字段）
    for u in &mut users {
        let (username, password, warning) = import::build_account(&u.name, &u.phone, &u.id_card);
        u.username = username;
        u.password = password;
        u.warning = warning;
    }
    Ok(serde_json::json!({
        "ok": true,
        "users": users,
        "total": users.len(),
        "skipped": skipped.len(),
        "skipped_rows": skipped,
    }))
}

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

/// 确认导入：逐行复核 → 批量生成 id → 写入库，落选行逐条记录原因。
pub(crate) fn import_users(
    state: &AppState,
    session: &Arc<Session>,
    users: Vec<ImportUser>,
) -> Result<Vec<ServerMsg>> {
    check_import_allowed(state, session)?;
    let mut created = 0usize;
    // 未写入的行逐条记录原因（导入只做一次，落选人员靠「人员录入」补录）
    let mut skipped_rows: Vec<import::ImportSkipped> = Vec::new();

    // 待写入行：(username, hash, name, dept, phone, email, id_card_i64)
    let mut pending: Vec<(String, String, String, String, String, String, i64)> = Vec::new();
    {
        let db = state.db.lock().unwrap();
        for u in &users {
            // 防御前端篡改：按与解析阶段完全相同的严格规则复核，
            // 任一不合规即整行不写入（宁少勿错）。
            let (phone, email, card) =
                match import::validate_row(&u.name, &u.phone, &u.email, &u.id_card) {
                    Ok(v) => v,
                    Err(reason) => {
                        skipped_rows.push(import::ImportSkipped {
                            name: u.name.clone(),
                            phone: u.phone.clone(),
                            dept: u.dept.clone(),
                            reason: reason.to_string(),
                        });
                        continue;
                    }
                };
            // 不信任前端传入的 username/password，服务端按花名册原始字段重新推导
            let (username, password, _) = import::build_account(&u.name, &phone, &card);
            if username.is_empty()
                || password.is_empty()
                || username.eq_ignore_ascii_case(PANGU_USERNAME)
                || username.len() > 24
            {
                skipped_rows.push(import::ImportSkipped {
                    name: u.name.clone(),
                    phone: phone.clone(),
                    dept: u.dept.clone(),
                    reason: format!("登录名不可用（{username}）"),
                });
                continue;
            }
            // 身份证压缩成 i64，仅作登录标识；用户 ID 仍由 TimeId 生成。
            // 手机号保持字符串写入 phone TEXT，不压缩。
            let id_card_i64 = if card.is_empty() {
                0
            } else {
                IdCard::parse(&card).map(|c| c.as_i64()).unwrap_or(0)
            };
            // 与库内已有用户查重：登录名 / 企业邮箱 / 身份证都必须是登录标识，不得歧义
            let dup: Option<String> = db
                .query_row(
                    "SELECT CASE
                        WHEN EXISTS(SELECT 1 FROM users WHERE username=?1) THEN '登录名'
                        WHEN EXISTS(SELECT 1 FROM users WHERE email=?2 AND email<>'') THEN '企业邮箱'
                        WHEN ?3<>0 AND EXISTS(SELECT 1 FROM users WHERE id_card_i64=?3) THEN '身份证'
                        ELSE NULL END",
                    params![username, email, id_card_i64],
                    |r| r.get(0),
                )
                .unwrap_or(None);
            if let Some(what) = dup {
                skipped_rows.push(import::ImportSkipped {
                    name: u.name.clone(),
                    phone: phone.clone(),
                    dept: u.dept.clone(),
                    reason: format!("与已有用户{what}重复"),
                });
                continue;
            }
            let hash = hash_password(&password)?;
            pending.push((
                username,
                hash,
                u.name.clone(),
                u.dept.clone(),
                phone,
                email,
                id_card_i64,
            ));
        }
    }

    // 一次加锁批量生成 id：首个 next_id 读时钟，其余 add1_id（同 1ms 附近）
    let ids = state.new_ids(IdKind::User, pending.len());
    {
        let db = state.db.lock().unwrap();
        for (row, id) in pending.iter().zip(ids.iter()) {
            let (username, hash, name, dept, phone, email, id_card_i64) = row;
            let res = db.execute(
                "INSERT INTO users (id,username,password_hash,role,created_at,name,dept,phone,email,id_card_i64) VALUES (?1,?2,?3,'user',?4,?5,?6,?7,?8,?9)",
                params![
                    id.as_str(), username, hash, now(), name, dept, phone, email,
                    id_card_i64
                ],
            );
            match res {
                Ok(_) => created += 1,
                // 唯一索引兜底冲突（并发 / 库内已有同类登录标识）
                Err(_) => skipped_rows.push(import::ImportSkipped {
                    name: name.clone(),
                    phone: phone.clone(),
                    dept: dept.clone(),
                    reason: "写入冲突（登录名 / 企业邮箱 / 身份证与已有用户重复）".to_string(),
                }),
            }
        }
    }
    if created == 0 {
        return Err(anyhow!(
            "没有可导入的用户（{} 行全部不合规或与已有用户重复）",
            skipped_rows.len()
        ));
    }
    state.audit(
        "import_users",
        &session.current_uid().unwrap_or_else(|_| "?".to_string()),
        &format!("花名册导入：成功 {created}，未导入 {}", skipped_rows.len()),
    );
    broadcast_users(state);
    Ok(vec![ServerMsg::ImportDone {
        created,
        skipped: skipped_rows.len(),
        skipped_rows,
    }])
}
