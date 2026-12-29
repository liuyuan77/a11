//! 设备身份与使用授权（用户 2026-12-29 定调：登录通道 3 改 2）。
//!
//! # 规则
//!
//! 1. **登录只有两态设备身份**：命中 `main.terminals` 且是拥有人 / 被授权人 →
//!    真实终端 id；其余一切（网页直连、未握手、暂存待确认、核实异常、未授权）
//!    统一以 `Terminal:0`（保底设备，`1<<48`，不落库）身份登录，最低权限。
//!    不再因「没有设备身份」拒绝登录。
//! 2. **权限取公共部分**：服务器认设备权限（`can_read_resource` / `require_writable`，
//!    Terminal:0 = Pending 只读），`Ready.read_resources` 下发 `设备可读 ∩ 登录人可读`；
//!    客户端程序仅展示和实现登录人有的权限。
//! 3. **Terminal:0 只放行提交 IT 确认与查看**，否则新机永远无法提交确认、死锁。
//!    `terminal_hello` / `submit_flow` 仍带真实 `machine_guid`，与登录身份分离。
//! 4. **1 号是占位账号**：没有客户端登录权，也不能被指定为设备拥有者；
//!    只保留 collector 工具的无设备匿名通道（报送用）。

use anyhow::{anyhow, bail, Result};
use rusqlite::params;

use a11::db::{ASSET_ANON_ID, PANGU_ID};
use a11::model::{DeviceInfo, DeviceUserView, ServerMsg};
use a11::terminal::{STATE_ABNORMAL, TERMINAL_FALLBACK_ID};
use a11::util::{to_raw, to_wire};

use crate::state::{AppState, DeviceCtx, DeviceRole, Session};

/// 保底设备 `Terminal:0`：协议内置哨兵，不属于任何人、无锚点资源、只读。
pub(crate) fn fallback_device() -> DeviceCtx {
    DeviceCtx {
        guid: a11::I128::ZERO,
        terminal_id: TERMINAL_FALLBACK_ID,
        owner: 0,
        role: DeviceRole::Pending,
    }
}

/// 解析登录设备：返回 `None` 仅表示 1 号 collector / 盘古匿名通道（无设备）。
///
/// 两态：已确认入库且为拥有人/被授权人 → 真实设备；否则一律回落 `Terminal:0`。
pub(crate) fn resolve_device(
    state: &AppState,
    me: i64,
    machine_guid: &a11::I128,
) -> Result<Option<DeviceCtx>> {
    let guid = a11::terminal::normalize_guid_i128(*machine_guid);
    if guid.is_zero() {
        if me == ASSET_ANON_ID || me == PANGU_ID {
            // collector 资产报送 / 盘古起源通道（用户 2026-12-07 定调）
            return Ok(None);
        }
        return Ok(Some(fallback_device()));
    }
    if me == ASSET_ANON_ID {
        bail!("1 号是系统占位账号，没有客户端登录权；资产报送请使用 collector 工具");
    }
    let blob = guid.to_sql();
    let db = state.db.lock().unwrap();

    // 已确认入库：拥有人 / 被授权人；核实异常、未授权一律回落保底设备
    let confirmed: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT id, owner, state FROM main.terminals WHERE machine_guid=?1",
            params![blob],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if let Some((terminal_id, owner, state_bits)) = confirmed {
        if state_bits & STATE_ABNORMAL == 0 {
            if owner == me {
                return Ok(Some(DeviceCtx {
                    guid,
                    terminal_id,
                    owner,
                    role: DeviceRole::Owner,
                }));
            }
            let granted: i64 = db.query_row(
                "SELECT COUNT(*) FROM main.device_users \
                 WHERE terminal_id=?1 AND user_id=?2 AND state=0",
                params![terminal_id, me],
                |r| r.get(0),
            )?;
            if granted > 0 {
                return Ok(Some(DeviceCtx {
                    guid,
                    terminal_id,
                    owner,
                    role: DeviceRole::Granted,
                }));
            }
        }
    }
    Ok(Some(fallback_device()))
}

