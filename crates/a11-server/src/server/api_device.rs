//! 设备身份与使用授权（用户 2026-12-07 定调）。
//!
//! # 规则
//!
//! 1. **设备身份是登录的必要条件**：`Login.device_id` 携带机器 MachineGuid，
//!    浏览器直连拿不到设备指纹 → 拒绝登录，必须在女娲内。
//! 2. **写权唯一属设备拥有人**（`terminals.owner`）。非拥有人要在这台机器上登录，
//!    必须由拥有人授权；授权只给「读」，写权不随授权转移（与人的读范围无关）。
//! 3. **设备未确认（暂存 `terminal_requests`）可以登录**，否则新机永远无法提交
//!    IT 确认、死锁。但此时只读，且只放行「提交设备确认」这一件事。
//! 4. **1 号是占位账号**：没有客户端登录权，也不能被指定为设备拥有者；
//!    只保留 asset 工具的无设备匿名通道（报送用）。
//!
//! # 设备这一维怎么判
//!
//! `can_read_scope(scope) = is_reader(设备拥有人, scope)`——只看这台机器的
//! 拥有人能不能读（未确认设备直接拒）。**不替登录人做判断**：登录人自己的
//! 读范围由服务器在 `Ready.read_scopes` 如实下发，客户端照单执行，双方不取交集。
//! `is_reader` 的既有语义：资源拥有人或 `block_readers` 的 read 行。

use anyhow::{anyhow, bail, Result};
use rusqlite::params;

use a11::db::ASSET_ANON_ID;
use a11::model::{DeviceInfo, DeviceUserView, ServerMsg};
use a11::terminal::STATE_ABNORMAL;
use a11::util::{guid_text_to_blob, to_raw, to_wire};

use crate::state::{AppState, DeviceCtx, DeviceRole, Session};

/// 解析登录设备：返回 `None` 仅表示 1 号 asset 匿名通道（无设备）。
///
/// 其余任何情况都要求设备身份可识别；无法识别的三种情形分别给明确提示：
/// 未登记（需先握手）、未确认（暂存可登录）、已入库但不是我的（需授权）。
pub(crate) fn resolve_device(
    state: &AppState,
    me: i64,
    device_id: &str,
) -> Result<Option<DeviceCtx>> {
    let guid = device_id.trim();
    if guid.is_empty() {
        if me == ASSET_ANON_ID {
            return Ok(None); // asset 资产报送的匿名通道
        }
        if me == a11::db::PANGU_ID {
            // 盘古通道：盘古是起源工具，跑在服务器本机、不受设备准入限制
            // （用户 2026-12-07 定调）。只用来发起定向分发等起源动作。
            return Ok(None);
        }
        bail!("请在女娲客户端内登录：浏览器直连没有设备身份，登录被拒绝");
    }
    if me == ASSET_ANON_ID {
        bail!("1 号是系统占位账号，没有客户端登录权；资产报送请使用 asset 工具");
    }
    let blob = guid_text_to_blob(guid);
    let db = state.db.lock().unwrap();

    // ① 已确认入库：拥有人 / 被授权人 / 都不是
    let confirmed: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT id, owner, state FROM main.terminals WHERE machine_guid=?1",
            params![blob],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .ok();
    if let Some((terminal_id, owner, state_bits)) = confirmed {
        if state_bits & STATE_ABNORMAL != 0 {
            bail!("这台设备被标记为核实异常（terminal={}），请联系 IT 核实", to_wire(terminal_id));
        }
        if owner == me {
            return Ok(Some(DeviceCtx {
                guid: guid.to_string(),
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
                guid: guid.to_string(),
                terminal_id,
                owner,
                role: DeviceRole::Granted,
            }));
        }
        bail!(
            "这台设备属于 {}，未授权你使用；请设备拥有人在「设备授权」里把你加入名单",
            to_wire(owner)
        );
    }

    // ② 待确认暂存：允许登录（否则无法提交 IT 确认），只读 + 仅可提交
    let pending: Option<(i64, i64)> = db
        .query_row(
            "SELECT id, submitter FROM main.terminal_requests \
             WHERE machine_guid=?1 AND state IN (0,2)",
            params![blob],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    if let Some((terminal_id, submitter)) = pending {
        return Ok(Some(DeviceCtx {
            guid: guid.to_string(),
            terminal_id,
            owner: submitter,
            role: DeviceRole::Pending,
        }));
    }

    bail!("这台设备尚未登记：请先启动女娲完成设备采集，再由 IT 确认入库")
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
        device_id: ctx.guid.clone(),
        terminal_id: to_wire(ctx.terminal_id),
        owner_id: if unknown_owner {
            String::new()
        } else {
            to_wire(ctx.owner)
        },
        owner_name,
        role: ctx.role.as_str().to_string(),
        read_only: ctx.role != DeviceRole::Owner,
        // 设备维度可读范围：未确认设备什么都没（只能提交确认）。
        scopes: if ctx.role == DeviceRole::Pending || unknown_owner {
            Vec::new()
        } else {
            readable_scopes(state, ctx.owner).unwrap_or_default()
        },
    }
}

