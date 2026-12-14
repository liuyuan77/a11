//! 拥有权移交模块（盘古工具，阶段二；定稿 5.1）。
//!
//! # 定位
//!
//! 0 号（PANGU）是万物起源——启动万物、并传承（移交）万物：
//! - **启动**：三类资源（hr / it / identity）初始 own 全挂 0 号（服务端
//!   `api_resource::ensure_tables` / 本模块 [`ensure_block_readers`] 播种）；
//! - **传承**：移交模块把 own 从 0 号改到真实拥有人——
//!   身份库 → 保存它的服务器（`Server:id`，[`IdKind::Server`] + time-id 生成）、
//!   HR → HR 拥有者账号（User + 设备绑权）、IT → IT管理员账号（与人事类似）。
//!
//! 移交是起源者的主动传承、不是放权；0 号始终是万物的起点与最终溯源。
//!
//! # 动作与审计
//!
//! - 动作本体：`UPDATE main.block_readers SET principal_id=新拥有人
//!   WHERE scope=? AND role=own AND principal_id=0`（只改初始行，幂等防重）；
//! - 审计：`main.app_log` 写一条 `LogAudit`（source='transfer'），
//!   记录三类资源从 0 号到谁的移交结果——谁移交、何时可从 id 低 48 位还原。
//!
//! # 执行约束（不自动执行）
//!
//! - 只由盘古工具 `--transfer` 显式触发；移交前须停服（改 own 后写权校验
//!   口径随之切换：移交前 own=0 仅 0 号可写，移交后 `device_id → owner`
//!   校验对真实拥有者生效，见定稿第七章）；
//! - HR / IT 拥有人必须是 `users` 表已存在的账号，防止移交到不存在实体。

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

use crate::model::{SystemTimeId, IdKind};

/// 资源大类（与资源库 `block_readers.scope` 同口径）。
pub const SCOPE_HR: &str = "hr";
pub const SCOPE_IT: &str = "it";
pub const SCOPE_IDENTITY: &str = "identity";

/// 读者角色：own（拥有 / 写 / 合并）。
pub const ROLE_OWN: i64 = 1;

/// 一次移交的结果（三类资源的最终拥有人）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferReport {
    /// 身份库的最终拥有人：新生成的 `Server:id`。
    pub server_id: i64,
    /// HR 资源的最终拥有人（HR 拥有者账号）。
    pub hr_owner: i64,
    /// IT 资源的最终拥有人（IT管理员账号）。
    pub it_owner: i64,
}

/// 幂等建读者表 + 初始化三类 own=0（盘古建表权；服务端 `api_resource` 有同构实现）。
///
/// 仅当某 scope **从未有过 own 行**时才播种 0 号——已移交后（own 已改到真实
/// 拥有人）不得重置回 0 号，否则移交会被静默作废（`INSERT OR IGNORE` 在
/// 主键含 principal_id 时挡不住"own=0 复活"，必须先查后插）。
pub fn ensure_block_readers(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS main.block_readers (\
             scope TEXT NOT NULL,\
             resource_id INTEGER NOT NULL,\
             principal_id INTEGER NOT NULL,\
             role INTEGER NOT NULL,\
             PRIMARY KEY (scope, resource_id, principal_id)\
         );",
    )
    .context("创建读者表 main.block_readers 失败")?;
    for scope in [SCOPE_HR, SCOPE_IT, SCOPE_IDENTITY] {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.block_readers \
             WHERE scope=?1 AND resource_id=0 AND role=?2",
            params![scope, ROLE_OWN],
            |r| r.get(0),
        )?;
        if n == 0 {
            conn.execute(
                "INSERT INTO main.block_readers \
                 (scope, resource_id, principal_id, role) VALUES (?1, 0, 0, ?2)",
                params![scope, ROLE_OWN],
            )
            .with_context(|| format!("播种 {scope} 初始 own=0 失败"))?;
        }
    }
    Ok(())
}

/// 生成新的 `Server:id`（`IdKind::Server` + 当前时间毫秒）。
pub fn next_server_id(ids: &mut SystemTimeId) -> i64 {
    ids.next_id(IdKind::Server).as_i64()
}