/// 设备上下文 → 下发给前端的 `DeviceInfo`（带拥有人姓名）。
pub(crate) fn device_info(state: &AppState, ctx: &DeviceCtx) -> DeviceInfo {
    // pending 且还没人提交时 owner 才是「未知」；已入库时 0 号（盘古）也是真实归属。
    let unknown_owner = ctx.owner == 0 && ctx.role == DeviceRole::Pending;
    let owner_name = if !unknown_owner {
        let db = state.db.lock().unwrap();
        db.query_row(
            "SELECT name FROM main.users WHERE id=?1",
            params![ctx.owner],
            |r| r.get::<_, String>(0),
        )
        .unwrap_or_default()
    } else {
        String::new()
    };
    DeviceInfo {
        machine_guid: ctx.guid.clone(),
        terminal_id: to_wire(ctx.terminal_id),
        owner_id: if unknown_owner {
            String::new()
        } else {
            to_wire(ctx.owner)
        },
        owner_name,
        role: ctx.role.as_str().to_string(),
        read_only: ctx.role != DeviceRole::Owner,
        // 设备维度可读锚点：未确认设备什么都没（只能提交确认）。
        resource_ids: if ctx.role == DeviceRole::Pending || unknown_owner {
            Vec::new()
        } else {
            readable_resources(state, ctx.owner).unwrap_or_default()
        },
    }
}

/// 某 principal 对某锚点资源是否可读（与 `is_reader` 同源，但补齐「全体可读」语义）。
///
/// - IT 资源：按 `is_reader`（资源拥有人或 `block_readers` read 行）；
/// - 人事 / 调度 / 信息：登录即可读——这几类本来就是全员可查的投影。
///   规则按锚点表达（表数据 + 固定语义），不再靠 scope 字符串硬编码分支。
fn resource_readable(state: &AppState, resource_id: i64, principal: i64) -> Result<bool> {
    if resource_id == crate::api_resource::RES_IT {
        crate::api_resource::is_reader(state, resource_id, principal)
    } else {
        Ok(true)
    }
}

/// 某主体可读的锚点资源清单（服务器只负责如实列出，判不判由调用方决定）。
/// 返回锚点 i64——阶段4 起以 `Ready.read_resources` 下发，取代 scope 字符串清单。
pub(crate) fn readable_resources(state: &AppState, principal: i64) -> Result<Vec<i64>> {
    let mut out = Vec::new();
    for id in [
        crate::api_resource::RES_HR,
        crate::api_resource::RES_IT,
        crate::api_resource::RES_SCHEDULE,
    ] {
        if resource_readable(state, id, principal)? {
            out.push(id);
        }
    }
    Ok(out)
}

/// 设备维度闸门（用户 2026-12-29 定调）：**服务器判设备，客户端展示/实现登录人权限**。
///
/// 最终有效权限 = 设备可读 ∩ 登录人可读：`Ready.read_resources` 在登录时按此下发，
/// 服务器这里守设备边界（Terminal:0 / Pending 一律不可读锚点资源），
/// 客户端只展示与执行交集内的入口。
pub(crate) fn can_read_resource(
    state: &AppState,
    session: &Session,
    resource_id: i64,
) -> Result<bool> {
    // 服务器这一环只看「这台设备可不可读这个锚点资源」——即设备拥有人是否可读；
    // 登录人自己的那一份在 api_auth::login 下发时取交集。
    match session.current_device() {
        // 未确认设备只能提交确认，不参与读写。
        Some(d) if d.role == DeviceRole::Pending => Ok(false),
        Some(d) => resource_readable(state, resource_id, d.owner),
        // 无设备身份 = 盘古/服务器本机通道（库就在这台机器上），不设限；
        // 普通网页/未认证设备不是 None，而是 Terminal:0 的 Pending，已在上支拦下。
        None => Ok(true),
    }
}

