//! 管理：改角色、身份证查阅（人事资源）、单人信息录入。
//!
//! 花名册批量导入已从服务端剥离：xlsx 解析在 hongmeng（a11-core::roster），
//! 建库入库走 pangu 本地初始化工具（保存到固定路径），server 不带 calamine。
//! 网页端没有 Excel 导入界面，新增用户走 [`create_user`]——一个人一个人新建，
//! 复用 enroll 模块与 pangu 相同的严格校验 + 库内查重，宁少勿错。

use anyhow::{anyhow, Result};
use rusqlite::params;
use std::sync::Arc;

use a11::model::{IdCardRecord, ServerMsg, UserView};
use a11::model::{IdCard, IdKind};

use crate::db::{can_view_idcards, is_admin, role_of, PANGU_USERNAME};
use crate::state::{broadcast_users, AppState, Session};
use crate::util::{hash_password, now, to_raw, to_wire};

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

/// 单人信息录入（仅 admin）：一个人一个人新建，检查严密。
///
/// 与 pangu 批量导入共用 a11::enroll 的严格校验（姓名 / 手机号 11 位 /
/// 企业邮箱完整地址 / 身份证 GB11643 校验码），并在写入前与库内已有用户
/// 查重（登录名 / 企业邮箱 / 身份证）。身份证压缩后落独立表 id_cards，
/// 不进 users、不进全员快照；初始密码 argon2 哈希，工号由全局 Id 生成器分配。
///
/// 成功回传 `UserCreated`（含工号与初始密码）供录入人线下转交本人；PANGU
/// 创世期首例录入后，下次登录 `needs_enroll` 自动关闭，直接进入工作台。
pub(crate) fn create_user(
    state: &AppState,
    session: &Arc<Session>,
    msg: &a11::model::ClientMsg,
) -> Result<Vec<ServerMsg>> {
    let a11::model::ClientMsg::CreateUser { name, dept, phone, email, id_card } = msg else {
        return Err(anyhow!("命令类型错误"));
    };

    // 权限：仅管理员（PANGU 创世期即 admin）。身份证等敏感操作同样收紧。
    let me = session.current_uid()?;
    let me_raw = to_raw(&me)?;
    {
        let db = state.db.lock().unwrap();
        if !is_admin(&role_of(&db, me_raw)?) {
            state.audit("create_user_denied", &me, "单人录入被拒绝（非管理员）");
            return Err(anyhow!("仅管理员可录入人员"));
        }
    }

    // 严格校验（与 pangu 导入同一套规则），任一处不合规整行拒绝。
    let (phone, email, card) = a11::enroll::validate_row(name, phone, email, id_card)
        .map_err(|e| anyhow!(e.to_string()))?;
    let (username, initial_password, warning) =
        a11::enroll::build_account(name, &phone, &card);
    if username.is_empty()
        || initial_password.is_empty()
        || username.eq_ignore_ascii_case(PANGU_USERNAME)
        || username.len() > 24
    {
        return Err(anyhow!("推导出的登录名 / 初始密码不可用（{username}）"));
    }

    // 身份证压缩为 i64（0 表示缺失），存独立表。
    let id_card_i64 = if card.is_empty() {
        0
    } else {
        IdCard::parse(&card).map(|c| c.as_i64()).unwrap_or(0)
    };

    // 库内查重：登录名 / 企业邮箱 / 身份证，与已有用户冲突即拒绝（宁少勿错）。
    {
        let db = state.db.lock().unwrap();
        let dup: Option<String> = db
            .query_row(
                "SELECT CASE
                    WHEN EXISTS(SELECT 1 FROM users WHERE username=?1) THEN '登录名'
                    WHEN EXISTS(SELECT 1 FROM users WHERE email=?2 AND email<>'') THEN '企业邮箱'
                    WHEN ?3<>0 AND EXISTS(SELECT 1 FROM id_cards WHERE id_card_i64=?3) THEN '身份证'
                    ELSE NULL END",
                params![username, email, id_card_i64],
                |r| r.get(0),
            )
            .unwrap_or(None);
        if let Some(what) = dup {
            return Err(anyhow!("与已有用户{what}重复，未录入"));
        }
    }

    // 工号由全局 TimeId 生成器分配（严格单调），密码 argon2 随机盐哈希。
    let id_wire = state.new_id(IdKind::User);
    let id_raw = to_raw(&id_wire)?;
    let hash = hash_password(&initial_password)?;
    {
        let mut db = state.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO users (id,username,password_hash,role,created_at,name,dept,phone,email) \
             VALUES (?1,?2,?3,'user',?4,?5,?6,?7,?8)",
            params![id_raw, username, hash, now(), name.trim(), dept.trim(), phone, email],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                anyhow!("与已有用户重复（登录名 / 企业邮箱），未录入")
            } else {
                anyhow!("写入失败: {e}")
            }
        })?;
        if id_card_i64 != 0 {
            tx.execute(
                "INSERT OR IGNORE INTO id_cards (user_id, id_card_i64) VALUES (?1, ?2)",
                params![id_raw, id_card_i64],
            )?;
        }
        tx.commit()?;
    }

    state.audit(
        "create_user",
        &me,
        &format!("单人录入：{}（工号 {id_wire}，姓名 {}）", username, name.trim()),
    );
    broadcast_users(state);

    let user = UserView {
        id: id_wire,
        username,
        name: name.trim().to_string(),
        dept: dept.trim().to_string(),
        phone,
        email,
        role: "user".to_string(),
        online: false,
    };
    Ok(vec![ServerMsg::UserCreated {
        user,
        initial_password,
        warning,
    }])
}