/// 移交一个 scope 的 own：0 号 → `new_owner`。返回受影响行数（恒为 1，成功时）。
///
/// 无 own=0 行时报错——已移交过（幂等防重）或从未播种（先调
/// [`ensure_block_readers`]）。`scope` 白名单校验，`new_owner` 非负校验。
pub fn transfer_own(conn: &Connection, scope: &str, new_owner: i64) -> Result<usize> {
    match scope {
        SCOPE_HR | SCOPE_IT | SCOPE_IDENTITY => {}
        other => bail!("未知的资源大类 scope={other}（应为 hr / it / identity）"),
    }
    if new_owner < 0 {
        bail!("移交目标拥有人 id 非法：{new_owner}");
    }
    let updated = conn
        .execute(
            "UPDATE main.block_readers SET principal_id=?1 \
             WHERE scope=?2 AND role=?3 AND principal_id=0",
            params![new_owner, scope, ROLE_OWN],
        )
        .with_context(|| format!("移交 {scope} own 失败"))?;
    if updated == 0 {
        bail!("scope={scope} 无 own=0 行：已移交过或未播种");
    }
    // 资源表是归属的唯一真源：已建处（服务端建过 scope 资源）跟着改，
    // 未建处影响 0 行——服务端首次 ensure 时会以 own 行为准登记 owner。
    let code = format!("res_{scope}");
    conn.execute(
        "UPDATE main.resources SET owner_id=?1, terminal_id=0 \
         WHERE ref_id=0 AND kind_id IN (SELECT id FROM main.resource_types WHERE code=?2)",
        params![new_owner, code],
    )
    .with_context(|| format!("同步 {code} 资源归属失败"))?;
    Ok(updated)
}

/// 校验移交目标账号存在于 `users`（HR / IT 拥有人必须是真实账号；Server:id 除外）。
fn require_user(conn: &Connection, uid: i64, label: &str) -> Result<()> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE id=?1",
        params![uid],
        |r| r.get(0),
    )?;
    if n == 0 {
        bail!("{label} 拥有人账号不存在：users.id={uid}（请先在人事库建号）");
    }
    Ok(())
}

/// 一次完成三类资源的移交（盘古工具 `--transfer` 入口）。
///
/// 顺序：建读者表（幂等）→ 校验 HR/IT 拥有人账号存在 → 生成 `Server:id`
/// → identity→Server、hr→HR 拥有者、it→IT管理员 → 写审计。任一步失败即中止
/// （未加事务包裹的 UPDATE 各自生效，但 own 行只改一次、重跑会因"无 own=0 行"
/// 报错而安全停止，不会重复移交）。
pub fn transfer_all(
    conn: &Connection,
    ids: &mut SystemTimeId,
    hr_owner: i64,
    it_owner: i64,
) -> Result<TransferReport> {
    ensure_block_readers(conn)?;
    require_user(conn, hr_owner, "HR")?;
    require_user(conn, it_owner, "IT")?;

    let server_id = next_server_id(ids);
    transfer_own(conn, SCOPE_IDENTITY, server_id)
        .with_context(|| format!("身份库移交到 Server:{server_id} 失败"))?;
    transfer_own(conn, SCOPE_HR, hr_owner)
        .with_context(|| format!("HR 移交到 {hr_owner} 失败"))?;
    transfer_own(conn, SCOPE_IT, it_owner)
        .with_context(|| format!("IT 移交到 {it_owner} 失败"))?;

    write_transfer_audit(conn, &TransferReport { server_id, hr_owner, it_owner })?;
    Ok(TransferReport { server_id, hr_owner, it_owner })
}

/// 读回某 scope 的当前 own（0 = 仍是初始代持）。
pub fn current_owner(conn: &Connection, scope: &str) -> Result<i64> {
    let n: i64 = conn
        .query_row(
            "SELECT principal_id FROM main.block_readers \
             WHERE scope=?1 AND role=?2 AND resource_id=0",
            params![scope, ROLE_OWN],
            |r| r.get(0),
        )
        .with_context(|| format!("读取 {scope} own 失败"))?;
    Ok(n)
}

