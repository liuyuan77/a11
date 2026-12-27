//! 拥有权移交模块（盘古工具，阶段二；定稿 5.1）。
//!
//! # 定位
//!
//! 0 号（PANGU）是万物起源——启动万物、并传承（移交）万物：
//! - **启动**：三类资源（hr / it / identity）初始 own 全挂 0 号（A11服务
//!   `api_resource::ensure_tables` / 本模块 [`ensure_block_readers`] 播种）；
//! - **传承**：移交模块把 own 从 0 号改到真实拥有人——
//!   资源调度中心 → 保存它的服务器（`Server:id`，[`IdKind::Server`] + time-id 生成）、
//!   HR → HR 拥有者账号（User + 设备绑权）、IT → IT管理员账号（与人事类似）。
//!
//! 移交是起源者的主动传承、不是放权；0 号始终是万物的起点与最终溯源。
//!
//! # 动作与审计
//!
//! - 动作本体：`UPDATE main.resources SET owner_id=新拥有人
//!   WHERE id=?（锚点 i64）`（只改锚点行，幂等防重）；
//! - 审计：`main.app_log` 写一条 `LogAudit`（source='transfer'），
//!   记录三类资源从 0 号到谁的移交结果——谁移交、何时可从 id 低 48 位还原。
//!
//! # 执行约束（不自动执行）
//!
//! - 只由盘古工具 `--transfer` 显式触发；移交前须停服（改 own 后写权校验
//!   口径随之切换：移交前 own=0 仅 0 号可写，移交后 `machine_guid → owner`
//!   校验对真实拥有者生效，见定稿第七章）；
//! - HR / IT 拥有人必须是 `users` 表已存在的账号，防止移交到不存在实体。

use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection};

use crate::db::PANGU_ID;
use crate::model::{
    IdKind, SystemTimeId, RESOURCE_ID_HR, RESOURCE_ID_INFO, RESOURCE_ID_IT,
    RESOURCE_ID_SCHEDULE,
};

/// 读者角色：read（投递名单，只读）。own 由 `resources.owner_id` 表达，不再写读者表。
pub const ROLE_READ: i64 = 2;

/// 一次移交的结果（三类资源的最终拥有人）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferReport {
    /// 资源调度中心的最终拥有人：新生成的 `Server:id`。
    pub server_id: i64,
    /// HR 资源的最终拥有人（HR 拥有者账号）。
    pub hr_owner: i64,
    /// IT 资源的最终拥有人（IT管理员账号）。
    pub it_owner: i64,
}

/// 幂等建读者表（盘古建表权；A11服务 `api_resource` 有同构实现）。
///
/// 去 scope 后 `block_readers` 只表达**投递名单**（read 行），主键
/// `(resource_id, principal_id)`；resource_id 为包级锚点完整 i64。
/// own 不再写这里——归属唯一真源是 `resources.owner_id`（见 [`transfer_own`]）。
pub fn ensure_block_readers(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS main.block_readers (\
             resource_id INTEGER NOT NULL,\
             principal_id INTEGER NOT NULL,\
             role INTEGER NOT NULL,\
             PRIMARY KEY (resource_id, principal_id)\
         );",
    )
    .context("创建读者表 main.block_readers 失败")?;
    Ok(())
}

/// 生成新的 `Server:id`（`IdKind::Server` + 当前时间毫秒）。
pub fn next_server_id(ids: &mut SystemTimeId) -> i64 {
    ids.next_id(IdKind::Server).as_i64()
}