/// 列本机名单：拥有人 + 被授权人。本机任意登录用户可读。
pub(crate) fn list_device_users(state: &AppState, session: &Session) -> Result<Vec<ServerMsg>> {
    session.current_uid()?;
    let ctx = session
        .current_device()
        .ok_or_else(|| anyhow!("当前会话未绑定设备（1 号匿名通道），无法查询设备名单"))?;
    let info = device_info(state, &ctx);
    Ok(vec![ServerMsg::DeviceUsers {
        machine_guid: ctx.guid.clone(),
        terminal_id: to_wire(ctx.terminal_id),
        owner_id: info.owner_id.clone(),
        owner_name: info.owner_name.clone(),
        my_role: ctx.role.as_str().to_string(),
        users: device_user_rows(state, ctx.terminal_id)?,
    }])
}

/// 本机有效授权名单（state=0），按授权时间升序。
fn device_user_rows(state: &AppState, terminal_id: i64) -> Result<Vec<DeviceUserView>> {
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT d.user_id, COALESCE(u.name,''), d.granted_at, d.granted_by \
         FROM main.device_users d LEFT JOIN main.users u ON u.id=d.user_id \
         WHERE d.terminal_id=?1 AND d.state=0 ORDER BY d.granted_at",
    )?;
    let rows = stmt.query_map(params![terminal_id], |r| {
        Ok(DeviceUserView {
            user_id: to_wire(r.get::<_, i64>(0)?),
            name: r.get(1)?,
            access: "read".to_string(),
            granted_at: to_wire(r.get::<_, i64>(2)?),
            granted_by: to_wire(r.get::<_, i64>(3)?),
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 授权某人只读使用本机：仅本机拥有人可发起。
pub(crate) fn grant_device_user(
    state: &AppState,
    session: &Session,
    user_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    let ctx = session
        .current_device()
        .ok_or_else(|| anyhow!("当前会话未绑定设备，无法授权"))?;
    if ctx.role != DeviceRole::Owner {
        bail!("只有本机拥有人可以授权他人使用");
    }
    let target = user_id
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("用户 id 非法：{user_id}"))?;
    if target == 0 || target == ASSET_ANON_ID || target == PANGU_ID {
        bail!("0 号（无资源）、1 号（占位）、11 号（PANGU）不参与设备使用授权");
    }
    if target == me {
        bail!("你已经是本机拥有人，不需要授权自己");
    }
    let now = a11::util::datetime_i64();
    {
        let db = state.db.lock().unwrap();
        let exists: i64 = db.query_row(
            "SELECT COUNT(*) FROM main.users WHERE id=?1",
            params![target],
            |r| r.get(0),
        )?;
        if exists == 0 {
            bail!("用户 {} 不存在于资源调度中心", to_wire(target));
        }
        // 双保险：台账归属必须仍是本人（防止会话与台账不一致）。
        let owner: i64 = db.query_row(
            "SELECT owner FROM main.terminals WHERE id=?1",
            params![ctx.terminal_id],
            |r| r.get(0),
        )?;
        if owner != me {
            bail!("台账显示这台设备已不属于你，无法授权");
        }
        db.execute(
            "INSERT INTO main.device_users (terminal_id,user_id,granted_by,granted_at,state) \
             VALUES (?1,?2,?3,?4,0) \
             ON CONFLICT(terminal_id,user_id) DO UPDATE SET \
             granted_by=excluded.granted_by, granted_at=excluded.granted_at, state=0",
            params![ctx.terminal_id, target, me, now],
        )?;
    }
    state.audit(
        "device_grant",
        &session.current_uid().unwrap_or_default(),
        &format!(
            "授权 {} 只读使用设备 {}（terminal={}）",
            to_wire(target),
            ctx.guid.to_guid(),
            to_wire(ctx.terminal_id)
        ),
    );
    list_device_users(state, session)
}

/// 撤销授权：拥有人可撤任何人；被授权人也可把自己从名单退出。
pub(crate) fn revoke_device_user(
    state: &AppState,
    session: &Session,
    user_id: &str,
) -> Result<Vec<ServerMsg>> {
    let me = to_raw(&session.current_uid()?)?;
    let ctx = session
        .current_device()
        .ok_or_else(|| anyhow!("当前会话未绑定设备，无法撤销授权"))?;
    let target = user_id
        .trim()
        .parse::<i64>()
        .map_err(|_| anyhow!("用户 id 非法：{user_id}"))?;
    if ctx.role != DeviceRole::Owner && target != me {
        bail!("只有本机拥有人可以撤销他人授权（你可以退出自己的授权）");
    }
    let now = a11::util::datetime_i64();
    {
        let db = state.db.lock().unwrap();
        let n = db.execute(
            "UPDATE main.device_users SET state=2 WHERE terminal_id=?1 AND user_id=?2 AND state=0",
            params![ctx.terminal_id, target],
        )?;
        if n == 0 {
            bail!("用户 {} 不在本机授权名单里", to_wire(target));
        }
    }
    let _ = now;
    state.audit(
        "device_revoke",
        &session.current_uid().unwrap_or_default(),
        &format!("撤销 {} 的设备使用授权（terminal={}）", to_wire(target), to_wire(ctx.terminal_id)),
    );
    list_device_users(state, session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    use a11::model::SystemTimeId;

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_dev_{tag}_{}", std::process::id()));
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
            "INSERT INTO main.users (id,password,name,phone,email) VALUES (?1,'x',?2,'','')",
            params![id, name],
        )
        .unwrap();
    }

    /// 已确认入库的设备（owner 为真实用户）。
    fn add_terminal(state: &AppState, id: i64, owner: i64, guid: a11::I128) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminals \
             (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
             VALUES (?1,?2,x'',0,?3,'',0,0,0,'[]')",
            params![id, guid.to_sql(), owner],
        )
        .unwrap();
    }

    /// 待确认暂存（握过手但 IT 还没确认）。
    fn add_pending(state: &AppState, id: i64, submitter: i64, guid: a11::I128) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminal_requests \
             (id,machine_guid,system_uuid,cpu,submitter,state,created_at) \
             VALUES (?1,?2,x'',0,?3,0,0)",
            params![id, guid.to_sql(), submitter],
        )
        .unwrap();
    }

    fn session_of(state: &AppState, uid: &str) -> Arc<Session> {
        let s = Arc::new(Session::default());
        state.bind_session("t-dev", &s, uid.to_string());
        s
    }

    #[test]
    fn anon_1_is_placeholder_without_client_login() {
        let (st, dir) = test_state("anon");
        // 1 号仅剩 asset 匿名通道（无设备）
        assert!(resolve_device(&st, a11::db::ASSET_ANON_ID, &a11::I128::ZERO).unwrap().is_none());
        // 一旦带设备身份，就是「在A11桌面里登录」，一律拒绝
        let e = resolve_device(&st, a11::db::ASSET_ANON_ID, &a11::I128::from_hex("11111111-2222-3333-4444-555555555555"))
            .unwrap_err();
        assert!(e.to_string().contains("占位"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_without_device_falls_back_to_zero() {
        let (st, dir) = test_state("req");
        add_user(&st, 100, "张三");
        let ctx = resolve_device(&st, 100, &a11::I128::ZERO)
            .unwrap()
            .expect("应有 Terminal:0 保底设备");
        assert_eq!(ctx.role, DeviceRole::Pending);
        assert_eq!(ctx.terminal_id, TERMINAL_FALLBACK_ID);
        assert_eq!(ctx.owner, 0);
        assert!(ctx.guid.is_zero());
        assert!(device_info(&st, &ctx).resource_ids.is_empty());
        let s = session_of(&st, "100");
        s.bind_device(ctx);
        assert!(s.require_writable().is_err());
        assert!(!can_read_resource(&st, &s, crate::api_resource::RES_IT).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_device_can_login_but_readonly() {
        let (st, dir) = test_state("pending");
        add_user(&st, 100, "张三");
        let guid = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        add_pending(&st, 5001, 100, guid);

        // 暂存设备也算未认证：登录身份统一回落 Terminal:0，不再借用暂存预分配 id
        let ctx = resolve_device(&st, 100, &guid).unwrap().expect("应有设备");
        assert_eq!(ctx.role, DeviceRole::Pending);
        assert_eq!(ctx.terminal_id, TERMINAL_FALLBACK_ID);

        let s = session_of(&st, "100");
        s.bind_device(ctx);
        // 设备未确认：只读（唯一例外是提交确认，由 api.rs 的闸门单独放行）
        assert!(s.require_writable().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn owner_writes_granted_reads_stranger_rejected() {
        let (st, dir) = test_state("roles");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        let guid = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        add_terminal(&st, 5001, 100, guid);

        // 拥有人：完整写权
        let owner_ctx = resolve_device(&st, 100, &guid).unwrap().expect("应有设备");
        assert_eq!(owner_ctx.role, DeviceRole::Owner);
        let s100 = session_of(&st, "100");
        s100.bind_device(owner_ctx);
        s100.require_writable().unwrap();

        // 未授权的人：以 Terminal:0 保底身份登录（最低权限）
        let f = resolve_device(&st, 200, &guid).unwrap().expect("应有保底设备");
        assert_eq!(f.role, DeviceRole::Pending);
        assert_eq!(f.terminal_id, TERMINAL_FALLBACK_ID);

        // 授权后：可登录；服务器不再替人拦写（权限分工：写由客户端按登录人判）
        grant_device_user(&st, &s100, "200").unwrap();
        let g = resolve_device(&st, 200, &guid).unwrap().expect("应有设备");
        assert_eq!(g.role, DeviceRole::Granted);
        let s200 = session_of(&st, "200");
        s200.bind_device(g);
        assert!(
            s200.require_writable().is_ok(),
            "服务器只判设备；被授权人的写权由客户端判"
        );
        // 设备维度仍如实标只读，客户端据此提示与自检。
        assert!(crate::api_device::device_info(&st, &s200.current_device().unwrap()).read_only);

        // 占位号与盘古不参与授权
        assert!(grant_device_user(&st, &s100, "1").is_err());
        assert!(grant_device_user(&st, &s100, "0").is_err());

        // 被授权人可以自行退出；退出后回落 Terminal:0
        revoke_device_user(&st, &s200, "200").unwrap();
        let after = resolve_device(&st, 200, &guid).unwrap().expect("应有保底设备");
        assert_eq!(after.terminal_id, TERMINAL_FALLBACK_ID);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_owner_can_grant() {
        let (st, dir) = test_state("grant_auth");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        add_user(&st, 300, "王五");
        let guid = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        add_terminal(&st, 5001, 100, guid);
        let s100 = session_of(&st, "100");
        s100.bind_device(resolve_device(&st, 100, &guid).unwrap().unwrap());
        grant_device_user(&st, &s100, "200").unwrap();
        let g = resolve_device(&st, 200, &guid).unwrap().unwrap();
        let s200 = session_of(&st, "200");
        s200.bind_device(g);
        let e = grant_device_user(&st, &s200, "300").unwrap_err();
        assert!(e.to_string().contains("拥有人"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 设备维度（2026-12-29 收口）：服务器只判设备拥有人可不可读；
    /// `Ready.read_resources` 由登录时取设备∩本人交集下发，客户端照单执行。
    #[test]
    fn login_read_resources_is_device_person_intersection() {
        let (st, dir) = test_state("intersect");
        crate::api_resource::ensure_tables(&st).unwrap();
        let it = crate::api_resource::RES_IT;
        let hash = crate::util::hash_password("pw123456").unwrap();
        {
            let db = st.db.lock().unwrap();
            for (id, name) in [(100i64, "张三"), (200i64, "李四")] {
                db.execute(
                    "INSERT INTO main.users (id,password,name,phone,email) VALUES (?1,?2,?3,'','')",
                    params![id, hash, name],
                )
                .unwrap();
            }
            // 200 是 IT 读者，100 不是
            db.execute(
                "INSERT INTO main.block_readers (resource_id,principal_id,role) VALUES (?1,200,2)",
                params![it],
            )
            .unwrap();
        }
        let guid = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        // 设备归 200（IT 读者），被授权给 100 → 设备维度可读 IT，但登录人 100 本人不可读
        add_terminal(&st, 5001, 200, guid);
        let s200 = session_of(&st, "200");
        s200.bind_device(resolve_device(&st, 200, &guid).unwrap().unwrap());
        grant_device_user(&st, &s200, "100").unwrap();

        let s = Arc::new(Session::default());
        let out = crate::api_auth::login(
            &st,
            "t-intersect",
            &s,
            "100",
            "pw123456",
            &guid,
            "127.0.0.1",
        )
        .unwrap();
        let ready = out.iter().find_map(|m| match m {
            a11::model::ServerMsg::Ready { read_resources, .. } => Some(read_resources.clone()),
            _ => None,
        })
        .expect("应有 Ready");
        assert!(!ready.contains(&it), "设备可读但登录人不可读 → 交集不含 IT");
        assert!(ready.contains(&crate::api_resource::RES_HR), "双方共有部分保留");

        // 无设备身份（网页直连）→ Terminal:0 保底 → 交集为空
        let s2 = Arc::new(Session::default());
        let out2 = crate::api_auth::login(
            &st,
            "t-fallback",
            &s2,
            "100",
            "pw123456",
            &a11::I128::ZERO,
            "127.0.0.1",
        )
        .unwrap();
        let ready2 = out2.iter().find_map(|m| match m {
            a11::model::ServerMsg::Ready { read_resources, device, .. } => Some((read_resources.clone(), device.clone())),
            _ => None,
        })
        .expect("应有 Ready");
        assert!(ready2.0.is_empty(), "Terminal:0 保底设备交集为空");
        let dev = ready2.1.unwrap();
        assert_eq!(dev.terminal_id, a11::util::to_wire(TERMINAL_FALLBACK_ID));
        assert_eq!(dev.role, "pending");
        assert!(dev.read_only);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn server_gates_device_only_user_side_goes_to_client() {
        let (st, dir) = test_state("device_gate");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "IT");
        let guid = a11::I128::from_hex("11111111-2222-3333-4444-555555555555");
        add_terminal(&st, 5001, 200, guid);
        let s200 = session_of(&st, "200");
        s200.bind_device(resolve_device(&st, 200, &guid).unwrap().unwrap());
        grant_device_user(&st, &s200, "100").unwrap();
        let g = resolve_device(&st, 100, &guid).unwrap().unwrap();
        let s100 = session_of(&st, "100");
        s100.bind_device(g);

        let it = crate::api_resource::RES_IT;
        // ① 双方都不是读者：设备维度不可读 → 服务器拒
        assert!(!can_read_resource(&st, &s100, it).unwrap());

        // ② 只有「登录人本人」可读、设备拥有人不可读 → 服务器仍拒（守设备边界）
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.block_readers (resource_id,principal_id,role) \
                 VALUES (?1,100,2)",
                params![it],
            )
            .unwrap();
        }
        assert!(!can_read_resource(&st, &s100, it).unwrap());

        // ③ 只有「设备拥有人」可读、登录人不可读 → 服务器放行（人的过滤在客户端）
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "DELETE FROM main.block_readers WHERE resource_id=?1 AND principal_id=100",
                params![it],
            )
            .unwrap();
            db.execute(
                "INSERT INTO main.block_readers (resource_id,principal_id,role) \
                 VALUES (?1,200,2)",
                params![it],
            )
            .unwrap();
        }
        assert!(
            can_read_resource(&st, &s100, it).unwrap(),
            "服务器只判设备：拥有人可读即放行"
        );
        // 客户端只看本人清单：他自己没有 it → 这个人不拉（设备能不能给是另一回事）。
        let mine = readable_resources(&st, 100).unwrap();
        let dev = readable_resources(&st, 200).unwrap();
        assert!(!mine.contains(&it));
        assert!(dev.contains(&it));

        // ④ 双方都可读：设备放行 + 本人清单也有 it
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO main.block_readers (resource_id,principal_id,role) \
                 VALUES (?1,100,2)",
                params![it],
            )
            .unwrap();
        }
        assert!(can_read_resource(&st, &s100, it).unwrap());
        assert!(readable_resources(&st, 100).unwrap().contains(&it));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