/// 移交审计：`main.app_log` 写一条 `LogAudit`（id 低 48 位即移交时间）。
fn write_transfer_audit(conn: &Connection, rep: &TransferReport) -> Result<()> {
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(IdKind::LogAudit).as_i64();
    let detail = format!(
        "盘古移交模块：own 从 0 号传承——身份库→Server:{}、HR→{}、IT→{}",
        rep.server_id, rep.hr_owner, rep.it_owner
    );
    conn.execute(
        "INSERT INTO main.app_log(id,level,source,event,subject,detail) \
         VALUES (?1,'AUDIT','transfer','ownership_transfer','pangu',?2)",
        params![id, detail],
    )
    .context("写移交审计失败")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{create_db_at, resource_db_path};
    use std::path::PathBuf;

    /// 临时目录下的完整盘古库（full 版），用完即删。
    struct TempDb(PathBuf);
    impl TempDb {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "a11_transfer_test_{tag}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("a11_center.db");
            let mut ids = SystemTimeId::new(0);
            let conn = create_db_at(db.to_string_lossy().as_ref(), &mut ids).unwrap();
            // 造两个真实拥有人账号（移交目标必须 users.id 存在）。
            conn.execute(
                "INSERT INTO users (id,password,name) VALUES (101,'x','hr-owner')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO users (id,password,name) VALUES (102,'x','it-admin')",
                [],
            )
            .unwrap();
            Self(dir)
        }
        fn path(&self) -> String {
            self.0.join("a11_center.db").to_string_lossy().to_string()
        }
    }
    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn transfer_all_moves_own_off_pangu_and_audits() {
        let tmp = TempDb::new("all");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        // IT 台账副本已并入中心 main，不再有独立 a11_it.db 文件。
        assert!(!resource_db_path(&tmp.path()).exists(), "不应再建 a11_it.db");

        let mut ids = SystemTimeId::new(0);
        let rep = transfer_all(&conn, &mut ids, 101, 102).unwrap();

        // Server:id 的 kind 必须是 Server（高 14 位 = 0x0010）。
        assert_eq!(((rep.server_id >> 48) & 0x3FFF) as u16, 0x0010);
        // 三类 own 都不再是 0 号。
        assert_eq!(current_owner(&conn, SCOPE_IDENTITY).unwrap(), rep.server_id);
        assert_eq!(current_owner(&conn, SCOPE_HR).unwrap(), 101);
        assert_eq!(current_owner(&conn, SCOPE_IT).unwrap(), 102);
        // 审计落 app_log（source='transfer'）。
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM main.app_log WHERE source='transfer' \
                 AND event='ownership_transfer'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "应有一条移交审计");
    }

    #[test]
    fn transfer_is_idempotent_guarded() {
        let tmp = TempDb::new("once");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        let mut ids = SystemTimeId::new(0);
        transfer_all(&conn, &mut ids, 101, 102).unwrap();
        // 第二次移交：own=0 行已不在，必须报错而非静默覆盖。
        let err = transfer_all(&conn, &mut ids, 101, 102).unwrap_err();
        assert!(
            format!("{err:#}").contains("无 own=0 行"),
            "应报无 own=0 行：{err:#}"
        );
        // 首次结果未被第二次破坏。
        assert_eq!(current_owner(&conn, SCOPE_HR).unwrap(), 101);
    }

    #[test]
    fn transfer_rejects_unknown_scope_and_missing_user() {
        let tmp = TempDb::new("guard");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        let mut ids = SystemTimeId::new(0);
        // 未知 scope。
        let e = transfer_own(&conn, "msg", 1).unwrap_err();
        assert!(e.to_string().contains("未知"), "{e:#}");
        // 拥有人账号不存在（HR 目标 users.id=999 未建）。
        let e2 = transfer_all(&conn, &mut ids, 999, 102).unwrap_err();
        assert!(e2.to_string().contains("不存在"), "{e2:#}");
        // 拥有人 id 非法。
        let e3 = transfer_own(&conn, SCOPE_IT, -1).unwrap_err();
        assert!(e3.to_string().contains("非法"), "{e3:#}");
        // 失败路径未污染：identity 未被移交（require_user 在生成 Server:id 前中止）。
        assert_eq!(current_owner(&conn, SCOPE_IDENTITY).unwrap(), 0);
    }

    #[test]
    fn ensure_block_readers_is_idempotent() {
        let tmp = TempDb::new("seed");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        ensure_block_readers(&conn).unwrap();
        ensure_block_readers(&conn).unwrap(); // 二次播种不重复、不覆盖
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM main.block_readers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 3, "恰好三类资源各一行 own=0，实际 {n}");
    }
}