/// 移交一份锚点资源的 own：PANGU（11 号）→ `new_owner`。返回受影响行数（恒为 1，成功时）。
///
/// 归属唯一真源是 `resources.owner_id`：`resources` 行 id 即锚点完整 i64
/// （开天时按 id=锚点写入），这里直接改它的 owner_id。
/// `resource_id` 必须是四个锚点之一，`new_owner` 非负校验。
pub fn transfer_own(conn: &Connection, resource_id: i64, new_owner: i64) -> Result<usize> {
    let label = match resource_id {
        x if x == RESOURCE_ID_SCHEDULE.as_i64() => "资源调度中心",
        x if x == RESOURCE_ID_HR.as_i64() => "人事资源",
        x if x == RESOURCE_ID_IT.as_i64() => "IT 资源",
        other => bail!("未知的锚点 resource_id={other}"),
    };
    if new_owner < 0 {
        bail!("移交目标拥有人 id 非法：{new_owner}");
    }
    // 幂等防重：只改仍由 PANGU 代持的行；已移交（owner≠PANGU）影响 0 行 → 报错。
    let updated = conn
        .execute(
            "UPDATE main.resources SET owner_id=?1, terminal_id=0 \
             WHERE id=?2 AND owner_id=?3",
            params![new_owner, resource_id, PANGU_ID],
        )
        .with_context(|| format!("移交 {label} own 失败"))?;
    if updated == 0 {
        bail!("{label}（id={resource_id}）无 own={PANGU_ID} 行：已移交过或锚点未开天");
    }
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
/// → identity→Server、hr→HR 拥有者、it→IT管理员 → 写审计。
///
/// 自持库（调度中心）兼容两阶段移交（2026-12-18）：服务器启动的第一层移交可能
/// 已把它归到本机 `Server:id`；此时**幂等跳过、绝不覆盖**，报告沿用库里已有的
/// Server:id。HR / IT 属第二层权限移交，开天后仍归 PANGU，必须交成功；重复移交
/// 会因"无 own=11 行"报错而安全停止（见 [`transfer_own`]）。
pub fn transfer_all(
    conn: &Connection,
    ids: &mut SystemTimeId,
    hr_owner: i64,
    it_owner: i64,
) -> Result<TransferReport> {
    ensure_block_readers(conn)?;
    require_user(conn, hr_owner, "HR")?;
    require_user(conn, it_owner, "IT")?;

    let fresh_server_id = next_server_id(ids);
    let sched = RESOURCE_ID_SCHEDULE.as_i64();
    // 第一层（服务器启动）已交则跳过；仍是 PANGU 才在此处交到新 Server:id。
    if current_owner(conn, sched)? == PANGU_ID {
        transfer_own(conn, sched, fresh_server_id)
            .with_context(|| format!("资源调度中心移交到 Server:{fresh_server_id} 失败"))?;
    }
    let server_id = current_owner(conn, sched)?;
    transfer_own(conn, RESOURCE_ID_HR.as_i64(), hr_owner)
        .with_context(|| format!("HR 移交到 {hr_owner} 失败"))?;
    transfer_own(conn, RESOURCE_ID_IT.as_i64(), it_owner)
        .with_context(|| format!("IT 移交到 {it_owner} 失败"))?;

    write_transfer_audit(conn, &TransferReport { server_id, hr_owner, it_owner })?;
    Ok(TransferReport { server_id, hr_owner, it_owner })
}

/// 读回某锚点资源的当前 own（`resources.owner_id`，PANGU_ID = 仍是初始代持）。
pub fn current_owner(conn: &Connection, resource_id: i64) -> Result<i64> {
    let n: i64 = conn
        .query_row(
            "SELECT owner_id FROM main.resources WHERE id=?1",
            params![resource_id],
            |r| r.get(0),
        )
        .with_context(|| format!("读取锚点 {resource_id} 归属失败"))?;
    Ok(n)
}

/// 一次「服务器启动移交」的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoverReport {
    /// 本机 Server:id
    pub server_id: i64,
    /// 本次真正从 PANGU 改到 server_id 的锚点 id
    pub moved: Vec<i64>,
    /// 已是 server_id、无需改动的锚点 id
    pub unchanged: Vec<i64>,
}

/// 服务器启动时的第一层移交（软件层面，2026-12-18 定调）。
///
/// 把「归A11服务管」的自持库（资源调度中心 `RESOURCE_ID_SCHEDULE`、信息中心
/// `RESOURCE_ID_INFO`）从 PANGU(11) 归到本机 `Server:id`。这是**盘古多重身份的
/// 简化版移交**：随 server 启动发生，不套完整六步/双边确认，目标为服务器故免受理
/// （见《资源移交规则.md》§2.5 / §2.7）。
///
/// 幂等：已是 `server_id` 的资源不动；仍由 PANGU 代持的才改；归了第三方的报错，
/// 防止覆盖后续（或人工）的移交结果。HR / IT **不在本函数范围**——它们第一层归
/// PANGU 用户（开天时 owner 已是 11，数据无需改动），第二层由 PANGU 用户走正常
/// 双边确认移交给 HR 拥有者 / IT 管理员（见 [`transfer_all`]）。
pub fn handover_server_part(conn: &Connection, server_id: i64) -> Result<HandoverReport> {
    if server_id <= 0 {
        bail!("服务器 principal id 非法：{server_id}");
    }
    let mut rep = HandoverReport {
        server_id,
        moved: vec![],
        unchanged: vec![],
    };
    for (rid, label) in [
        (RESOURCE_ID_SCHEDULE.as_i64(), "资源调度中心"),
        (RESOURCE_ID_INFO.as_i64(), "信息中心"),
    ] {
        let cur = current_owner(conn, rid)?;
        if cur == server_id {
            rep.unchanged.push(rid);
            continue;
        }
        if cur != PANGU_ID {
            bail!(
                "{label}（id={rid}）当前 owner={cur}，既非 PANGU({PANGU_ID}) 也非本机 Server:{server_id}，拒绝启动移交（防覆盖已移交资源）"
            );
        }
        conn.execute(
            "UPDATE main.resources SET owner_id=?1 WHERE id=?2 AND owner_id=?3",
            params![server_id, rid, PANGU_ID],
        )
        .with_context(|| format!("{label} 启动移交到 Server:{server_id} 失败"))?;
        rep.moved.push(rid);
    }
    if !rep.moved.is_empty() {
        write_server_handover_audit(conn, &rep)?;
    }
    Ok(rep)
}

