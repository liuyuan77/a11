//! 读模型：用户快照、会话快照、建会话。
//!
//! 快照是「一次性把当前全量状态读出来」的查询，供 Ready / Users / Conversations 事件使用；
//! 与写操作的加锁粒度保持一致（短锁 + 立即释放），避免阻塞其它请求。

use anyhow::Result;
use rusqlite::params;

use a11::model::{
    is_department_root, resource::RESOURCE_ID_SERVER_LLM, DepartmentView, IdKind,
    ServerConversation as Conversation, UserInfo, DEPARTMENT_ROOT_ID,
};

use crate::state::AppState;
use crate::util::{datetime_of_id, to_raw, to_wire};

/// 全量用户列表（含在线标记），按真实姓名排序。
pub(crate) fn users_snapshot(state: &AppState) -> Result<Vec<UserInfo>> {
    let db = state.db.lock().unwrap();
    let online = state.online.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT id, name, phone, COALESCE(email,'') FROM users ORDER BY name",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, name, phone, email) = row?;
        let id = to_wire(id_raw);
        out.push(UserInfo {
            online: online.contains_key(&id),
            id,
            name,
            phone,
            email,
        });
    }
    Ok(out)
}

/// 全量部门树（含成员工号），供 Ready 下发。
/// `parent_id` 直接是领域 id 的十进制串；根节点 = Department 高位(0x0004) + time 0。
pub(crate) fn departments_snapshot(state: &AppState) -> Result<Vec<DepartmentView>> {
    let db = state.db.lock().unwrap();
    let depts: Vec<(i64, String, i64, i64)> = {
        let mut stmt = db.prepare("SELECT id, name, parent_id, kind FROM departments ORDER BY name")?;
        stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut out = Vec::new();
    for (id_raw, name, parent_raw, kind) in depts {
        // 主部门成员走 users.primary_dept；兼任成员走 relations（v_relations 解出 rel_kind=2）。
        let mut stmt = db.prepare("SELECT id FROM users WHERE primary_dept=?1 ORDER BY id")?;
        let members = stmt
            .query_map(params![id_raw], |r| Ok(to_wire(r.get::<_, i64>(0)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut estmt = db.prepare(
            "SELECT from_id FROM v_relations WHERE to_id=?1 AND rel_kind=2 ORDER BY from_id",
        )?;
        let extra_members = estmt
            .query_map(params![id_raw], |r| Ok(to_wire(r.get::<_, i64>(0)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        // 历史库里顶级部门可能写成裸 0；线上统一归一到 Department kind 的根 id。
        let parent_wire = if is_department_root(parent_raw) {
            to_wire(DEPARTMENT_ROOT_ID)
        } else {
            to_wire(parent_raw)
        };
        out.push(DepartmentView {
            id: to_wire(id_raw),
            name,
            parent_id: parent_wire,
            members,
            extra_members,
            kind,
        });
    }
    Ok(out)
}

/// 服务号会话：固定会话 id = 锚点 5（与大模型记忆分区同 id），
/// 成员含登录者与服务号本身；不是数据库部门，不写盘，不占 IdKind。
pub(crate) fn server_llm_service_conversation(uid: &str) -> Conversation {
    let svc_wire = to_wire(RESOURCE_ID_SERVER_LLM.as_i64());
    Conversation {
        id: svc_wire.clone(),
        name: crate::llm::display_name(),
        members: vec![uid.to_string(), svc_wire],
        created_at: datetime_of_id(RESOURCE_ID_SERVER_LLM.as_i64()),
    }
}

/// 某用户参与的全部会话（含成员列表），按创建时间倒序；服务号会话置顶。
///
/// 群=部门、好友=员工：会话即用户所在的部门，成员即部门成员，无独立组表。
/// 另注入一个虚拟的「A11服务大模型」服务号会话，使服务端大模型与真人聊天共用
/// 同一套 Conversation / SendMessage / list_messages / 回程签收通道。
pub(crate) fn conversations_snapshot(state: &AppState, uid: &str) -> Result<Vec<Conversation>> {
    let uid_raw = to_raw(uid)?;
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT d.id, d.name FROM departments d
         JOIN department_members m ON m.dept_id = d.id
         WHERE m.user_id = ?1 AND d.kind = 1 ORDER BY d.id DESC",
    )?;
    let rows = stmt.query_map(params![uid_raw], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, name) = row?;
        let created_at = datetime_of_id(id_raw);
        let mut mstmt = db.prepare(
            "SELECT user_id FROM department_members WHERE dept_id=?1 ORDER BY user_id",
        )?;
        let members = mstmt
            .query_map(params![id_raw], |r| r.get::<_, i64>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(to_wire)
            .collect();
        out.push(Conversation {
            id: to_wire(id_raw),
            name,
            members,
            created_at,
        });
    }
    // 服务号会话置顶：仅服务端大模型启用时注入；走标准会话列表呈现，不落库、不改组织表。
    if crate::llm::enabled() {
        out.insert(0, server_llm_service_conversation(uid));
    }
    Ok(out)
}

/// 新建一个会话部门：群=部门、成员=部门成员（好友即员工）。
/// id 取 `IdKind::Department`，挂在部门根下，与花名册导入的部门树同口径。
pub(crate) fn create_conv(state: &AppState, name: &str, members: &[i64]) -> Result<Conversation> {
    let id = state.new_id(IdKind::Department);
    let id_raw = to_raw(&id)?;
    let created = datetime_of_id(id_raw);
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO departments (id,name,parent_id,kind) VALUES (?1,?2,?3,1)",
        params![id_raw, name, DEPARTMENT_ROOT_ID],
    )?;
    // 会话成员挂 relations（非主关系），不覆写用户的组织主部门。
    for &m in members {
        db.execute(
            "INSERT OR IGNORE INTO relations (from_id,to_id) VALUES (?1,?2)",
            params![m, id_raw],
        )?;
    }
    Ok(Conversation {
        id,
        name: name.to_string(),
        members: members.iter().map(|&m| to_wire(m)).collect(),
        created_at: created,
    })
}