/// 某 principal 对某 scope 是否可读（与 `is_reader` 同源，但补齐「全体可读」语义）。
///
/// - `it`：按 `is_reader`（资源拥有人或 `block_readers` read 行）；
/// - `hr` / `identity`：登录即可读。读者表里从没有 read 行播种（只有 own=0），
///   历史口径就是全体可读——人事与身份副本本来就是全员可查的投影。
fn scope_readable(state: &AppState, scope: &str, principal: i64) -> Result<bool> {
    match scope {
        crate::api_resource::SCOPE_IT => {
            crate::api_resource::is_reader(state, scope, principal)
        }
        _ => Ok(true),
    }
}

/// 某个主体可读的 scope 清单（服务器只负责如实列出，判不判由调用方决定）。
/// 这个「调用方」是客户端：`Ready.read_scopes` 就是这份清单，客户端照它执行。
pub(crate) fn readable_scopes(state: &AppState, principal: i64) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for scope in [
        crate::api_resource::SCOPE_HR,
        crate::api_resource::SCOPE_IT,
        crate::api_resource::SCOPE_IDENTITY,
    ] {
        if scope_readable(state, scope, principal)? {
            out.push(scope.to_string());
        }
    }
    Ok(out)
}

/// 权限分工（用户 2026-12-07 定调，当日修正）：**服务器判设备，客户端只执行登录人权限**。
///
/// 服务器这一环只看「这台设备可不可读这个 scope」——即设备拥有人是否可读；
/// 登录人自己的读范围由 `Ready.read_scopes` 如实下发，客户端照单执行，
/// **双方不取交集**，服务器判无权限即拒、客户端收到拒绝就停。
/// 服务器不替人做业务判断，但设备边界必须守：给了谁机器，就等于给了那台机器
/// 所能承载的数据。
pub(crate) fn can_read_scope(state: &AppState, session: &Session, scope: &str) -> Result<bool> {
    // 权限分工（用户 2026-12-07 定调，当日修正）：**服务器判设备，客户端只执行登录人权限**。
    // 服务器这一环只看「这台设备可不可读这个 scope」——即设备拥有人是否可读；
    // 登录人自己的读范围由 `Ready.read_scopes` 如实下发，客户端照单执行，不取交集。
    // 服务器不替人做业务判断，但设备边界必须守：给了谁机器，就等于给了那台机器
    // 所能承载的数据。
    match session.current_device() {
        // 未确认设备只能提交确认，不参与读写。
        Some(d) if d.role == DeviceRole::Pending => Ok(false),
        Some(d) => scope_readable(state, scope, d.owner),
        // 无设备身份 = 盘古/服务器本机通道（库就在这台机器上），不设限。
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
        device_id: ctx.guid.clone(),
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
    if target == 0 || target == ASSET_ANON_ID {
        bail!("0 号（盘古）与 1 号（占位）不参与设备使用授权");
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
            bail!("用户 {} 不存在于身份库", to_wire(target));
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
            ctx.guid,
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

    use a11::model::BeijingTimeId;

    fn test_state(tag: &str) -> (AppState, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("a11_dev_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_identity.db");
        let mut ids = BeijingTimeId::new(0);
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
    fn add_terminal(state: &AppState, id: i64, owner: i64, guid: &str) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminals \
             (id,machine_guid,system_uuid,cpu,department,owner,owner_suffix,state,edit_mask,last_hello,audit) \
             VALUES (?1,?2,x'',0,0,?3,'',0,0,0,'[]')",
            params![id, guid_text_to_blob(guid), owner],
        )
        .unwrap();
    }

    /// 待确认暂存（握过手但 IT 还没确认）。
    fn add_pending(state: &AppState, id: i64, submitter: i64, guid: &str) {
        let db = state.db.lock().unwrap();
        db.execute(
            "INSERT INTO main.terminal_requests \
             (id,machine_guid,system_uuid,cpu,submitter,state,created_at) \
             VALUES (?1,?2,x'',0,?3,0,0)",
            params![id, guid_text_to_blob(guid), submitter],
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
        assert!(resolve_device(&st, a11::db::ASSET_ANON_ID, "").unwrap().is_none());
        // 一旦带设备身份，就是「在女娲里登录」，一律拒绝
        let e = resolve_device(&st, a11::db::ASSET_ANON_ID, "11111111-2222-3333-4444-555555555555")
            .unwrap_err();
        assert!(e.to_string().contains("占位"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn login_requires_device_for_real_users() {
        let (st, dir) = test_state("req");
        add_user(&st, 100, "张三");
        let e = resolve_device(&st, 100, "").unwrap_err();
        assert!(e.to_string().contains("女娲"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_device_can_login_but_readonly() {
        let (st, dir) = test_state("pending");
        add_user(&st, 100, "张三");
        let guid = "11111111-2222-3333-4444-555555555555";
        add_pending(&st, 5001, 100, guid);

        let ctx = resolve_device(&st, 100, guid).unwrap().expect("应有设备");
        assert_eq!(ctx.role, DeviceRole::Pending);
        assert_eq!(ctx.terminal_id, 5001);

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
        let guid = "11111111-2222-3333-4444-555555555555";
        add_terminal(&st, 5001, 100, guid);

        // 拥有人：完整写权
        let owner_ctx = resolve_device(&st, 100, guid).unwrap().expect("应有设备");
        assert_eq!(owner_ctx.role, DeviceRole::Owner);
        let s100 = session_of(&st, "100");
        s100.bind_device(owner_ctx);
        s100.require_writable().unwrap();

        // 未授权的人：登录被拒
        let e = resolve_device(&st, 200, guid).unwrap_err();
        assert!(e.to_string().contains("未授权"), "{e}");

        // 授权后：可登录；服务器不再替人拦写（权限分工：写由客户端按登录人判）
        grant_device_user(&st, &s100, "200").unwrap();
        let g = resolve_device(&st, 200, guid).unwrap().expect("应有设备");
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

        // 被授权人可以自行退出；退出后又被拒
        revoke_device_user(&st, &s200, "200").unwrap();
        assert!(resolve_device(&st, 200, guid).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_owner_can_grant() {
        let (st, dir) = test_state("grant_auth");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "李四");
        add_user(&st, 300, "王五");
        let guid = "11111111-2222-3333-4444-555555555555";
        add_terminal(&st, 5001, 100, guid);
        let s100 = session_of(&st, "100");
        s100.bind_device(resolve_device(&st, 100, guid).unwrap().unwrap());
        grant_device_user(&st, &s100, "200").unwrap();
        let g = resolve_device(&st, 200, guid).unwrap().unwrap();
        let s200 = session_of(&st, "200");
        s200.bind_device(g);
        let e = grant_device_user(&st, &s200, "300").unwrap_err();
        assert!(e.to_string().contains("拥有人"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 权限分工（2026-12-07，当日修正）：**服务器只判设备**——只看「设备拥有人可不可读」；
    /// 登录人自己的范围如实下发（`read_scopes`），客户端照单执行，双方不取交集。
    #[test]
    fn server_gates_device_only_user_side_goes_to_client() {
        let (st, dir) = test_state("device_gate");
        add_user(&st, 100, "张三");
        add_user(&st, 200, "IT");
        let guid = "11111111-2222-3333-4444-555555555555";
        add_terminal(&st, 5001, 200, guid);
        let s200 = session_of(&st, "200");
        s200.bind_device(resolve_device(&st, 200, guid).unwrap().unwrap());
        grant_device_user(&st, &s200, "100").unwrap();
        let g = resolve_device(&st, 100, guid).unwrap().unwrap();
        let s100 = session_of(&st, "100");
        s100.bind_device(g);

        // ① 双方都不是读者：设备维度不可读 → 服务器拒
        assert!(!can_read_scope(&st, &s100, crate::api_resource::SCOPE_IT).unwrap());

        // ② 只有「登录人本人」可读、设备拥有人不可读 → 服务器仍拒（守设备边界）
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO res.block_readers (scope,resource_id,principal_id,role) \
                 VALUES ('it',0,100,2)",
                [],
            )
            .unwrap();
        }
        assert!(!can_read_scope(&st, &s100, crate::api_resource::SCOPE_IT).unwrap());

        // ③ 只有「设备拥有人」可读、登录人不可读 → 服务器放行（人的过滤在客户端）
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "DELETE FROM res.block_readers WHERE scope='it' AND principal_id=100",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO res.block_readers (scope,resource_id,principal_id,role) \
                 VALUES ('it',0,200,2)",
                [],
            )
            .unwrap();
        }
        assert!(
            can_read_scope(&st, &s100, crate::api_resource::SCOPE_IT).unwrap(),
            "服务器只判设备：拥有人可读即放行"
        );
        // 客户端只看本人清单：他自己没有 it → 这个人不拉（设备能不能给是另一回事）。
        let mine = readable_scopes(&st, 100).unwrap();
        let dev = readable_scopes(&st, 200).unwrap();
        assert!(!mine.contains(&crate::api_resource::SCOPE_IT.to_string()));
        assert!(dev.contains(&crate::api_resource::SCOPE_IT.to_string()));

        // ④ 双方都可读：设备放行 + 本人清单也有 it
        {
            let db = st.db.lock().unwrap();
            db.execute(
                "INSERT INTO res.block_readers (scope,resource_id,principal_id,role) \
                 VALUES ('it',0,100,2)",
                [],
            )
            .unwrap();
        }
        assert!(can_read_scope(&st, &s100, crate::api_resource::SCOPE_IT).unwrap());
        assert!(readable_scopes(&st, 100)
            .unwrap()
            .contains(&crate::api_resource::SCOPE_IT.to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