/// 服务器启动移交审计：`main.app_log` 写一条 `LogAudit`。
fn write_server_handover_audit(conn: &Connection, rep: &HandoverReport) -> Result<()> {
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(IdKind::LogAudit).as_i64();
    let detail = format!(
        "服务器启动第一层移交（软件层面）：自持库资源调度中心/信息中心由 PANGU 归本机 Server:{}",
        rep.server_id
    );
    conn.execute(
        "INSERT INTO main.app_log(id,level,source,event,subject,detail) \
         VALUES (?1,'AUDIT','transfer','server_part_handover','server',?2)",
        params![id, detail],
    )
    .context("写服务器启动移交审计失败")?;
    Ok(())
}

/// 移交审计：`main.app_log` 写一条 `LogAudit`（id 低 48 位即移交时间）。
fn write_transfer_audit(conn: &Connection, rep: &TransferReport) -> Result<()> {
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(IdKind::LogAudit).as_i64();
    let detail = format!(
        "盘古移交模块：own 从 PANGU 传承——资源调度中心→Server:{}、HR→{}、IT→{}",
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
        // a11_it.db 是盘古本地 IT 源库（抓本机设备），会建；但不移交服务器，
        // 故A11服务 open_db_at 不挂 res，transfer 也只在中心库 main 上改归属。
        assert!(resource_db_path(&tmp.path()).exists(), "盘古应建 a11_it.db");

        let mut ids = SystemTimeId::new(0);
        let rep = transfer_all(&conn, &mut ids, 101, 102).unwrap();

        // Server:id 的 kind 必须是 Server（高 14 位 = 0x0010）。
        assert_eq!(((rep.server_id >> 48) & 0x3FFF) as u16, 0x0010);
        // 三类 own 都不再是 0 号。
        assert_eq!(current_owner(&conn, RESOURCE_ID_SCHEDULE.as_i64()).unwrap(), rep.server_id);
        assert_eq!(current_owner(&conn, RESOURCE_ID_HR.as_i64()).unwrap(), 101);
        assert_eq!(current_owner(&conn, RESOURCE_ID_IT.as_i64()).unwrap(), 102);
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
        // 第二次移交：调度中心 owner 已非 0 号，必须报错而非静默覆盖。
        let err = transfer_all(&conn, &mut ids, 101, 102).unwrap_err();
        assert!(
            format!("{err:#}").contains("无 own=11 行"),
            "应报无 own=11 行：{err:#}"
        );
        // 首次结果未被第二次破坏。
        assert_eq!(current_owner(&conn, RESOURCE_ID_HR.as_i64()).unwrap(), 101);
    }

    #[test]
    fn transfer_rejects_unknown_scope_and_missing_user() {
        let tmp = TempDb::new("guard");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        let mut ids = SystemTimeId::new(0);
        // 未知锚点。
        let e = transfer_own(&conn, 999999, 1).unwrap_err();
        assert!(e.to_string().contains("未知"), "{e:#}");
        // 拥有人账号不存在（HR 目标 users.id=999 未建）。
        let e2 = transfer_all(&conn, &mut ids, 999, 102).unwrap_err();
        assert!(e2.to_string().contains("不存在"), "{e2:#}");
        // 拥有人 id 非法。
        let e3 = transfer_own(&conn, RESOURCE_ID_IT.as_i64(), -1).unwrap_err();
        assert!(e3.to_string().contains("非法"), "{e3:#}");
        // 失败路径未污染：调度中心仍由 PANGU 代持（require_user 在生成 Server:id 前中止）。
        assert_eq!(current_owner(&conn, RESOURCE_ID_SCHEDULE.as_i64()).unwrap(), PANGU_ID);
    }

    #[test]
    fn transfer_all_after_server_boot_keeps_existing_server_id_and_moves_hr_it() {
        let tmp = TempDb::new("twolevel");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        let mut ids = SystemTimeId::new(0);

        // 第一层：服务器启动自持库归 Server:id。
        let boot_sid = 0x0010_i64 << 48 | 777;
        handover_server_part(&conn, boot_sid).unwrap();
        // 第二层：PANGU 用户把 HR / IT 移交给真实拥有者。
        let rep = transfer_all(&conn, &mut ids, 101, 102).unwrap();

        assert_eq!(rep.server_id, boot_sid, "应沿用第一层已有的 Server:id，不重复生成");
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_SCHEDULE.as_i64()).unwrap(),
            boot_sid
        );
        assert_eq!(current_owner(&conn, RESOURCE_ID_HR.as_i64()).unwrap(), 101);
        assert_eq!(current_owner(&conn, RESOURCE_ID_IT.as_i64()).unwrap(), 102);
    }

    #[test]
    fn server_boot_handover_moves_only_self_held_and_is_idempotent() {
        let tmp = TempDb::new("boot");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        let server_id: i64 = 0x0010_i64 << 48 | 12345; // IdKind::Server

        // 首次启动：自持库（调度中心 + 信息中心）归 Server，HR/IT 保持 PANGU。
        let rep = handover_server_part(&conn, server_id).unwrap();
        assert_eq!(rep.moved.len(), 2, "应移交两个自持库：{rep:?}");
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_SCHEDULE.as_i64()).unwrap(),
            server_id
        );
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_INFO.as_i64()).unwrap(),
            server_id
        );
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_HR.as_i64()).unwrap(),
            PANGU_ID,
            "HR 属A11桌面侧，第一层不得改"
        );
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_IT.as_i64()).unwrap(),
            PANGU_ID,
            "IT 属A11桌面侧，第一层不得改"
        );

        // 二次启动：幂等，无改动。
        let rep2 = handover_server_part(&conn, server_id).unwrap();
        assert!(rep2.moved.is_empty(), "重启不应重复移交：{rep2:?}");
        assert_eq!(rep2.unchanged.len(), 2);
    }

    #[test]
    fn server_boot_handover_refuses_to_overwrite_third_party_owner() {
        let tmp = TempDb::new("bootguard");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        // 模拟调度中心已被第二层权限移交到真实拥有者（非 PANGU、非 Server）。
        conn.execute(
            "UPDATE main.resources SET owner_id=?1 WHERE id=?2",
            params![101_i64, RESOURCE_ID_SCHEDULE.as_i64()],
        )
        .unwrap();
        let err = handover_server_part(&conn, 0x0010_i64 << 48 | 999).unwrap_err();
        assert!(
            format!("{err:#}").contains("拒绝启动移交"),
            "应拒覆盖第三方 owner：{err:#}"
        );
        // 未污染：信息中心仍 PANGU（批量在第一个锚点即中止）。
        assert_eq!(
            current_owner(&conn, RESOURCE_ID_INFO.as_i64()).unwrap(),
            PANGU_ID
        );
    }

    #[test]
    fn ensure_block_readers_is_idempotent() {
        let tmp = TempDb::new("seed");
        let conn = crate::db::open_db_at(&tmp.path()).unwrap();
        ensure_block_readers(&conn).unwrap();
        ensure_block_readers(&conn).unwrap(); // 二次建表幂等
        // 去 scope 后读者表只存 read 投递行，own 由 resources.owner_id 表达，故初始为空。
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM main.block_readers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "读者表初始无 own 行，实际 {n}");
        // 四个锚点资源行由开天播种，owner 全为 0（盘古代持）。
        for id in [
            crate::model::RESOURCE_ID_INFO.as_i64(),
            RESOURCE_ID_SCHEDULE.as_i64(),
            RESOURCE_ID_HR.as_i64(),
            RESOURCE_ID_IT.as_i64(),
        ] {
            let owner: i64 = conn
                .query_row("SELECT owner_id FROM main.resources WHERE id=?1", params![id], |r| r.get(0))
                .unwrap();
            assert_eq!(owner, PANGU_ID, "锚点 {id} 初始 owner 应为 PANGU");
        }
    }
}
