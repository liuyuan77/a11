//! 数据库层：资源调度中心/消息库/资源库结构、建库（仅盘古）、开库校验（A11服务）、工号登录查找。
//!
//! - 所有主键都是领域 `Id`（kind + time 位编码），数据库以 INTEGER 存储。
//! - **建库能力只在盘古工具**（[`create_db_at`]：建表 + 注入 PANGU；终端表只存真实设备）；
//!   A11服务只调 [`open_db`]（打开既有库并校验结构，不新建、不迁移、不注入），
//!   避免任何"A11服务自动生成身份"的逻辑形成后门（2026-11-29 定调）。
//! - 盘古建库单连接 ATTACH：`main` = 资源调度中心（人/部门/设备 + app_log + 资源模型），
//!   `hr` = 人事源库，`info` = 信息中心，`chain` = 增量链，`flow` = 独立流程库，
//!   `res` = IT 源库 a11_it.db（完整 terminals + macs/disks，盘古抓本机设备写这里）。
//!   会话库 `msg`（a11_message.db）已于 2026-12-18 废除：正文改由流程库在途流转；
//!   聊天群即部门（`departments` + `department_members`）、好友即员工（`users`），
//!   不设独立 principal 表（groups/relations 一并废除）。
//!   `hr` / `res` 只在盘古建库时挂；A11服务 `open_db_at` 两者都不挂——铁律：服务与用户是两个
//!   独立单元、库不公用，HR/IT 源库属用户侧可移交资源，A11服务只从 chain 投影，不读本地源库。
//!   A11服务日志接续盘古的第一条审计，共用 main.app_log；app_log SQL 一律显式 `main.` 限定。
//! - 所有建表 SQL 的唯一真源在 [`crate::schema`]；本模块只负责建库/开库/校验/查询逻辑。
//! - 开发初期无历史包袱：不做旧库迁移/补列，结构不符直接报错，由盘古重建。

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OpenFlags};

use crate::model::SystemTimeId;

// 结构定义已收敛到 crate::schema（唯一真源），此处重新导出保持既有引用路径。
pub use crate::schema::*;

use crate::util::{hash_password, to_wire};

/// 资源调度中心默认路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）。
/// 架构定调（2026-12-14）：资源调度中心（原权限中心），拥有者=服务器。
/// 它是**派生副本**：users/departments/terminals(瘦身) 从人事库与 IT 库投影生成，
/// 同时承载资源/流程/资源—用户授权表（原资源管理源已并入，不再单列第四源）。
/// 常量名 DB_PATH 保留兼容（全代码库唯一引用入口），文件名改为 a11_center.db。
pub const DB_PATH: &str = "a11_center.db";
/// 人事源库（拥有者=人事，本地保存）：花名册人员/组织 + hr_* 档案表 + 派生视图。
/// A11服务 `hr` 别名只读投影；写权在人事本地，改保存产出增量上传服务器。
pub const HR_DB_FILE: &str = "a11_hr.db";
/// IT 源库（拥有者=IT，本地保存）：完整 terminals + 资产附表 + 增量链/读者表。
/// A11服务 `res` 别名指向本文件，资源侧既有 SQL（`res.*`）无需改写。
pub const IT_DB_FILE: &str = "a11_it.db";
/// 兼容旧常量名（源码内多处引用）；文件名已改为 IT 库。
pub const RESOURCE_DB_FILE: &str = IT_DB_FILE;
/// 已废除的会话库文件名（2026-12-18）：仅用于识别/提示旧库，不再建库或 ATTACH。
/// 群=部门、好友=员工，正文走流程库，中心库不放聊天正文与独立组表。
pub const MESSAGE_DB_FILE: &str = "a11_message.db";
/// 信息中心源库（拥有者=信息中心，别名 `info`）：app_log 从这里产生。
/// 架构定调（2026-12-14）：原"日志源 a11_log.db"改名信息中心 a11_info.db。
pub const INFO_DB_FILE: &str = "a11_info.db";
/// 兼容旧名（源码内引用），值已改为信息中心库。
pub const LOG_DB_FILE: &str = INFO_DB_FILE;
/// 增量链库（服务器拥有，别名 `chain`）：单表 deltas（resource_id 锚点分区），
/// 从 0 id 到现在的全部增量；既是同步通道也是服务器备份数据（不另做备份）。
pub const CHAIN_DB_FILE: &str = "a11_chain.db";
/// 流程库（服务器拥有，别名 `flow`）：流程单 `flows`（5 列，owner_id+id 完整 id）
/// + 本层目标表 `flow_targets`（1 对 1 / 1 对多）+ 回程表 `flow_returns`（返发起人的消息，全量包），
/// 见 [`crate::schema::FLOW_SCHEMA`]。
/// 过渡期调度库 `main` 内旧的 12 列 `flows` / `flow_steps` 原状保留给老代码读写，
/// 老代码全部下线后移除——两轨并存，不双写、不迁移。
pub const FLOW_DB_FILE: &str = "a11_flow.db";
/// 运行日志表名（第一批仍在中心 main 有运行副本；真源为 info 库，下一批迁 SQL）。
pub const APP_LOG_TABLE: &str = "app_log";
/// 创世种子（见 PANGU 设计文档）：只以 id 识别，只在盘古建库时注入。
/// 2026-12-17 由 0 改为 11：裸 0 让给"无资源"哨兵，PANGU 的聊天资源
/// （人 id 换 kind → Resource:11）也不再与固定锚点 1/2/3/4 相邻。
pub const PANGU_ID: i64 = 11;
/// 创世账号 PANGU 的初始口令（建库播种与盘古上传登录共用同一真源）。
pub const PANGU_INITIAL_PASSWORD: &str = "admin123";

/// 资产工具匿名用户（id=1）：资产工具上传数据的专用账号，密码固定 "1"。
/// 这是"匿名用户"的具象化——不需要真人员工身份，仅用于把本机采集数据交给 IT 确认；
/// 与 11 号（盘古，万物起源）的创世/救世写权分开（见定稿说明决定项 14）。
pub const ASSET_ANON_ID: i64 = 1;
/// 资产工具匿名用户初始密码（固定弱口令，专用于匿名上传，非个人账号）。
pub const ASSET_ANON_PASSWORD: &str = "1";

/// 资源调度中心实际路径：环境变量 `A11_DB` 优先，否则当前目录默认文件。
///
/// 管理口「资源调度中心阅读」与 [`open_db`] 共用同一解析入口，确保页面展示的路径
/// 就是A11服务真正打开的那个文件（避免两处各写一遍逻辑导致展示与实际不一致）。
pub fn identity_db_path() -> String {
    std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string())
}

/// 由中心库路径推导同目录分库文件（固定文件名，不另设环境变量）。
/// 公开给管理口展示实际路径；推导规则仍只此一份。
fn sibling_db_path(identity_path: &str, file: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(identity_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file),
        _ => std::path::PathBuf::from(file),
    }
}

/// 独立资源区根目录：安装目录（中心库所在目录）同级的 `<安装目录名>-resources`。
/// IT/HR 是可移交资源，与A11服务文件分离存放；每个安装实例各自独立、可整体拷贝移交。
/// 例：安装目录 `D:\Program Files\a11` → 资源区 `D:\Program Files\a11-resources`。
fn resources_root(identity_path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(identity_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => resources_root_of_dir(parent),
        _ => std::path::PathBuf::from("a11-resources"),
    }
}

/// 由「安装目录」推导同级资源区根 `<安装目录名>-resources`：`<dir>/..` 下的 `<dirname>-resources`。
/// 公开给客户端（nvwa 等）按同一规则定位资源区——路径真源只此一份，A11服务从中心库路径推导、
/// 客户端从 exe 所在安装目录推导，结果一致。例：`D:\Program Files\a11` → `D:\Program Files\a11-resources`。
pub fn resources_root_of_dir(dir: &std::path::Path) -> std::path::PathBuf {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "a11".to_string());
    let grand = dir.parent().unwrap_or(std::path::Path::new("."));
    grand.join(format!("{name}-resources"))
}

/// 由中心库路径推导独立资源区的分库文件：`a11-resources/it/a11_it.db`、`.../hr/a11_hr.db`。
fn resource_area_path(identity_path: &str, dir: &str, file: &str) -> std::path::PathBuf {
    resources_root(identity_path).join(dir).join(file)
}

/// 会话库路径 = 中心库同目录 `a11_message.db`。
pub fn message_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, MESSAGE_DB_FILE)
}

/// IT 源库路径 = 独立资源区 `a11-resources/it/a11_it.db`（盘古本地 IT 资源，可移交）。
pub fn resource_db_path(identity_path: &str) -> std::path::PathBuf {
    resource_area_path(identity_path, "it", IT_DB_FILE)
}

/// 按「安装目录」直接推导 IT 源库路径：`resources_root_of_dir(install_dir)/it/a11_it.db`。
/// 服务/终端分离部署时，IT 源库跟终端目录走——A11桌面从自身 exe 所在目录反推资源区，
/// 两侧用同一规则（resources_root_of_dir）定位，结果一致。
pub fn resource_db_path_of_dir(install_dir: &std::path::Path) -> std::path::PathBuf {
    resources_root_of_dir(install_dir).join("it").join(IT_DB_FILE)
}

/// 人事源库路径 = 独立资源区 `a11-resources/hr/a11_hr.db`（可移交）。
pub fn hr_db_path(identity_path: &str) -> std::path::PathBuf {
    resource_area_path(identity_path, "hr", HR_DB_FILE)
}

/// 按「安装目录」直接推导 HR 源库路径：`resources_root_of_dir(install_dir)/hr/a11_hr.db`。
/// 服务/终端分离部署时，HR 源库跟终端目录走——与 IT 源库同一规则（resources_root_of_dir），
/// A11桌面/盘古从终端目录反推资源区，两侧定位一致。
pub fn hr_db_path_of_dir(install_dir: &std::path::Path) -> std::path::PathBuf {
    resources_root_of_dir(install_dir).join("hr").join(HR_DB_FILE)
}

/// 信息中心源库路径 = 中心库同目录 `a11_info.db`（A11服务 `info` 别名）。
pub fn info_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, INFO_DB_FILE)
}

/// 兼容旧名（源码内引用），实际指向信息中心源库。
pub fn log_db_path(identity_path: &str) -> std::path::PathBuf {
    info_db_path(identity_path)
}

/// 增量链库路径 = 中心库同目录 `a11_chain.db`（A11服务 `chain` 别名）。
pub fn chain_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, CHAIN_DB_FILE)
}

/// 流程库路径 = 中心库同目录 `a11_flow.db`（A11服务 `flow` 别名）。
pub fn flow_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, FLOW_DB_FILE)
}

/// 统计指定 schema（main / msg / res）里的表数量。schema 只传内部常量，无注入风险。
fn count_table(conn: &Connection, schema: &str, table: &str) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM {schema}.sqlite_master WHERE type='table' AND name=?1"
    );
    Ok(conn.query_row(&sql, params![table], |r| r.get(0))?)
}

// ============================================================
// 独立表读写：MAC / 硬盘序列号（终端辅助指纹，多对 1）
// 主表已不含 mac_set / disk_serial_set 列，认定时的集合由这两个函数拼回。
// MAC 与硬盘均已取消 seq：按 id 先后即录入顺序，保证读写往返一致；
// MAC 先有线后无线、同类按 48 位值升序；硬盘先固态后机械、同类按容量降序。
// MAC 库内存 48 位 i64；指纹比对在 i64 层进行（load 与 Anchors 同为 i64 规范串，不还原文本）。
// ============================================================

/// 读某终端的 MAC 列表，返回 i64 指纹规范串（供 `Anchors` 比对）。
/// 库内存的就是 48 位 i64，读出后按数值升序去重、十进制逗号连接，
/// 与上报侧 `normalize_macs_i64` 完全同口径——比对在 i64 层面进行。
pub fn load_terminal_macs(conn: &Connection, tid: i64) -> Result<String> {
    let mut stmt = conn.prepare("SELECT mac FROM terminal_macs WHERE terminal_id=?1")?;
    let rows = stmt
        .query_map(params![tid], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<i64>, _>>()?;
    Ok(crate::terminal::normalize_i64_values(&rows))
}

/// 读某终端的硬盘序列号列表，拼成规范化逗号串。
pub fn load_terminal_disks(conn: &Connection, tid: i64) -> Result<String> {
    let mut stmt = conn.prepare(
        "SELECT serial FROM terminal_disks WHERE terminal_id=?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![tid], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    Ok(rows.join(","))
}

/// 覆盖写某终端的 MAC 列表：先删旧行，按「先有线后无线、同类按 MAC 值升序」排序后分配 id。
/// 入参为强类型 [`crate::MacEntry`]（`I64` 48 位压缩值 + `MacNetType` 枚举），无线前缀已在
/// 采集/握手入口剥离；稳定排序保证同键项保留原上报顺序，id 先后即录入先后且可复现。
/// `next_id` 为领域 id 分配器（调用方用 `ids.next_id(IdKind::Mac)`，返回已编码的 raw i64）。
pub fn replace_terminal_macs<F>(
    conn: &Connection,
    tid: i64,
    macs: &[crate::MacEntry],
    mut next_id: F,
) -> Result<()>
where
    F: FnMut() -> i64,
{
    conn.execute("DELETE FROM terminal_macs WHERE terminal_id=?1", params![tid])?;
    let mut rows: Vec<crate::MacEntry> = macs
        .iter()
        .copied()
        .filter(|m| m.as_i64() != 0)
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_by_key(|m| (m.net_type.as_i64(), m.as_i64()));
    let mut stmt = conn.prepare(
        "INSERT INTO terminal_macs (id, terminal_id, mac, net_type) \
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for m in rows {
        stmt.execute(params![next_id(), tid, m.as_i64(), m.net_type.as_i64()])?;
    }
    Ok(())
}

/// 覆盖写某终端的硬盘列表（先删后插，无 seq）。
/// 入参为强类型单盘列表 [`crate::DiskEntry`]，不再靠两个并行 CSV 按位置对齐；
/// 录入顺序 = id 顺序：先固态后机械，同类容量从大到小，同值按原上报顺序。
/// `next_id` 为领域 id 分配器（调用方用 `ids.next_id(IdKind::Disk)`）。
pub fn replace_terminal_disks<F>(
    conn: &Connection,
    tid: i64,
    disks: &[crate::DiskEntry],
    mut next_id: F,
) -> Result<()>
where
    F: FnMut() -> i64,
{
    conn.execute("DELETE FROM terminal_disks WHERE terminal_id=?1", params![tid])?;
    let mut rows: Vec<(&crate::DiskEntry, f64, usize)> = disks
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.serial.trim().is_empty())
        .map(|(order, d)| (d, d.sort_gb(), order))
        .collect();
    rows.sort_by(|a, b| {
        b.0.disk_type
            .cmp(&a.0.disk_type)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut stmt = conn.prepare(
        "INSERT INTO terminal_disks (id, terminal_id, serial, capacity, disk_type) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (d, _, _) in rows {
        stmt.execute(params![
            next_id(),
            tid,
            d.serial.trim(),
            d.capacity.trim(),
            d.disk_type.as_i64()
        ])?;
    }
    Ok(())
}

/// A11服务开库前的结构校验：资源调度中心必须恰好是盘古建出的当前形态。
/// 不做任何 ALTER/DROP；发现旧结构直接报错，让用户用盘古重建。
/// `slim = true`（生产中心库 11 列）额外要求 `llm_option`；full（IT 源库 24 列）不变。
fn verify_identity(conn: &Connection, slim: bool) -> Result<()> {
    // app_log 也在资源调度中心（v3.7 从资源库归位），与其余身份表一同校验。
    // monitors / it_terminals 已随 IT 资产副本废除，两版清单一致（只剩认定锚点）。
    let main_tables: &[&str] = &[
        "users", "terminals", "departments", "relations", APP_LOG_TABLE,
        "terminal_macs", "terminal_disks",
        // 群=部门、好友=员工：部门树与主表即 principal，无独立 groups/relations。
        // 资源模型（owner）与 server_info：结构由盘古建，A11服务只校验。
        // 流程单已独立到 flow.flows（批次3 移除 main.flows / flow_steps），在 open_db 单独校验。
        "server_info", "resource_types", "resources",
        "terminal_requests", "device_users",
    ];
    for table in main_tables {
        if count_table(conn, "main", table)? == 0 {
            bail!("资源调度中心缺少必需表 {table}；请先用盘古工具建库");
        }
    }
    // 组织派生视图：department_members（主+次合并只读）、v_relations（高位解类型）。
    for view in ["department_members", "v_relations"] {
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.sqlite_master WHERE type='view' AND name=?1",
            params![view],
            |r| r.get(0),
        )?;
        if n == 0 {
            bail!("资源调度中心缺少必需视图 {view}；请先用盘古工具重建库");
        }
    }
    // 旧物理成员表必须已废除，防止旧库把主关系写进成员表而绕过 primary_dept。
    if count_table(conn, "main", "department_members")? > 0 {
        bail!("资源调度中心仍存在旧物理表 department_members；请用盘古工具重建库");
    }
    // 人事源库 hr.* 不在此校验（铁律：A11服务不挂 HR 源库，人事数据只从 chain 投影到 main）。
    // 认定锚点（main schema）：macs / disks 是设备重装/克隆识别的实时数据源，必须存在。
    // IT 资产副本（it_terminals / monitors / it_assets）已废除，资产信息只在 chain.deltas。
    for table in ["terminal_macs", "terminal_disks"] {
        if count_table(conn, "main", table)? == 0 {
            bail!("调度中心缺少认定锚点表 main.{table}；请先用盘古工具建库");
        }
    }
    let cols: Vec<String> = conn
        .prepare("PRAGMA main.table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for col in ["id", "password", "name", "phone", "email", "primary_dept"] {
        if !cols.iter().any(|c| c == col) {
            bail!("资源调度中心 users 缺少列 {col}；请先用盘古工具重建库");
        }
    }
    for col in ["username", "role", "created_at", "must_change_pwd", "id_card_i64", "password_hash", "dept"] {
        if cols.iter().any(|c| c == col) {
            bail!("资源调度中心 users 含已废弃列 {col}；开发初期不做迁移，请用盘古工具重建库");
        }
    }
    // 身份副本 terminals 恒为 11 列（10 列认定锚点/归属/审计 + llm_option）；IT 源库 full 24 列不变。
    let mut terminal_need: Vec<&str> = vec![
        "id", "machine_guid", "system_uuid", "cpu", "owner",
        "owner_suffix", "state", "edit_mask", "last_hello", "audit",
    ];
    if slim {
        terminal_need.push("llm_option");
    }
    for (table, need) in [
        ("terminals", terminal_need),
        ("departments", vec!["id", "name", "parent_id", "kind"]),
        ("relations", vec!["from_id", "to_id"]),
        ("terminal_macs", vec!["id", "terminal_id", "mac", "net_type"]),
        (
            "terminal_disks",
            vec!["id", "terminal_id", "serial", "capacity", "disk_type"],
        ),
    ] {
        let pragma = format!("PRAGMA main.table_info({table})");
        let cols: Vec<String> = conn
            .prepare(&pragma)?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for col in need {
            if !cols.iter().any(|c| c == col) {
                bail!("资源调度中心 {table} 缺少列 {col}；请先用盘古工具重建库");
            }
        }
    }
    // 设备 SN 已彻底取消：不采集、不上报、不是固定资产项也不是指纹；旧库必须重建。
    {
        let cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if cols.iter().any(|c| c == "terminal_sn") {
            bail!("资源调度中心含已废弃列 terminals.terminal_sn；请用盘古工具重建库");
        }
    }
    // 归属与枚举/ID 列必须是 i64：旧库把 terminals.owner 存成 TEXT，显示口径不同，拒绝打开。
    // 整数列除 owner 外，slim 中心库还含 llm_option；部门归属走 department_members。
    let mut terminals_int: Vec<&str> = vec!["owner"];
    if slim {
        terminals_int.push("llm_option");
    }
    let int_checks: Vec<(&str, Vec<&str>)> = vec![
        ("terminals", terminals_int),
        ("terminal_macs", vec!["mac", "net_type"]),
        ("terminal_disks", vec!["disk_type"]),
    ];
    for (table, int_cols) in int_checks {
        let pragma = format!("PRAGMA main.table_info({table})");
        let cols: Vec<(String, String)> = conn
            .prepare(&pragma)?
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for col in int_cols {
            match cols.iter().find(|(name, _)| name == col) {
                Some((_, ty)) if ty == "INTEGER" => {}
                _ => bail!("资源调度中心 {table}.{col} 应为 INTEGER(i64)；请先用盘古工具重建库"),
            }
        }
    }
    // 聊天正文/游标、独立组表、旧流程表全部废除：残留旧库一律拒绝，走盘古重建。
    // 旧 main.flows / flow_steps 已随批次3 下线，流程单只在独立流程库 flow.flows。
    for table in ["messages", "msg_cursors", "groups", "flows", "flow_steps"] {
        if count_table(conn, "main", table)? > 0 {
            bail!("资源调度中心不应含已废除的会话/组/旧流程表 {table}；请用盘古工具重建库");
        }
    }
    Ok(())
}

/// 盘古工具专用：在指定路径创建资源调度中心 + 同目录资源库。
/// - 已存在库：打开复用（不删数据），仅补建缺失的表/索引；
/// - 只注入 PANGU 创世账号（仅此路径有写身份数据能力）。`Terminal:0` 是协议
///   内置哨兵，不落库：缺 MachineGuid 时由A11服务直接返回常量、拒绝离线，
///   IT 资源表只存真实设备。
/// `ids` 保留在签名里供调用方在返回的连接上继续分配领域 id（批量导入）。
pub fn create_db_at(db_path: &str, _ids: &mut SystemTimeId) -> Result<Connection> {
    // a11_it.db 是盘古本地 IT 源库（抓本机设备写这里），不移交服务器；
    // 建库时就要建出完整结构，否则盘古补录会 open 出 0 字节空壳、报 no such table。
    init_db_at(db_path, &identity_schema(), INDEX_SCHEMA, &it_source_schema(), false, None, None)
}

/// 与 [`create_db_at`] 同结构，但 HR / IT 两个源库都落到 `res_root` 指定的终端目录资源区，
/// 中心库/链库/流程库/info 仍从 db_path（服务目录）派生。
/// 用于服务/终端分离部署：服务与用户是两个独立单元、库不公用，HR/IT 属用户侧可移交资源，
/// 必须跟A11桌面 exe 所在终端目录同规则定位；A11服务只从链库投影，不读本地 HR/IT 源库。
pub fn create_db_at_with_res_roots(
    db_path: &str,
    res_root: &std::path::Path,
    _ids: &mut SystemTimeId,
) -> Result<Connection> {
    let hr_path = hr_db_path_of_dir(res_root);
    let it_path = resource_db_path_of_dir(res_root);
    init_db_at(
        db_path,
        &identity_schema(),
        INDEX_SCHEMA,
        &it_source_schema(),
        false,
        Some(hr_path),
        Some(it_path),
    )
}

/// 兼容旧名（语义等同 [`create_db_at_with_res_roots`]）：早期只迁 IT，现 HR 也一并跟终端目录。
pub fn create_db_at_with_it_root(
    db_path: &str,
    res_root: &std::path::Path,
    ids: &mut SystemTimeId,
) -> Result<Connection> {
    create_db_at_with_res_roots(db_path, res_root, ids)
}

/// 盘古工具专用（阶段二瘦身版）：建瘦资源调度中心（terminals 11 列、monitors 外迁资源库）。
///
/// 结构见 [`IDENTITY_SCHEMA_SLIM`] / [`RESOURCE_SCHEMA_SLIM`]。**须盘古重建库、
/// 不做在线迁移**（定稿 4.3）——现行库仍走 [`create_db_at`]，两版并存、互不影响；
/// 重建前须先停服并由用户确认（涉及生产库替换）。
pub fn create_db_at_slim(db_path: &str, _ids: &mut SystemTimeId) -> Result<Connection> {
    init_db_at(
        db_path,
        &identity_schema_slim(),
        INDEX_SCHEMA_SLIM,
        &it_source_schema(),
        true,
        None,
        None,
    )
}

/// 盘古开天正式入口（服务/终端分离部署）：中心库 slim 11 列 + HR/IT 源库落终端目录资源区。
///
/// 2026-12-21 定调：调度中心只存调度数据、terminals 收敛 slim 11 列；
/// GUI 开天与 CLI `--init` 统一走本函数，`--init-slim` 为其同目录兼容别名。
/// 中心库/链库/流程库/info 从 db_path（服务目录）派生，HR/IT 属用户侧可移交资源、
/// 落 res_root（终端目录），A11服务只从链库投影、不读本地源库。
pub fn create_db_at_slim_with_res_roots(
    db_path: &str,
    res_root: &std::path::Path,
    _ids: &mut SystemTimeId,
) -> Result<Connection> {
    let hr_path = hr_db_path_of_dir(res_root);
    let it_path = resource_db_path_of_dir(res_root);
    init_db_at(
        db_path,
        &identity_schema_slim(),
        INDEX_SCHEMA_SLIM,
        &it_source_schema(),
        true,
        Some(hr_path),
        Some(it_path),
    )
}

/// 建库公共主体（full / slim 两版共用，杜绝两份流程漂移）。
/// `schema` = 资源调度中心主 SQL；`index` = main 库索引；`res_extra` = 资源库附加建表（可空）；
/// `slim` 决定结构校验口径（monitors 位置 / terminals 列集）。
fn init_db_at(
    db_path: &str,
    schema: &str,
    index: &str,
    res_extra: &str,
    slim: bool,
    hr_path_override: Option<std::path::PathBuf>,
    it_path_override: Option<std::path::PathBuf>,
) -> Result<Connection> {
    // 选中的路径正确、但目录可能还没建：先建中心库父目录整条链，再开库。
    // 否则 SQLite 直接报 Error code 14（unable to open database file），CLI/GUI 开天都会失败。
    // HR/IT/chain/flow/info 各自父目录在下方 ATTACH 前分别建立，这里只管中心库本身。
    if let Some(parent) = std::path::Path::new(db_path).parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("创建中心库目录失败：{}", parent.display()))?;
        }
    }
    let db_existed = std::path::Path::new(db_path).exists();
    if db_existed {
        println!("[盘古] 打开已有资源调度中心（不删除数据）：{db_path}");
    } else {
        println!("[盘古] 新建资源调度中心：{db_path}");
    }
    let conn = Connection::open(db_path).context("打开/创建资源调度中心失败")?;
    // 根节点高位必须是 Department kind（0x0004），不是裸 0（裸 0 的 kind 是 User/PANGU）。
    conn.execute_batch(schema).context("创建身份表失败")?;
    // 资源模型表（owner / 流程登记 / 服务器实例）：结构归盘古，A11服务只校验。
    conn.execute_batch(RESOURCE_MODEL_SCHEMA)
        .context("创建资源模型表失败")?;

    // 资源调度中心不得残留已废除的聊天正文/游标/独立组表/旧流程表：有则拒绝，避免静默丢数据。
    // 群=部门、好友=员工，principal 用 departments/department_members/users 表达；
    // 流程单只在独立流程库 flow.flows（批次3 移除 main.flows / flow_steps）。
    // main.relations 是 2026-12-25 定稿的组织关系表（非已废除的 msg.relations 组关系）。
    for table in ["messages", "msg_cursors", "groups", "flows", "flow_steps"] {
        if count_table(&conn, "main", table)? > 0 {
            bail!("资源调度中心内发现已废除的会话/组/旧流程表 main.{table}，请用盘古重建库");
        }
    }

    // 会话库 a11_message.db 已废除：不再 ATTACH、不再建表（2026-12-18 定调）。

    // 人事源库（hr/a11_hr.db）：先建目录再 ATTACH；花名册写这里，中心库的人/部门从它投影。
    // 服务/终端分离部署时 HR 源库可覆盖到终端目录资源区（可移交资源跟用户单元）。
    let hr_path = hr_path_override.unwrap_or_else(|| hr_db_path(db_path));
    if let Some(dir) = hr_path.parent() {
        std::fs::create_dir_all(dir).context("创建 hr 目录失败")?;
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS hr",
        params![hr_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 人事库失败")?;
    conn.execute_batch("PRAGMA hr.journal_mode=WAL;")
        .context("人事库开启 WAL 失败")?;
    conn.execute_batch(&hr_schema())
        .context("创建人事源库表失败")?;
    // 人事派生视图（序号/性别/身份证原文/籍贯/离职名单）建在 hr 源库。
    crate::hr_views::register_hr_functions(&conn)?;
    crate::hr_views::create_hr_views_in(&conn, "hr")
        .context("创建人事派生视图失败")?;

    // 架构收口（2026-12-14）：服务器 IT 资源副本只有增量链 chain；关系型的
    // it_terminals / it_assets / monitors 已废除。main 只建认定锚点 macs / disks。
    conn.execute_batch(&it_ledger_schema())
        .context("创建认定锚点表失败")?;
    // IT 源库 a11_it.db（盘古本地资源，抓本机设备写这里；不移交服务器）：
    // ATTACH 后按 res schema 建完整 terminals + macs/disks。A11服务 open_db_at 不挂 res。
    if !res_extra.is_empty() {
        let it_path = it_path_override.unwrap_or_else(|| resource_db_path(db_path));
        if let Some(dir) = it_path.parent() {
            std::fs::create_dir_all(dir).context("创建 it 目录失败")?;
        }
        conn.execute(
            "ATTACH DATABASE ?1 AS res",
            params![it_path.to_string_lossy().as_ref()],
        )
        .context("ATTACH IT 源库失败")?;
        conn.execute_batch("PRAGMA res.journal_mode=WAL;")
            .context("IT 源库开启 WAL 失败")?;
        conn.execute_batch(res_extra)
            .context("创建 IT 源库表失败")?;
    }

    // 信息中心源库（独立文件 a11_info.db，别名 info）：架构定调 2026-12-14，原日志源改名。
    let info_path = info_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS info",
        params![info_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 信息中心源库失败")?;
    conn.execute_batch("PRAGMA info.journal_mode=WAL;")
        .context("信息中心源库开启 WAL 失败")?;
    conn.execute_batch(&info_schema())
        .context("创建信息中心源库表失败")?;

    // 增量链库（独立文件 a11_chain.db，别名 chain）：服务器拥有。
    // 单表 deltas 从 0 id 至今全量保存（resource_id 锚点分区），
    // 既是同步通道也是服务器备份数据（定调：备份不另做实现）。
    let chain_path = chain_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS chain",
        params![chain_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 增量链库失败")?;
    conn.execute_batch("PRAGMA chain.journal_mode=WAL;")
        .context("增量链库开启 WAL 失败")?;
    conn.execute_batch(&chain_schema())
        .context("创建增量链库表失败")?;

    // 流程库（独立文件 a11_flow.db，别名 flow）：12-17 定调流程独立成库、只一张 flows 表。
    // 注意调度库 main 内旧的 12 列 flows / flow_steps 原状保留给老代码（过渡双轨），此处
    // 只是在独立文件里另建新表，不删、不改旧表。
    let flow_path = flow_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS flow",
        params![flow_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 流程库失败")?;
    conn.execute_batch("PRAGMA flow.journal_mode=WAL;")
        .context("流程库开启 WAL 失败")?;
    conn.execute_batch(&flow_schema())
        .context("创建流程库表失败")?;

    conn.execute_batch(index).context("创建索引失败")?;
    // 旧库按 GUID 文本序存的 BLOB(16) 一次性原子反序成 I128 小端；新库直接标记完成。
    ensure_guid_le_format(&conn, "main").context("中心库 GUID 小端迁移失败")?;
    if !res_extra.is_empty() {
        ensure_guid_le_format(&conn, "res").context("IT 源库 GUID 小端迁移失败")?;
    }

    // 创世种子 PANGU：id=11（写资源调度中心副本，即服务器拥有的派生库）。
    let has_pangu: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![PANGU_ID],
        |r| r.get(0),
    )?;
    if has_pangu == 0 {
        let hash = hash_password(PANGU_INITIAL_PASSWORD)?;
        conn.execute(
            "INSERT INTO main.users (id,password,name) VALUES (?1,?2,'PANGU')",
            params![PANGU_ID, hash],
        )?;
        println!("[盘古] 已注入创世账号 PANGU（id=11）");
    }

    // 资产工具匿名用户：id=1，初始密码 "1"，只在身份副本（非人员档案）。
    let has_asset_anon: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![ASSET_ANON_ID],
        |r| r.get(0),
    )?;
    if has_asset_anon == 0 {
        let hash = hash_password(ASSET_ANON_PASSWORD)?;
        conn.execute(
            "INSERT INTO main.users (id,password,name) VALUES (?1,?2,'资产工具匿名用户')",
            params![ASSET_ANON_ID, hash],
        )?;
        println!("[盘古] 已注入资产工具匿名用户（id=1，初始密码 1）");
    }

    // 资源类型开天播种（2026-12-11）：resource_types 是数据、id 即插件号。
    // 只插标准清单，幂等；不覆盖已有记录（与A11服务 type_id 的 INSERT OR IGNORE 同口径）。
    let seeded = crate::resource_types::seed_resource_types(&conn)?;
    if seeded > 0 {
        println!("[盘古] 已播种 {seeded} 条标准资源类型（资源类型是数据，id 即插件号）");
    }

    // 锚点资源开天播种（2026-12-15 去 scope 定稿）：四个广义资源各是 resources 一行，
    // 行 id 即包级锚点完整 i64（info=1/schedule=2/hr=3/it=4），owner_id=PANGU_ID（盘古代持）。
    // 判权据此查 owner_id、移交据此改 own——resource_id 与 resources.id 从此同一维度。
    seed_anchor_resources(&conn)?;

    // Terminal:0 是协议内置哨兵（缺 MachineGuid 时直接返回、拒绝离线），不落库。
    // 旧库若残留该行，随盘古开天/补建清除；it_terminals 已废除，资产信息只在 chain.deltas。
    conn.execute(
        "DELETE FROM main.terminals WHERE id=?1",
        params![crate::terminal::TERMINAL_FALLBACK_ID],
    )?;
    // 建库期链库尚无全量包：花名册刚写进 hr 源库，先按 hr 投影出中心骨架；
    // 服务器运行期再走 project_sources() 从链库 HR/IT 包重投影（用户 2026-12-20 定调）。
    project_sources_from_hr(&conn)?;

    verify_identity(&conn, slim)?;
    // 建库/更新库留审计：写进资源调度中心 main.app_log（v3.7 归位），A11服务日志随后接着写。
    // 这是盘古作为唯一建库入口的第一条记录；结构由本函数建，A11服务永不建表。
    write_pangu_audit(&conn, if db_existed { "pangu_db_update" } else { "pangu_db_create" })?;
    Ok(conn)
}

/// 从人事源库（hr）投影出资源调度中心派生副本（main）——**仅建库期使用**。
///
/// 盘古开天时花名册先写进本地 hr 源库，此时链库尚无全量包，故建库期仍从 hr 表投影
/// 生成中心副本骨架（种子账号 + 本机设备）。服务器运行期走 [`project_sources`]，
/// 从链库 HR/IT 全量包解析——因为 hr/it 源库归拥有者本地、服务器拿不到。
/// 投影为幂等覆盖，种子账号 1/11 不在 hr 源库、不会被覆盖。
pub fn project_sources_from_hr(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "INSERT OR IGNORE INTO main.users (id,password,name,phone,email,primary_dept)
             SELECT id,password,name,phone,email,primary_dept FROM hr.users;
         INSERT OR IGNORE INTO main.departments (id,name,parent_id,kind)
             SELECT id,name,parent_id,kind FROM hr.departments;
         DELETE FROM main.relations;
         INSERT OR IGNORE INTO main.relations (from_id,to_id)
             SELECT from_id,to_id FROM hr.relations;",
    )
    .context("投影人事源库到身份副本失败")?;
    Ok(())
}

/// 增量链中某一资源分区的投影结果（供 [`project_sources`] 装配中心副本）。
#[derive(Default)]
struct ChainProjection {
    /// 是否回放到了全量包（id 裸时间=0）。只有全量包到手才允许整份替换；
    /// 链上仅有增量包时整份替换会误删未变化的行，此时只跳过投影。
    has_full: bool,
    /// user id → (password,name,phone,email,primary_dept)
    users: std::collections::BTreeMap<i64, (String, String, String, String, i64)>,
    /// department id → (name,parent_id,kind)（kind=0 组织部门，1 会话）
    departments: std::collections::BTreeMap<i64, (String, i64, i64)>,
    /// 非主关系 (from_id,to_id)：用户兼任部门 / 部门兼父部门
    relations: std::collections::BTreeSet<(i64, i64)>,
    /// terminal id → 11 列锚点/归属/审计/大模型选项（machine_guid/system_uuid 为 BLOB 字节）
    terminals: std::collections::BTreeMap<i64, TerminalProjection>,
    /// terminal id → 写权指纹锚点（IT 全量包携带；投影时按 GUID 命中后的中心库 id 归位）
    fingerprints: std::collections::BTreeMap<i64, FingerprintProjection>,
}

/// IT 包携带的终端指纹快照（库内已是规范化值，投影时原样落库，不做二次归一化）。
#[derive(Default)]
struct FingerprintProjection {
    macs: Vec<crate::MacEntry>,
    disks: Vec<FingerprintDisk>,
}

struct FingerprintDisk {
    serial: String,
    capacity: String,
    disk_type: i64,
}

#[derive(Default)]
struct TerminalProjection {
    machine_guid: Vec<u8>,
    system_uuid: Vec<u8>,
    cpu: i64,
    owner: i64,
    owner_suffix: String,
    state: i64,
    edit_mask: i64,
    last_hello: i64,
    audit: String,
}

/// JSON 数字或十进制字符串 → i64（链库 HR/IT 包里 id 是数字，快照里是字符串）。
fn chain_i64(v: Option<&serde_json::Value>) -> Option<i64> {
    match v {
        Some(serde_json::Value::Number(n)) => n.as_i64(),
        Some(serde_json::Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn chain_text(v: Option<&serde_json::Value>) -> String {
    match v {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// 读一条资源链（`chain.deltas` 按 resource_id 分区）并回放：全量包清底、增量包叠加。
///
/// 每条 payload 是 `Delta` 的 wire JSON，`Delta::payload` 内是 `Vec<RawChange>`，
/// 每个 `RawChange.payload` 再解出业务 doc（HR=user / IT=asset）。按 seq 升序回放：
/// - 全量包（`id` 裸时间为 0）：清空该资源的投影集合后整份装入；
/// - 增量包：按 `op` 叠加（Insert/Update 覆盖、Delete 移除）。
fn replay_resource_chain(conn: &Connection, resource_id: crate::DefaultId) -> Result<ChainProjection> {
    use crate::model::{block_id_to_wire, ChangeOp, Delta, RawChange};

    let mut out = ChainProjection::default();
    let rid_wire = block_id_to_wire(resource_id.as_i64());
    let payloads: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT payload FROM chain.deltas WHERE resource_id=?1 ORDER BY seq ASC",
        )?;
        stmt.query_map(params![rid_wire], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    for text in payloads {
        let delta: Delta = match serde_json::from_str(&text) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let is_full = delta.id.time_bits() == 0;
        let changes: Vec<RawChange> = match delta.into_value() {
            Ok(v) => v,
            Err(_) => continue,
        };
        if is_full {
            out.has_full = true;
            match resource_id {
                crate::model::RESOURCE_ID_HR => {
                    out.users.clear();
                    out.departments.clear();
                    out.relations.clear();
                }
                crate::model::RESOURCE_ID_IT => {
                    out.terminals.clear();
                    out.fingerprints.clear();
                }
                _ => {}
            }
        }
        for ch in changes {
            let doc: serde_json::Value = match serde_json::from_slice(&ch.payload) {
                Ok(v) => v,
                Err(_) => continue,
            };
            let kind = doc.get("kind").and_then(|k| k.as_str()).unwrap_or("");
            let delete = ch.op == ChangeOp::Delete;
            match (resource_id, kind) {
                (crate::model::RESOURCE_ID_HR, "user") => {
                    let Some(uid) = chain_i64(doc.get("user").and_then(|u| u.get("id"))) else {
                        continue;
                    };
                    // 先清该用户旧兼任边，再按本次 doc 重建（整行快照语义）。
                    out.relations.retain(|(u, _)| *u != uid);
                    if delete {
                        out.users.remove(&uid);
                        continue;
                    }
                    let u = doc.get("user").unwrap();
                    let primary = chain_i64(u.get("primary_dept"))
                        .unwrap_or(crate::model::DEPARTMENT_ROOT_ID);
                    out.users.insert(
                        uid,
                        (
                            chain_text(u.get("password")),
                            chain_text(u.get("name")),
                            chain_text(u.get("phone")),
                            chain_text(u.get("email")),
                            primary,
                        ),
                    );
                    if let Some(depts) = doc.get("departments").and_then(|d| d.as_array()) {
                        for d in depts {
                            if let Some(did) = chain_i64(d.get("id")) {
                                out.departments.insert(
                                    did,
                                    (
                                        chain_text(d.get("name")),
                                        chain_i64(d.get("parent_id")).unwrap_or(crate::model::DEPARTMENT_ROOT_ID),
                                        chain_i64(d.get("kind")).unwrap_or(0),
                                    ),
                                );
                                // 主部门已在 users.primary_dept，非主部门进 relations。
                                if did != primary {
                                    out.relations.insert((uid, did));
                                }
                            }
                        }
                    }
                    if let Some(rels) = doc.get("relations").and_then(|r| r.as_array()) {
                        for r in rels {
                            if let (Some(f), Some(t)) =
                                (chain_i64(r.get("from_id")), chain_i64(r.get("to_id")))
                            {
                                if f != t {
                                    out.relations.insert((f, t));
                                }
                            }
                        }
                    }
                }
                (crate::model::RESOURCE_ID_HR, "org") => {
                    // 全量包额外一条组织快照：完整部门集（含无人直接隶属的中间部门）+ 全部非主关系。
                    if let Some(depts) = doc.get("departments").and_then(|d| d.as_array()) {
                        for d in depts {
                            if let Some(did) = chain_i64(d.get("id")) {
                                out.departments.insert(
                                    did,
                                    (
                                        chain_text(d.get("name")),
                                        chain_i64(d.get("parent_id")).unwrap_or(crate::model::DEPARTMENT_ROOT_ID),
                                        chain_i64(d.get("kind")).unwrap_or(0),
                                    ),
                                );
                            }
                        }
                    }
                    if let Some(rels) = doc.get("relations").and_then(|r| r.as_array()) {
                        for r in rels {
                            if let (Some(f), Some(t)) =
                                (chain_i64(r.get("from_id")), chain_i64(r.get("to_id")))
                            {
                                if f != t {
                                    out.relations.insert((f, t));
                                }
                            }
                        }
                    }
                }
                (crate::model::RESOURCE_ID_IT, "asset") => {
                    let Some(tid) = chain_i64(doc.get("terminal").and_then(|t| t.get("id"))) else {
                        continue;
                    };
                    if delete {
                        out.terminals.remove(&tid);
                        out.fingerprints.remove(&tid);
                        continue;
                    }
                    // IT 包一台设备是一条整行快照：指纹列表整组覆盖（不叠加历史指纹）。
                    let mut fp = FingerprintProjection::default();
                    if let Some(macs) = doc.get("macs").and_then(|v| v.as_array()) {
                        fp.macs = macs
                            .iter()
                            .filter_map(|m| {
                                chain_i64(m.get("mac")).map(|mac| crate::MacEntry::new(
                                    crate::I64::from_i64(mac),
                                    crate::MacNetType::from_i64(
                                        chain_i64(m.get("net_type")).unwrap_or(0),
                                    ).unwrap_or_default(),
                                ))
                            })
                            .collect();
                    }
                    if let Some(disks) = doc.get("disks").and_then(|v| v.as_array()) {
                        fp.disks = disks
                            .iter()
                            .map(|d| FingerprintDisk {
                                serial: chain_text(d.get("serial")),
                                capacity: chain_text(d.get("capacity")),
                                disk_type: chain_i64(d.get("disk_type")).unwrap_or(0),
                            })
                            .collect();
                    }
                    out.fingerprints.insert(tid, fp);
                    let t = doc.get("terminal").unwrap();
                    out.terminals.insert(
                        tid,
                        TerminalProjection {
                            machine_guid: crate::util::guid_text_to_blob(&chain_text(t.get("machine_guid"))),
                            system_uuid: crate::util::guid_text_to_blob(&chain_text(t.get("system_uuid"))),
                            cpu: chain_i64(t.get("cpu")).unwrap_or(0),
                            owner: chain_i64(t.get("owner")).unwrap_or(0),
                            owner_suffix: chain_text(t.get("owner_suffix")),
                            state: chain_i64(t.get("state")).unwrap_or(0),
                            edit_mask: chain_i64(t.get("edit_mask")).unwrap_or(0),
                            last_hello: chain_i64(t.get("last_hello")).unwrap_or(0),
                            audit: chain_text(t.get("audit")),
                        },
                    );
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// 服务器运行期：从增量链 HR/IT 包解析出派生副本并投影到中心库（main）。
///
/// 设计口径（2026-12-20 用户定调）：HR/IT 源库归拥有者本地，服务器拿不到；
/// 拥有者把编辑压缩成增量上传 chain.deltas，服务器读链提取人员/部门/设备锚点投影到
/// 中心库——这才是「服务器从链库提取到中心库」的权威路径，取代旧版直接读本地 hr 表。
/// - users / departments / relations ← `chain.deltas` HR 包（整份替换，保留种子）；
/// - terminals（11 列锚点+归属+审计+llm_option）← `chain.deltas` IT 包（按 id UPSERT，不误删握手建档设备）。
/// 种子账号 1/11 不在链库包里、投影不会带走。
pub fn project_sources(conn: &mut Connection) -> Result<()> {
    let proj = replay_resource_chain(&*conn, crate::model::RESOURCE_ID_HR)?;
    // 没有全量包（只有增量或空链）时整份替换会误删全部人员——跳过，等全量包到齐。
    if proj.has_full {
        let tx = conn.transaction().context("开启中心库投影事务失败")?;
        // 人员/部门全量替换：先清掉非种子旧行，再整份写入链库解析结果。
        tx.execute(
            &format!("DELETE FROM main.users WHERE id NOT IN ({ASSET_ANON_ID},{PANGU_ID})"),
            [],
        )
        .context("清理中心库旧人员失败")?;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO main.users (id,password,name,phone,email,primary_dept)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )?;
            for (id, (password, name, phone, email, primary)) in &proj.users {
                stmt.execute(params![id, password, name, phone, email, primary])?;
            }
        }
        // 只替换组织部门（kind=0），保留A11服务运行期建的会话部门（kind=1）。
        tx.execute("DELETE FROM main.departments WHERE kind=0", [])
            .context("清理中心库旧部门失败")?;
        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO main.departments (id,name,parent_id,kind) VALUES (?1,?2,?3,?4)",
            )?;
            for (id, (name, parent, kind)) in &proj.departments {
                if *kind == 0 {
                    stmt.execute(params![id, name, parent, kind])?;
                }
            }
        }
        // 非主关系整份替换；铁律兜底：过滤掉与 users.primary_dept / departments.parent_id 重复的边。
        tx.execute("DELETE FROM main.relations", [])
            .context("清理中心库旧组织关系失败")?;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO main.relations (from_id,to_id) VALUES (?1,?2)",
            )?;
            for &(from_id, to_id) in &proj.relations {
                let is_dept = ((from_id >> 48) & 0x3FFF) == crate::model::IdKind::Department as i64;
                let is_primary = if is_dept {
                    proj.departments.get(&from_id).map_or(false, |(_, p, _)| *p == to_id)
                } else {
                    proj.users.get(&from_id).map_or(false, |(_, _, _, _, p)| *p == to_id)
                };
                if !is_primary {
                    stmt.execute(params![from_id, to_id])?;
                }
            }
        }
        tx.commit().context("提交中心库人员/部门投影失败")?;
    }

    // 设备锚点：IT 包按 id UPSERT，不整表删除——握手建档但暂未进 IT 包的设备要保留。
    let proj = replay_resource_chain(&*conn, crate::model::RESOURCE_ID_IT)?;
    if proj.has_full {
        let tx = conn.transaction().context("开启设备锚点投影事务失败")?;
        {
            let mut find_by_guid = tx.prepare(
                "SELECT id FROM main.terminals WHERE machine_guid=?1 LIMIT 1",
            )?;
            let mut update_by_guid = tx.prepare(
                "UPDATE main.terminals SET system_uuid=?1,cpu=?2,owner=?3,owner_suffix=?4, \
                 state=?5,edit_mask=?6,last_hello=?7,audit=?8 WHERE id=?9",
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO main.terminals \
                 (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            )?;
            for (id, t) in &proj.terminals {
                // 设备认定口径 = MachineGuid（与握手/流程一致）：包里 id 与中心库历史 id
                // 可能不同（同一机器两套 id），按 GUID 命中则更新既有行、保留中心库 id，
                // 避免同一台设备投影出两行。
                let existing: Option<i64> = if t.machine_guid.is_empty() {
                    None
                } else {
                    find_by_guid.query_row([&t.machine_guid], |r| r.get(0)).ok()
                };
                if let Some(existing_id) = existing {
                    update_by_guid.execute(params![
                        t.system_uuid, t.cpu, t.owner, t.owner_suffix, t.state,
                        t.edit_mask, t.last_hello, t.audit, existing_id
                    ])?;
                } else {
                    insert.execute(params![
                        id, t.machine_guid, t.system_uuid, t.cpu, t.owner, t.owner_suffix,
                        t.state, t.edit_mask, t.last_hello, t.audit
                    ])?;
                }
            }
            // 写权指纹锚点：IT 包整份携带 MAC/硬盘，按同一台设备的中心库 id 归位。
            // 源库 id 不直接搬（两套库各有领域 id 空间），中心库本地分配，避免主键冲突；
            // 库内值已是规范化形态，原样写入，不经过上报文本的二次归一化。
            use crate::model::IdKind;
            let mut mac_ids = SystemTimeId::new(0);
            let mut disk_ids = SystemTimeId::new(0);
            for (tid, fp) in &proj.fingerprints {
                let guid = proj
                    .terminals
                    .get(tid)
                    .map(|t| t.machine_guid.as_slice())
                    .unwrap_or(&[]);
                let target_id = if guid.is_empty() {
                    *tid
                } else {
                    find_by_guid.query_row([guid], |r| r.get(0)).unwrap_or(*tid)
                };
                tx.execute("DELETE FROM main.terminal_macs WHERE terminal_id=?1", params![target_id])
                    .context("清理终端 MAC 指纹失败")?;
                {
                    let mut stmt = tx.prepare(
                        "INSERT INTO main.terminal_macs (id,terminal_id,mac,net_type) \
                         VALUES (?1,?2,?3,?4)",
                    )?;
                    for m in &fp.macs {
                        stmt.execute(params![
                            mac_ids.next_id(IdKind::Mac).as_i64(),
                            target_id,
                            m.as_i64(),
                            m.net_type.as_i64()
                        ])?;
                    }
                }
                tx.execute("DELETE FROM main.terminal_disks WHERE terminal_id=?1", params![target_id])
                    .context("清理终端硬盘指纹失败")?;
                {
                    let mut stmt = tx.prepare(
                        "INSERT INTO main.terminal_disks (id,terminal_id,serial,capacity,disk_type) \
                         VALUES (?1,?2,?3,?4,?5)",
                    )?;
                    for d in &fp.disks {
                        stmt.execute(params![
                            disk_ids.next_id(IdKind::Disk).as_i64(),
                            target_id,
                            d.serial,
                            d.capacity,
                            d.disk_type
                        ])?;
                    }
                }
            }
        }
        tx.commit().context("提交设备锚点投影失败")?;
    }
    Ok(())
}

/// 开天铺路：本地把一条全量 Delta 写进增量链库并立即投影到中心库（2026-12-21 定调）。
///
/// 语义等同A11服务 `push_hr_block` / `push_it_block` 的 `start=0` 全量包：
/// 本资源旧链整表转历史 → 清底 → 写入新全量包 → [`project_sources`] 从链库投影。
/// 唯一差别是「采集后发给服务器」这步省略——开天期盘古身兼服务器与用户，
/// 本地直写 `chain.deltas` 即可（用户原话「采集后是发给自己的，省略」）。
///
/// 这样铺路数据（创世账号 1/11、本机设备）也严格走「源库 → 增量链库 → 中心库」
/// 三步，中心库不留任何直接注入的旁路，与运行期 `project_sources` 同一口径。
/// 调用方须保证 `block` 是全量包（`id.time_bits()==0`）；`device_id`/`uploader`
/// 与A11服务正常上传同口径（本机 MachineGuid、工号 wire），不得写占位串。
pub fn seed_chain_full_and_project(
    conn: &mut Connection,
    block: &crate::model::Delta,
    now: i64,
    device_id: &str,
    uploader: &str,
) -> Result<()> {
    let rid_wire = crate::model::block_id_to_wire(block.resource_id.as_i64());
    let payload = serde_json::to_string(block).context("铺路全量包序列化失败")?;
    let tx = conn.transaction().context("铺路开启事务失败")?;
    // 全量包：本资源旧链转历史（历史不丢）、清底，以此为新起点。
    tx.execute(
        "INSERT INTO chain.deltas_history \
         (seq,resource_id,id,next_id,payload,device_id,uploader,created_at,archived_at) \
         SELECT seq,resource_id,id,next_id,payload,device_id,uploader,created_at,?1 \
         FROM chain.deltas WHERE resource_id=?2",
        params![now, rid_wire],
    )
    .context("铺路旧链转历史失败")?;
    tx.execute(
        "DELETE FROM chain.deltas WHERE resource_id=?1",
        params![rid_wire],
    )
    .context("铺路链库清底失败")?;
    tx.execute(
        "INSERT INTO chain.deltas \
         (resource_id,id,next_id,payload,device_id,uploader,created_at) \
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            rid_wire,
            crate::model::block_id_to_wire(block.id.time_bits()),
            crate::model::block_id_to_wire(block.next_id.time_bits()),
            payload,
            device_id,
            uploader,
            now,
        ],
    )
    .context("铺路写入全量包失败")?;
    tx.commit().context("铺路提交事务失败")?;
    // 事务外投影：project_sources 内部自带事务，且 replay 只读刚写入的链。
    project_sources(conn)
}

/// 盘古建库/更新库审计：向 `main.app_log` 写一条 `LogAudit` 记录。
/// id 用领域 Id（高 14 位 kind=LogAudit，低 48 位时间毫秒），与A11服务口径一致。
/// 开天播种四个锚点资源行（去 scope 定稿 2026-12-15）。
///
/// 行 id = 包级锚点完整 i64（info=1/schedule=2/hr=3/it=4），kind_id 指向对应
/// `resource_types`（res_info/res_identity/res_hr/res_it），owner_id=PANGU_ID（盘古代持）。
/// 判权查 `resources.owner_id`、移交改 own，均以锚点 id 定位——resource_id 与
/// resources.id 从此同一维度，scope 字符串彻底退场。幂等：已存在则不覆盖。
fn seed_anchor_resources(conn: &Connection) -> Result<()> {
    use crate::model::{
        RESOURCE_ID_HR, RESOURCE_ID_INFO, RESOURCE_ID_IT, RESOURCE_ID_SCHEDULE,
    };
    // (锚点 id, resource_types.code, 名称)
    // code 沿用 res_identity（现指资源调度中心），避免动 resource_types 清单/plugin 号。
    let anchors = [
        (RESOURCE_ID_INFO.as_i64(), "res_info", "信息中心资源"),
        (RESOURCE_ID_SCHEDULE.as_i64(), "res_identity", "资源调度中心"),
        (RESOURCE_ID_HR.as_i64(), "res_hr", "人事资源"),
        (RESOURCE_ID_IT.as_i64(), "res_it", "IT资源"),
    ];
    let now = crate::util::datetime_i64();
    for (id, code, name) in anchors {
        let kind: i64 = conn.query_row(
            "SELECT id FROM main.resource_types WHERE code=?1",
            params![code],
            |r| r.get(0),
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO main.resources \
             (id,name,kind_id,parent_id,ref_id,owner_id,state,created_at) \
             VALUES (?1,?2,?3,0,0,?4,1,?5)",
            params![id, name, kind, PANGU_ID, now],
        )
        .with_context(|| format!("播种锚点资源 {name}（id={id}）失败"))?;
    }
    Ok(())
}

fn write_pangu_audit(conn: &Connection, event: &str) -> Result<()> {
    use crate::model::IdKind;
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(IdKind::LogAudit).as_i64();
    let detail = format!("盘古建库工具：{event}");
    conn.execute(
        "INSERT INTO main.app_log(id,level,source,event,subject,detail) \
         VALUES (?1,'AUDIT','pangu',?2,'pangu',?3)",
        params![id, event, detail],
    )
    .context("写盘古建库审计失败")?;
    Ok(())
}

/// GUID BLOB 字节序一次性原子迁移（大端 GUID 文本序 → `I128` 小端字节）。
///
/// 历史 `terminals` / `terminal_requests` 的 `machine_guid` / `system_uuid`
/// BLOB(16) 按 GUID 文本顺序（大端）存放；改为 `I128::to_le_bytes` 后需在
/// 首次可写打开时反序一次，保证设备身份与既有台账完全连续、无需重建库。
/// `PRAGMA <schema>.user_version >= 1` 表示已是小端口径，幂等跳过；
/// 新库在建表后立即置 1，不触发迁移。整个反序在单事务内完成，中断不半途落盘。
pub fn ensure_guid_le_format(conn: &Connection, schema: &str) -> Result<()> {
    let ver_sql = format!("PRAGMA {schema}.user_version");
    let ver: i64 = conn.query_row(&ver_sql, [], |r| r.get(0))?;
    if ver >= 1 {
        return Ok(());
    }
    // 先只读探测是否真的有 GUID 列：没有就不写库、不改 user_version
    // （守住「A11服务打开旧库不得改动其文件」的守护测试）。
    let master = format!("SELECT name FROM {schema}.sqlite_master WHERE type='table'");
    let tables: Vec<String> = {
        let mut stmt = conn.prepare(&master)?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let mut targets: Vec<(String, &'static str)> = Vec::new();
    for table in &tables {
        let q = format!("PRAGMA {schema}.table_info(\"{}\")", table.replace('"', "\"\""));
        let cols: Vec<String> = {
            let mut stmt = conn.prepare(&q)?;
            stmt.query_map([], |r| r.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        for col in ["machine_guid", "system_uuid"] {
            if cols.iter().any(|c| c == col) {
                targets.push((table.clone(), col));
            }
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    // 用显式 BEGIN/COMMIT 包住整个反序：保持 `&Connection` 签名，便于多处只读引用调用，
    // 且任一步失败即 ROLLBACK，不会出现半迁移的库。
    conn.execute_batch("BEGIN IMMEDIATE;")?;
    let result = (|| -> Result<()> {
        for (table, col) in targets {
            let tbl = table.replace('"', "\"\"");
            let select = format!(
                "SELECT rowid, \"{col}\" FROM {schema}.\"{tbl}\" WHERE length(\"{col}\")=16"
            );
            let rows: Vec<(i64, Vec<u8>)> = {
                let mut stmt = conn.prepare(&select)?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            for (rowid, mut b) in rows {
                b.reverse();
                conn.execute(
                    &format!("UPDATE {schema}.\"{tbl}\" SET \"{col}\"=?1 WHERE rowid=?2"),
                    params![b, rowid],
                )?;
            }
        }
        conn.execute_batch(&format!("PRAGMA {schema}.user_version=1;"))?;
        Ok(())
    })();
    match result {
        Ok(()) => conn.execute_batch("COMMIT;")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(e);
        }
    }
    Ok(())
}

/// A11服务按指定路径打开既有资源调度中心：只校验，不新建、不注入种子、不建表。
/// 会话库必须已存在且结构完整（由盘古建）；app_log 已在资源调度中心，A11服务只往 main.app_log 填内容。
pub fn open_db_at(db_path: &str) -> Result<Connection> {
    if !std::path::Path::new(db_path).exists() {
        bail!(
            "资源调度中心不存在：{db_path}\n请先用盘古工具建库：pangu.exe --init \"{db_path}\""
        );
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("打开资源调度中心失败（请用盘古工具建库）")?;
    ensure_guid_le_format(&conn, "main").context("GUID 小端字节序迁移失败")?;

    // 会话库 a11_message.db 已废除：open_db 不再要求/ATTACH 它（2026-12-18 定调）。

    // HR / IT 源库都**不挂载**（铁律：服务与用户是两个独立单元、库不公用，可在不同设备）。
    // 人事/IT 资源都由拥有者在本地写源库→上传全增量到 chain，A11服务从 chain.deltas 投影到
    // 中心库；A11服务运行期不读、也不需要本地 a11_hr.db / a11_it.db 文件，两者存在与否都不影响开库。
    // 建库期（create_db_at）才 ATTACH HR/IT 源库做花名册投影，那是盘古侧、不是A11服务。

    // 信息中心源库（架构定调 2026-12-14，原日志源改名）：第一批先挂载、建结构，
    // 中心库内同名运行副本继续服务；下一批 SQL 前缀迁到 info.。
    let info_path = info_db_path(db_path);
    if !info_path.exists() {
        bail!(
            "信息中心源库不存在：{}\n请用最新盘古工具重新建库（三源一中心一链结构）",
            info_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS info",
        params![info_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 信息中心源库失败")?;
    conn.execute_batch("PRAGMA info.journal_mode=WAL;")?;

    // 增量链库（服务器拥有）：三条链保存全部增量，也是备份数据。
    let chain_path = chain_db_path(db_path);
    if !chain_path.exists() {
        bail!(
            "增量链库不存在：{}\n请用最新盘古工具重新建库（三源一中心一链结构）",
            chain_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS chain",
        params![chain_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 增量链库失败")?;
    conn.execute_batch("PRAGMA chain.journal_mode=WAL;")?;

    // 流程库（独立文件 a11_flow.db，别名 flow）：只一张 5 列 flows 表。
    let flow_path = flow_db_path(db_path);
    if !flow_path.exists() {
        bail!(
            "流程库不存在：{}\n请用最新盘古工具重新建库（独立流程库 a11_flow.db）",
            flow_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS flow",
        params![flow_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 流程库失败")?;
    conn.execute_batch("PRAGMA flow.journal_mode=WAL;")?;
    if count_table(&conn, "flow", "flows")? == 0
        || count_table(&conn, "flow", "flow_targets")? == 0
        || count_table(&conn, "flow", "flow_returns")? == 0
    {
        bail!("流程库缺少必需表 flow.flows / flow.flow_targets / flow.flow_returns；请用最新盘古工具重新建库");
    }

    // 资源调度中心校验在 ATTACH 之后：人事表在 hr、资产源表在 res，校验需要两库已挂载。
    verify_identity(&conn, is_slim_db(&conn))?;
    Ok(conn)
}

/// 探测资源调度中心结构版本：terminals 为 11 列 = slim 版（生产在用）；24 列 = full 版。
/// monitors 表已随 IT 资产副本废除，不能再作为版本判据。
fn is_slim_db(conn: &Connection) -> bool {
    let cols: Vec<String> = conn
        .prepare("PRAGMA main.table_info(terminals)")
        .map(|mut s| {
            s.query_map([], |r| r.get::<_, String>(1))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default()
        })
        .unwrap_or_default();
    cols.len() <= 11
}

/// A11服务入口：按环境变量 `A11_DB`（缺省 `a11_center.db`）打开既有资源调度中心。
/// 与旧 `init_db()` 的区别：库不存在时报错退出，绝不自建资源调度中心。
pub fn open_db() -> Result<Connection> {
    let db_path = identity_db_path();
    open_db_at(&db_path)
}

/// 登录行：id / password / name / phone / email
pub type LoginRow = (i64, String, String, String, String);

/// email 可 NULL，读取时归一为空串，避免调用方处理 Option。
const LOGIN_COLS: &str =
    "SELECT id, password, name, phone, COALESCE(email,'') FROM users";

fn query_login_rows(
    db: &Connection,
    where_clause: &str,
    value: rusqlite::types::Value,
) -> Result<Vec<LoginRow>> {
    let sql = format!("{LOGIN_COLS} WHERE {where_clause}");
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params![value], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 号码直登（2026-11-28 定稿）：号码 = 用户 id 本身（kind=0x0000 + 48 位毫秒）。
///
/// 合法号码范围 `0 ≤ n < [`NUMBER_LIMIT`]`；越界（非数字 / 负数 / 超界）直接判
/// 「号码不存在」，不进入 argon2 校验（`api_auth::login` 对未命中统一处理）。
/// PANGU = 11 也走号码登录，无特殊登录分支。
pub const NUMBER_LIMIT: u64 = 1u64 << 48;

/// 把登录输入解析为号码：纯十进制数字（可含前导零）→ u64；其余 → None。
///
/// 位数上限取 20 位：超过 NUMBER_LIMIT 的都会被调用方判越界，同时防解析溢出。
pub fn parse_login_number(input: &str) -> Option<u64> {
    let t = input.trim();
    if t.is_empty() || t.len() > 20 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u64>().ok()
}

/// 号码显示格式：4 位一组、空格分隔（借鉴手机号的分段记忆规则）。
///
/// 当前号码为 12 位 → `8501 2345 6789`；11 号（PANGU）与 ≤4 位号码原样显示。
pub fn group_digits(s: &str) -> String {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.len() <= 4 {
        return d;
    }
    d.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 按工号定位用户（2026-11-28 定稿：登录标识彻底单一化，仅认工号）。
///
/// 工号 = 用户 `id` 本身（TimeId 生成），纯数字且 < 2^48 直查主键 `id=?1`；
/// 越界 / 非数字 / 未命中统一返回错误（不进 argon2，`api_auth::login` 对外
/// 统一口径「工号或密码错误」防枚举）。
pub fn find_login(db: &Connection, input: &str) -> Result<LoginRow> {
    let n = parse_login_number(input).ok_or_else(|| anyhow!("工号或密码错误"))?;
    if n >= NUMBER_LIMIT {
        return Err(anyhow!("工号不存在"));
    }
    let rows = query_login_rows(db, "id=?1", rusqlite::types::Value::Integer(n as i64))?;
    rows.into_iter()
        .next()
        .ok_or_else(|| anyhow!("工号或密码错误"))
}

/// 该用户 ID 是否为创世种子 PANGU（线上 id 形态比较）。
pub fn is_pangu(uid: &str) -> bool {
    uid == to_wire(PANGU_ID)
}

// ============================================================
// 测试：建库归属、号码直登
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{IdKind, DEPARTMENT_ROOT_ID};
    use crate::util::hash_password;

    #[test]
    fn create_db_creates_missing_parent_dirs() {
        let root = std::env::temp_dir().join(format!(
            "a11_create_dir_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let nested = root.join("level1").join("level2");
        assert!(!nested.exists(), "前置：父目录必须尚不存在");
        let db_path = nested.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        // 选中的路径正确、但目录还没建时，建库应自动新建整条父目录链。
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();
        drop(conn);
        assert!(nested.is_dir(), "建库前应自动新建多层父目录");
        assert!(db_path.is_file(), "中心库文件应落在新目录中");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn flow_db_has_flows_and_targets_and_old_main_gone() {
        let dir = std::env::temp_dir().join(format!(
            "a11_flow_db_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        // 独立流程库：三张表（flows + 本层目标 flow_targets + 回程 flow_returns）。
        let tables: Vec<String> = conn
            .prepare("SELECT name FROM flow.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tables,
            vec![
                "flow_returns".to_string(),
                "flow_targets".to_string(),
                "flows".to_string(),
            ],
            "流程库 = flows + flow_targets + flow_returns"
        );
        let cols: Vec<String> = conn
            .prepare("PRAGMA flow.table_info(flows)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            cols,
            vec![
                "owner_id".to_string(),
                "id".to_string(),
                "type_id".to_string(),
                "logic".to_string(),
                "payload".to_string(),
            ],
            "5 列顺序：owner_id/id/type_id/logic/payload"
        );
        let tcols: Vec<String> = conn
            .prepare("PRAGMA flow.table_info(flow_targets)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            tcols,
            vec!["owner_id".to_string(), "id".to_string(), "to_id".to_string()],
            "目标表：owner_id/id/to_id"
        );
        let rcols: Vec<String> = conn
            .prepare("PRAGMA flow.table_info(flow_returns)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            rcols,
            vec![
                "seq".to_string(),
                "owner_id".to_string(),
                "flow_id".to_string(),
                "id".to_string(),
                "next_id".to_string(),
                "payload".to_string(),
                "created_at".to_string(),
            ],
            "回程表：seq/owner_id/flow_id/id/next_id/payload/created_at（参考 Delta 全量包）"
        );
        // 批次3：调度库 main 内旧的 flows / flow_steps 已随老代码下线移除。
        for old in ["flows", "flow_steps"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name=?1",
                    [old],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "旧表 main.{old} 不应再建");
        }
        drop(conn);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn department_schema_default_uses_department_kind() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let default: String = conn
            .query_row(
                "SELECT dflt_value FROM pragma_table_info('departments') WHERE name='parent_id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(default.parse::<i64>().unwrap(), DEPARTMENT_ROOT_ID);
        assert_ne!(default, "0", "根的高位必须是 Department=0x0004");
    }

    /// 建库播种的账号：11 号盘古 + 1 号资产工具匿名用户（密码 1 可校验）。
    #[test]
    fn db_create_seeds_pangu_and_asset_anonymous_user() {
        use crate::util::verify_password;
        let dir = std::env::temp_dir().join(format!(
            "a11_anon_seed_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        let rows: Vec<(i64, String, String)> = conn
            .prepare("SELECT id,password,name FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows.len(), 2, "创世账号 + 资产匿名账号");
        // PANGU(11) 与资产匿名(1) 按 id 排序：1 在前、11 在后
        assert_eq!(rows[0].0, ASSET_ANON_ID);
        assert_eq!(rows[1].0, PANGU_ID);
        assert_eq!(rows[0].2, "资产工具匿名用户");
        assert!(
            verify_password(ASSET_ANON_PASSWORD, &rows[0].1),
            "1 号初始密码应为 1（argon2 校验）"
        );
        assert!(!verify_password("wrong", &rows[1].1));

        // 幂等：重开库不覆盖已改密码
        conn.execute(
            "UPDATE users SET password='changed' WHERE id=?1",
            params![ASSET_ANON_ID],
        )
        .unwrap();
        drop(conn);
        let mut ids2 = crate::model::SystemTimeId::new(0);
        let conn2 = create_db_at_slim(db_path.to_str().unwrap(), &mut ids2).unwrap();
        let stored: String = conn2
            .query_row("SELECT password FROM users WHERE id=?1", params![ASSET_ANON_ID], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, "changed", "已有 1 号时不得重置密码");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slim_db_create_passes_verify_and_seeds_readers() {
        // 回归：verify_identity 的 terminals i64 检查曾未按 slim 参数化，
        // 导致瘦身建库报"terminal_kind 应为 INTEGER"（该列已外迁 it_assets）。
        let dir = std::env::temp_dir().join(format!("a11_slim_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);

        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        // terminals 瘦身 11 列（含 llm_option）；IT 资产副本（monitors/it_terminals/it_assets）已废除。
        let t_cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(t_cols.len(), 11, "terminals 瘦身应为 11 列：{t_cols:?}");
        assert!(t_cols.iter().any(|c| c == "llm_option"));
        assert!(!t_cols.iter().any(|c| c == "terminal_kind"));
        for gone in ["monitors", "it_terminals", "it_assets"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [gone],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "IT 资产副本表 {gone} 应已废除");
        }

        // 重开库：open_db_at 自动探测 slim 版并通过校验。
        drop(conn);
        let conn = open_db_at(db_path.to_str().unwrap()).unwrap();
        // 读者表：去 scope 后只存 read 投递行，own 由 resources.owner_id 表达，幂等可重入。
        crate::transfer::ensure_block_readers(&conn).unwrap();
        crate::transfer::ensure_block_readers(&conn).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM main.block_readers", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "读者表初始无 own 行（归属在 resources.owner_id）");
        // 四个锚点资源行随开天播种，owner 全为 PANGU_ID。
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM main.resources WHERE id IN (?1,?2,?3,?4) AND owner_id=?5",
                params![
                    crate::model::RESOURCE_ID_INFO.as_i64(),
                    crate::model::RESOURCE_ID_SCHEDULE.as_i64(),
                    crate::model::RESOURCE_ID_HR.as_i64(),
                    crate::model::RESOURCE_ID_IT.as_i64(),
                    PANGU_ID,
                ],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 4, "四个锚点资源行都应 owner=PANGU_ID 开天代持");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn three_sources_center_and_chain_created_with_full_schema() {
        // 架构定调（2026-12-14）：三源 + 一中心 + 一链 + 一会话。
        // 守护：建库必须在同目录创建 hr/it/info 三源、chain 链库、msg 会话库，
        // 且 info.app_log 与三条增量链结构完整。
        let dir = std::env::temp_dir().join(format!(
            "a11_three_sources_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);

        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        // 三源（人事 / IT / 信息中心）+ 链库物理文件均存在。
        // a11_it.db 是盘古本地 IT 源库（抓本机设备），要建；只是不移交服务器（A11服务不挂 res）。
        // 会话库 a11_message.db 已废除，不再建。
        for p in [
            hr_db_path(db_path.to_str().unwrap()),
            resource_db_path(db_path.to_str().unwrap()),
            info_db_path(db_path.to_str().unwrap()),
            chain_db_path(db_path.to_str().unwrap()),
        ] {
            assert!(p.exists(), "库文件缺失：{}", p.display());
        }
        assert!(!message_db_path(db_path.to_str().unwrap()).exists(), "会话库已废除，不应建");
        // IT 源库必须是完整 24 列 terminals（补录函数写全部资产列），不是 slim 11 列。
        let it_cols: Vec<String> = conn
            .prepare("PRAGMA res.table_info(terminals)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();
        assert_eq!(it_cols.len(), 24, "IT 源库 terminals 应为 full 24 列：{it_cols:?}");
        // 旧四源库文件不再创建（资源管理源已并入中心、日志源改名信息中心）。
        assert!(!db_path.with_file_name("a11_resource.db").exists(), "不应再建 a11_resource.db");
        assert!(!db_path.with_file_name("a11_log.db").exists(), "不应再建 a11_log.db");

        // 信息中心源库：app_log 完整结构（含索引）。
        let info_cols: Vec<String> = conn
            .prepare("PRAGMA info.table_info(app_log)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        for c in ["id", "level", "source", "event", "subject", "detail"] {
            assert!(info_cols.iter().any(|x| x == c), "info.app_log 缺列 {c}");
        }

        // 增量链库：四链已合并为单表 deltas + history + cursors。
        for t in ["deltas", "deltas_history", "cursors"] {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM chain.sqlite_master WHERE type='table' AND name=?1",
                    params![t],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "chain 库缺表 {t}");
        }

        // 重开库：open_db_at 必须能挂载三源+链并通过校验（第一批运行副本仍在 main）。
        drop(conn);
        let conn = open_db_at(db_path.to_str().unwrap()).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM info.app_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "信息中心源库初始应为空");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_db_paths_are_next_to_identity_db() {
        let dir = std::env::temp_dir().join("a11_path_helper_test");
        let id = dir.join(DB_PATH);
        // IT/HR 源库在独立资源区（安装目录同级的 <name>-resources）。
        let area = std::env::temp_dir().join("a11_path_helper_test-resources");
        assert_eq!(
            resource_db_path(id.to_str().unwrap()),
            area.join("it").join(RESOURCE_DB_FILE)
        );
        assert_eq!(
            hr_db_path(id.to_str().unwrap()),
            area.join("hr").join(HR_DB_FILE)
        );
        assert_eq!(info_db_path(id.to_str().unwrap()), dir.join(INFO_DB_FILE));
        assert_eq!(chain_db_path(id.to_str().unwrap()), dir.join(CHAIN_DB_FILE));
        // 相对路径（无父目录）时回落为当前目录的资源区。
        assert_eq!(
            resource_db_path(DB_PATH),
            std::path::PathBuf::from("a11-resources").join("it").join(RESOURCE_DB_FILE)
        );
    }

    #[test]
    fn parse_login_number_basic() {
        assert_eq!(parse_login_number("850123456789"), Some(850_123_456_789));
        assert_eq!(parse_login_number(" 0 "), Some(0));
        assert_eq!(parse_login_number("000000000000"), Some(0)); // 前导零
        assert_eq!(parse_login_number(""), None);
        assert_eq!(parse_login_number("-1"), None);
        assert_eq!(parse_login_number("8501 2345 6789"), None); // 含空格不算纯数字
        assert_eq!(parse_login_number("abc"), None);
        // 超长数字串不解析（防溢出），交由调用方按"不存在"处理
        assert_eq!(parse_login_number(&"9".repeat(21)), None);
    }

    #[test]
    fn group_digits_format() {
        assert_eq!(group_digits("850123456789"), "8501 2345 6789");
        assert_eq!(group_digits("12345678"), "1234 5678");
        assert_eq!(group_digits("1234"), "1234");
        assert_eq!(group_digits("0"), "0");
    }

    #[test]
    fn terminal_macs_wired_first_then_value_asc_and_prefix_stripped() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let tid = 41i64;

        // 上报顺序：无线、有线、WiFi；录入应按有线 → 无线按值升序（11… < 66…）。
        let reported = [
            "无线66-77-88-99-AA-BB",
            "AA-BB-CC-DD-EE-FF",
            "wifi 11-22-33-44-55-66",
        ];
        let entries: Vec<crate::MacEntry> = reported
            .iter()
            .filter_map(|s| crate::MacEntry::from_text(s))
            .collect();
        assert_eq!(entries.len(), 3);
        let mut next = 2000;
        replace_terminal_macs(&conn, tid, &entries, || {
            let id = next;
            next += 1;
            id
        })
        .unwrap();

        let rows: Vec<(i64, i64)> = conn
            .prepare(
                "SELECT mac, net_type FROM terminal_macs \
                 WHERE terminal_id=?1 ORDER BY id",
            )
            .unwrap()
            .query_map(params![tid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (0xAABBCCDDEEFFi64, 0),
                (0x112233445566i64, 1),
                (0x66778899AABBi64, 1),
            ]
        );
        // 读出即 i64 规范串（数值升序），与上报侧 Anchors 同口径，直接比 i64。
        assert_eq!(
            load_terminal_macs(&conn, tid).unwrap(),
            crate::terminal::normalize_i64_values(&[0xAABBCCDDEEFF, 0x112233445566, 0x66778899AABB])
        );
        // Anchors 上报规范化（带无线前缀）与读库 i64 串完全一致。
        let fp = crate::terminal::Anchors::new(
            "", "", crate::I64::default(),
            "无线66-77-88-99-AA-BB,AA-BB-CC-DD-EE-FF,wifi 11-22-33-44-55-66",
            "",
        );
        assert_eq!(load_terminal_macs(&conn, tid).unwrap(), fp.mac_set);

        let cols: Vec<(String, String)> = conn
            .prepare("PRAGMA table_info(terminal_macs)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert!(cols.iter().any(|(n, t)| n == "mac" && t == "INTEGER"));
        assert!(cols.iter().any(|(n, _)| n == "net_type"));
        assert!(!cols.iter().any(|(n, _)| n == "seq"));
    }

    #[test]
    fn terminal_disks_sorted_ssd_first_capacity_desc() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let tid = 42i64;

        // 上报顺序：机械512G、机械2T、固态256G、固态1T；录入应按固态1T、固态256G、机械2T、机械512G。
        let mut next = 1000;
        let disks = vec![
            crate::DiskEntry::new("H1", "512GB", crate::DiskType::Hdd),
            crate::DiskEntry::new("H2", "2TB", crate::DiskType::Hdd),
            crate::DiskEntry::new("H3", "256GB SSD", crate::DiskType::Ssd),
            crate::DiskEntry::new("H4", "1TB SSD", crate::DiskType::Ssd),
        ];
        replace_terminal_disks(&conn, tid, &disks, || {
            let id = next;
            next += 1;
            id
        })
        .unwrap();

        let rows: Vec<(String, String, i64)> = conn
            .prepare(
                "SELECT serial, capacity, disk_type FROM terminal_disks \
                 WHERE terminal_id=?1 ORDER BY id",
            )
            .unwrap()
            .query_map(params![tid], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)?))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["H4", "H3", "H2", "H1"]
        );
        assert_eq!(
            rows.iter().map(|r| r.2).collect::<Vec<_>>(),
            [1, 1, 0, 0]
        );
        assert_eq!(rows[0].1, "1TB SSD");
        assert_eq!(load_terminal_disks(&conn, tid).unwrap(), "H4,H3,H2,H1");

        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(terminal_disks)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert!(cols.contains(&"disk_type".to_string()));
        assert!(!cols.contains(&"seq".to_string()));
    }

    #[test]
    fn anchor_tables_store_ids_enum_as_i64() {
        // IT 资产副本（含 monitors）已废除；认定锚点 macs/disks 仍保留在 main。
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&it_ledger_schema()).unwrap();
        for (table, int_cols) in [
            ("terminal_macs", vec!["mac", "net_type"]),
            ("terminal_disks", vec!["disk_type"]),
        ] {
            let cols: Vec<(String, String)> = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap()
                .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
                .unwrap();
            for name in int_cols {
                assert!(
                    cols.iter().any(|(n, t)| n == &name && t == "INTEGER"),
                    "{table}.{name} 应为 INTEGER(i64)"
                );
            }
        }
        // monitors 表已随 IT 资产副本废除
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='monitors'",
                [], |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "monitors 不应被重建");
    }

    #[test]
    fn terminals_store_owner_as_i64_id_and_no_department() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let cols: Vec<(String, String)> = conn
            .prepare("PRAGMA table_info(terminals)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        for name in ["terminal_kind", "owner", "purchase_date"] {
            assert!(
                cols.iter().any(|(n, t)| n == name && t == "INTEGER"),
                "terminals.{name} 应为 INTEGER(i64)"
            );
        }
        assert!(
            !cols.iter().any(|(n, _)| n == "department"),
            "部门归属已走 department_members 反查，terminals 不应再存 department"
        );
        assert!(
            !cols.iter().any(|(n, _)| n == "disk_capacity"),
            "硬盘容量已移入 terminal_disks，主表不应再存 disk_capacity"
        );
        let user_id = 850123456789i64;
        conn.execute(
            "INSERT INTO terminals (id, owner) VALUES (?1, ?2)",
            params![1i64, user_id],
        )
        .unwrap();
        let got: i64 = conn
            .query_row("SELECT owner FROM terminals WHERE id=1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(got, user_id);
    }

    #[test]
    fn guid_be_blob_migrates_to_i128_le_once() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE terminals (id INTEGER PRIMARY KEY, machine_guid BLOB, system_uuid BLOB);",
        )
        .unwrap();
        let guid = "0ea3ea04-b02a-4155-a749-0e34802eca66";
        let uuid = "904F8C2B-2DA2-EC11-A283-D8BBC1C1BDA2".to_lowercase();
        // 旧库按 GUID 文本顺序（大端）存 16 字节
        let be_guid = crate::I128::from_hex(guid).to_le_bytes().iter().rev().copied().collect::<Vec<_>>();
        let be_uuid = crate::I128::from_hex(&uuid).to_le_bytes().iter().rev().copied().collect::<Vec<_>>();
        c.execute("INSERT INTO terminals VALUES (1, ?1, ?2)", params![be_guid, be_uuid]).unwrap();
        let before: rusqlite::types::Value = c.query_row("SELECT machine_guid FROM terminals", [], |r| r.get(0)).unwrap();
        assert_ne!(crate::util::guid_hex_from_value(&before), guid); // 迁移前按小端解会读错

        ensure_guid_le_format(&c, "main").unwrap();
        let g: rusqlite::types::Value = c.query_row("SELECT machine_guid FROM terminals", [], |r| r.get(0)).unwrap();
        let u: rusqlite::types::Value = c.query_row("SELECT system_uuid FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(crate::util::guid_hex_from_value(&g), guid);
        assert_eq!(crate::util::guid_hex_from_value(&u), uuid);
        assert_eq!(crate::I128::from_sql(&g), Some(crate::I128::from_hex(guid)));
        // 幂等：再跑一次不反序回去
        ensure_guid_le_format(&c, "main").unwrap();
        let g2: rusqlite::types::Value = c.query_row("SELECT machine_guid FROM terminals", [], |r| r.get(0)).unwrap();
        assert_eq!(crate::util::guid_hex_from_value(&g2), guid);
    }

    #[test]
    fn pangu_reopens_db_and_removes_legacy_fallback_terminal() {
        let dir = std::env::temp_dir().join(format!(
            "a11_fallback_cleanup_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path_s = dir.join(DB_PATH).to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(1);
        {
            let conn = create_db_at(&path_s, &mut ids).unwrap();
            conn.execute(
                "INSERT INTO main.terminals \
                 (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
                 VALUES (?1,x'','',0,0,'',0,0,0,'[]')",
                params![crate::terminal::TERMINAL_FALLBACK_ID],
            )
            .unwrap();
        }
        {
            let conn = create_db_at(&path_s, &mut ids).unwrap();
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM terminals WHERE id=?1",
                    params![crate::terminal::TERMINAL_FALLBACK_ID],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 0, "旧库残留兜底行应由盘古重开清除");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn pangu_creates_three_dbs_and_server_only_opens() {
        let dir = std::env::temp_dir().join(format!(
            "a11_pangu_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_center.db");
        let path_s = id_path.to_string_lossy().to_string();

        // 只有盘古能建库：资源调度中心 5 表（无会话表）+ 会话库 4 表，PANGU 已注入、终端表无兜底行。
        let mut ids = SystemTimeId::new(1);
        {
            let conn = create_db_at(&path_s, &mut ids).unwrap();
            let pangu: i64 = conn
                .query_row("SELECT COUNT(*) FROM users WHERE id=?1", params![PANGU_ID], |r| r.get(0))
                .unwrap();
            assert_eq!(pangu, 1, "PANGU 应由盘古注入");
            let fallback: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM terminals WHERE id=?1",
                    params![crate::terminal::TERMINAL_FALLBACK_ID],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fallback, 0, "兜底终端只作协议常量，不应落库");
            // 群=部门、好友=员工：principal 由 departments/users + relations 表达；
            // department_members / v_relations 为派生视图，非物理表。
            for table in ["departments", "relations"] {
                assert_eq!(count_table(&conn, "main", table).unwrap(), 1, "组织表应在中心库");
            }
            for view in ["department_members", "v_relations"] {
                let n: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM main.sqlite_master WHERE type='view' AND name=?1",
                    params![view], |r| r.get(0),
                ).unwrap();
                assert_eq!(n, 1, "组织视图应在中心库");
            }
            // 会话库整体废除：正文/游标/独立组表都不应出现在中心库。
            // 批次3 起旧流程表 flows / flow_steps 也移除，流程单只在 flow.flows。
            for table in [
                "messages",
                "msg_cursors",
                "groups",
                "flows",
                "flow_steps",
            ] {
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0, "{table} 已废除");
            }
            // v3.7：app_log 真源在信息中心 info，中心 main 为运行副本。
            assert_eq!(count_table(&conn, "main", APP_LOG_TABLE).unwrap(), 1);
            assert_eq!(count_table(&conn, "info", APP_LOG_TABLE).unwrap(), 1);
            // app_log 列：id 自带时间（无独立 ts 列），盘古写建库审计、A11服务续写。
            let cols: Vec<String> = conn
                .prepare("PRAGMA main.table_info(app_log)")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(cols, ["id", "level", "source", "event", "subject", "detail"]);
            // 人事库独立 db（hr schema）：六张人事表由盘古先建；身份副本不保留人事表。
            for table in ["hr_staff", "hr_leave", "hr_contract", "hr_position", "hr_change", "hr_certificate"] {
                assert_eq!(count_table(&conn, "hr", table).unwrap(), 1, "缺少人事表 hr.{table}");
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0, "人事表不应留在身份副本");
            }
            // IT 资产副本已废除：it_terminals / monitors / it_assets 不应存在；
            // 认定锚点 macs / disks 保留。
            assert_eq!(count_table(&conn, "main", "it_terminals").unwrap(), 0);
            assert_eq!(count_table(&conn, "main", "monitors").unwrap(), 0);
            assert_eq!(count_table(&conn, "main", "terminal_macs").unwrap(), 1);
            assert_eq!(count_table(&conn, "main", "terminal_disks").unwrap(), 1);
            let it_cols: Vec<String> = conn
                .prepare("PRAGMA main.table_info(terminals)")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            for col in ["cpu_model", "brand_model", "memory", "asset_no", "purchase_date"] {
                assert!(it_cols.iter().any(|c| c == col), "full 版 terminals 缺少列 {col}");
            }
            // hr_staff 与 hr_leave 列必须完全一致（整行归档 + UNION 视图前提）。
            let cols_of = |t: &str| -> Vec<String> {
                conn.prepare(&format!("PRAGMA hr.table_info({t})"))
                    .unwrap()
                    .query_map([], |r| r.get::<_, String>(1))
                    .unwrap()
                    .collect::<std::result::Result<_, _>>()
                    .unwrap()
            };
            assert_eq!(cols_of("hr_staff"), cols_of("hr_leave"), "hr_staff/hr_leave 列须一致");
            // 关键列存在性
            let sc = cols_of("hr_staff");
            for col in ["user_id", "dept_id", "id_card_i64", "native_code", "leave_time", "audit"] {
                assert!(sc.iter().any(|c| c == col), "hr_staff 缺少列 {col}");
            }
            // 已废弃列不得出现
            for col in ["terminal_sn", "disk_capacity", "sex", "seq", "state"] {
                assert!(!sc.iter().any(|c| c == col), "hr_staff 不应含列 {col}");
            }
        }

        // A11服务只打开：文件已存在时可读；再开仍幂等。
        {
            let conn = open_db_at(&path_s).unwrap();
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 2, "盘古 + 资产工具匿名用户");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 建库期投影：人事源库（hr）写入 → project_sources_from_hr → 身份副本（main）得到人员/部门；
    /// 设备由握手 / IT 确认流程直接写 11 列 terminals，不再经 it_terminals 回投影。
    #[test]
    fn project_sources_from_hr_builds_identity_copy() {
        let dir = std::env::temp_dir().join(format!(
            "a11_project_sources_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_center.db");
        let path_s = id_path.to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(0);
        let conn = create_db_at_slim(&path_s, &mut ids).unwrap();

        // 人事源库写入一名员工 + 一个部门。
        let uid = ids.next_id(IdKind::User).as_i64();
        let did = ids.next_id(IdKind::Department).as_i64();
        conn.execute(
            "INSERT INTO hr.users (id,password,name,primary_dept) VALUES (?1,'x','张三',?2)",
            params![uid, did],
        ).unwrap();
        conn.execute(
            "INSERT INTO hr.departments (id,name,parent_id) VALUES (?1,'研发部',?2)",
            params![did, DEPARTMENT_ROOT_ID],
        ).unwrap();
        // IT 确认流程直接写 11 列 terminals（锚点 + 归属）；it_terminals 已废除。
        let tid = ids.next_id(IdKind::Terminal).as_i64();
        conn.execute(
            "INSERT INTO main.terminals \
             (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
             VALUES (?1,x'0102030405060708090A0B0C0D0E0F10',x'',0,?2,'',0,0,0,'[]')",
            params![tid, uid],
        ).unwrap();

        project_sources_from_hr(&conn).unwrap();

        // 身份副本得到人员/归属，但不保留资产列；部门走 department_members 反查。
        let (name, owner): (String, i64) = conn.query_row(
            "SELECT u.name, t.owner FROM main.users u \
             JOIN main.terminals t ON t.owner=u.id WHERE u.id=?1",
            params![uid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        let dept: i64 = conn.query_row(
            "SELECT dept_id FROM main.department_members WHERE user_id=?1 LIMIT 1",
            params![uid],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(name, "张三");
        assert_eq!(dept, did);
        assert_eq!(owner, uid);
        let cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(!cols.iter().any(|c| c == "cpu_model"), "身份副本不应保留资产列");
        assert!(cols.iter().any(|c| c == "machine_guid"), "身份副本必须保留认定锚点");
        // 种子 1/PANGU(11) 不被人事投影覆盖。
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.users WHERE id IN (?1,?2)",
            params![ASSET_ANON_ID, PANGU_ID],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 运行期投影（用户 2026-12-20 定调）：服务器读 chain.deltas 的 HR/IT 全量包，
    /// 解析出人员/部门/设备锚点写进中心副本——服务器不再依赖本地 hr 源库数据。
    #[test]
    fn project_sources_reads_hr_and_it_full_blocks_from_chain() {
        use crate::model::{
            block_id_to_wire, ChangeOp, Delta, RawChange, RESOURCE_ID_HR, RESOURCE_ID_IT,
        };
        let dir = std::env::temp_dir().join(format!(
            "a11_chain_project_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_center.db");
        let path_s = id_path.to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(0);
        let mut conn = create_db_at_slim(&path_s, &mut ids).unwrap();

        let uid = ids.next_id(IdKind::User).as_i64();
        let did = ids.next_id(IdKind::Department).as_i64();
        let tid = ids.next_id(IdKind::Terminal).as_i64();
        let pkg_tid = ids.next_id(IdKind::Terminal).as_i64(); // IT 包里的 id 与中心库历史 id 不同
        let guid = "0a0b0c0d0e0f10111213141516171819";
        let uuid = "1a1b1c1d1e1f20212223242526272829";
        // 中心库预置一台同 GUID、旧 id 的设备（历史遗留：两套 id 生成）。
        conn.execute(
            "INSERT INTO main.terminals \
             (id,machine_guid,system_uuid,cpu,owner,owner_suffix,state,edit_mask,last_hello,audit) \
             VALUES (?1,?2,x'',0,0,'',0,0,0,'[]')",
            params![tid, crate::util::guid_text_to_blob(guid)],
        ).unwrap();

        // 构造 HR 全量包：一名员工 + 一个部门（与 dispatch::hr_payload 同构）。
        let hr_doc = serde_json::json!({
            "kind": "user",
            "user": {"id": uid, "password": "hash", "name": "李四", "phone": "138", "email": "li@x.cn", "primary_dept": did},
            "departments": [{"id": did, "name": "市场部", "parent_id": DEPARTMENT_ROOT_ID}],
            "staff": null,
        });
        let hr_changes = vec![RawChange::new(ChangeOp::Update, RESOURCE_ID_HR.as_i64(), hr_doc.to_string().into_bytes())];
        let hr_block = Delta::from_value(
            RESOURCE_ID_HR,
            crate::model::SystemTimeId::new(0).to_id(IdKind::Delta),
            crate::model::SystemTimeId::new(1000).to_id(IdKind::Delta),
            &hr_changes,
        ).unwrap();

        // 构造 IT 全量包：一台设备锚点（与 dispatch::it_payload 同构）。
        let it_doc = serde_json::json!({
            "kind": "asset",
            "terminal": {
                "id": pkg_tid, "machine_guid": guid, "system_uuid": uuid, "cpu": 7,
                "owner": uid, "owner_suffix": "", "state": 0, "edit_mask": 0,
                "last_hello": 2000, "audit": "[]",
            },
            "asset": null,
            "macs": [{"mac": 123456789012i64, "net_type": 0}],
            "disks": [{"serial": "SN-1", "capacity": "512GB SSD", "disk_type": 1}],
        });
        let it_changes = vec![RawChange::new(ChangeOp::Update, RESOURCE_ID_IT.as_i64(), it_doc.to_string().into_bytes())];
        let it_block = Delta::from_value(
            RESOURCE_ID_IT,
            crate::model::SystemTimeId::new(0).to_id(IdKind::Delta),
            crate::model::SystemTimeId::new(1000).to_id(IdKind::Delta),
            &it_changes,
        ).unwrap();

        for block in [&hr_block, &it_block] {
            conn.execute(
                "INSERT INTO chain.deltas (resource_id,id,next_id,payload,created_at) \
                 VALUES (?1,'0',?2,?3,1)",
                params![
                    block_id_to_wire(block.resource_id.as_i64()),
                    block_id_to_wire(block.next_id.time_bits()),
                    serde_json::to_string(block).unwrap(),
                ],
            ).unwrap();
        }

        project_sources(&mut conn).unwrap();

        // 人员/部门/成员关系从 HR 包还原。
        let (name, phone): (String, String) = conn.query_row(
            "SELECT name,phone FROM main.users WHERE id=?1",
            params![uid], |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!(name, "李四");
        assert_eq!(phone, "138");
        let dept: i64 = conn.query_row(
            "SELECT dept_id FROM main.department_members WHERE user_id=?1",
            params![uid], |r| r.get(0),
        ).unwrap();
        assert_eq!(dept, did);
        let dname: String = conn.query_row(
            "SELECT name FROM main.departments WHERE id=?1", params![did], |r| r.get(0),
        ).unwrap();
        assert_eq!(dname, "市场部");

        // 设备锚点按 MachineGuid 命中既有行（保留中心库历史 id=tid，不新增 pkg_tid 行）。
        let (owner, last_hello, suuid): (i64, i64, Vec<u8>) = conn.query_row(
            "SELECT owner,last_hello,system_uuid FROM main.terminals WHERE id=?1",
            params![tid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(owner, uid, "包里的 owner 应更新到同 GUID 的既有设备");
        assert_eq!(last_hello, 2000);
        assert_eq!(suuid, crate::util::guid_text_to_blob(uuid));
        let term_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.terminals", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(term_count, 1, "同 GUID 设备不应因投影产生第二行");

        // 指纹锚点随 IT 包投影，并归位到中心库实际 terminal_id。
        let mac: i64 = conn.query_row(
            "SELECT mac FROM main.terminal_macs WHERE terminal_id=?1", params![tid], |r| r.get(0),
        ).unwrap();
        assert_eq!(mac, 123456789012, "MAC 指纹应随 IT 全量包投影到既有终端");
        let serial: String = conn.query_row(
            "SELECT serial FROM main.terminal_disks WHERE terminal_id=?1", params![tid], |r| r.get(0),
        ).unwrap();
        assert_eq!(serial, "SN-1", "硬盘指纹应随 IT 全量包投影到既有终端");

        // 种子账号未被投影冲掉。
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.users WHERE id IN (?1,?2)",
            params![ASSET_ANON_ID, PANGU_ID], |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 开天铺路（2026-12-21 定调）：seed_chain_full_and_project 把全量包本地写进链库后，
    /// 由 project_sources 从链库投影出创世账号 1/11 与本机设备——严格走「源库→链库→中心库」，
    /// 中心库不留直接注入旁路；重复铺路（全量包）应幂等、链库每资源恒 1 条。
    #[test]
    fn bootstrap_seed_chain_projects_seeds_and_terminal() {
        use crate::model::{
            ChangeOp, Delta, RawChange, RESOURCE_ID_HR, RESOURCE_ID_IT, SystemTimeId,
        };
        let dir = std::env::temp_dir().join(format!(
            "a11_bootstrap_chain_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path_s = dir.join("a11_center.db").to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(0);
        let mut conn = create_db_at_slim(&path_s, &mut ids).unwrap();

        // 模拟「创世账号写 HR 源库」：从中心库 seed 原样搬运 1/11（含密码哈希）。
        conn.execute(
            "INSERT OR IGNORE INTO hr.users (id,password,name,phone,email) \
             SELECT id,password,name,phone,email FROM main.users WHERE id IN (?1,?2)",
            params![ASSET_ANON_ID, PANGU_ID],
        ).unwrap();

        // HR 全量包（含 1/11 种子）：与 dispatch::build_hr_full_with_seeds 同构。
        let mut hr_changes = Vec::new();
        for seed in [ASSET_ANON_ID, PANGU_ID] {
            let doc = serde_json::json!({
                "kind":"user",
                "user":{"id":seed,"password":"hash","name":"seed","phone":"","email":null},
                "departments":[],"staff":null
            });
            hr_changes.push(RawChange::new(ChangeOp::Update, RESOURCE_ID_HR.as_i64(), doc.to_string().into_bytes()));
        }
        let hr_block = Delta::from_value(
            RESOURCE_ID_HR,
            SystemTimeId::new(0).to_id(IdKind::Delta),
            SystemTimeId::new(1000).to_id(IdKind::Delta),
            &hr_changes,
        ).unwrap();

        // IT 全量包（本机设备，owner=PANGU）。
        let tid = ids.next_id(IdKind::Terminal).as_i64();
        let guid = "0a0b0c0d0e0f10111213141516171819";
        let it_doc = serde_json::json!({
            "kind":"asset",
            "terminal":{
                "id":tid,"machine_guid":guid,"system_uuid":"","cpu":0,
                "owner":PANGU_ID,"owner_suffix":"","state":0,"edit_mask":0,
                "last_hello":1000,"audit":"[]"
            },
            "asset":null,
            "macs":[{"mac":987654321012i64,"net_type":1}],
            "disks":[{"serial":"BOOT-SN","capacity":"1TB SSD","disk_type":1}]
        });
        let it_changes = vec![RawChange::new(ChangeOp::Update, RESOURCE_ID_IT.as_i64(), it_doc.to_string().into_bytes())];
        let it_block = Delta::from_value(
            RESOURCE_ID_IT,
            SystemTimeId::new(0).to_id(IdKind::Delta),
            SystemTimeId::new(1000).to_id(IdKind::Delta),
            &it_changes,
        ).unwrap();

        // 铺路：本地写链库 + 投影；重复一次验证全量包幂等（每资源恒 1 条 delta）。
        // 留痕按A11服务上传口径：本机 GUID + 盘古工号 wire，不再写 'pangu' 占位串。
        for _ in 0..2 {
            seed_chain_full_and_project(&mut conn, &hr_block, 1, guid, "11").unwrap();
            seed_chain_full_and_project(&mut conn, &it_block, 1, guid, "11").unwrap();
        }

        // 链库每资源恒 1 条，旧链进历史表。
        for rid in [RESOURCE_ID_HR, RESOURCE_ID_IT] {
            let wire = crate::model::block_id_to_wire(rid.as_i64());
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM chain.deltas WHERE resource_id=?1",
                params![wire], |r| r.get(0),
            ).unwrap();
            assert_eq!(n, 1, "全量包重复铺路应清底、链库每资源恒 1 条");
            let h: i64 = conn.query_row(
                "SELECT COUNT(*) FROM chain.deltas_history WHERE resource_id=?1",
                params![wire], |r| r.get(0),
            ).unwrap();
            assert_eq!(h, 1, "被清底的旧全量包应进历史表");
        }

        // 中心库投影出 1/11 账号与本机设备（owner=PANGU）。
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.users WHERE id IN (?1,?2)",
            params![ASSET_ANON_ID, PANGU_ID], |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 2, "铺路应经链库投影保留 1/11 创世账号");
        let owner: i64 = conn.query_row(
            "SELECT owner FROM main.terminals WHERE machine_guid=?1",
            params![crate::util::guid_text_to_blob(guid)], |r| r.get(0),
        ).unwrap();
        assert_eq!(owner, PANGU_ID, "投影出的本机设备 owner 应为 PANGU，判权链闭合");
        let (device, uploader): (String, String) = conn.query_row(
            "SELECT device_id,uploader FROM chain.deltas WHERE resource_id=?1",
            params![crate::model::block_id_to_wire(RESOURCE_ID_IT.as_i64())],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        assert_eq!(device, guid, "铺路链库应写本机设备 GUID");
        assert_eq!(uploader, "11", "铺路链库应写盘古工号 wire");
        let mac_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.terminal_macs WHERE terminal_id=?1", params![tid], |r| r.get(0),
        ).unwrap();
        assert_eq!(mac_count, 1, "铺路应把 IT 包里的 MAC 指纹投影进中心库");
        let serial: String = conn.query_row(
            "SELECT serial FROM main.terminal_disks WHERE terminal_id=?1", params![tid], |r| r.get(0),
        ).unwrap();
        assert_eq!(serial, "BOOT-SN", "铺路应把 IT 包里的硬盘指纹投影进中心库");

        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_refuses_missing_identity_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_open_missing_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("no_such_identity.db");
        let err = open_db_at(&path.to_string_lossy()).unwrap_err();
        assert!(
            err.to_string().contains("盘古"),
            "报错应提示用盘古建库：{err}"
        );
        assert!(!path.exists(), "A11服务不得创建资源调度中心文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_refuses_legacy_identity_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_open_legacy_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("legacy.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, password_hash TEXT, role TEXT);",
            )
            .unwrap();
        }
        let before: Vec<u8> = std::fs::read(&path).unwrap();
        let err = open_db_at(&path.to_string_lossy()).unwrap_err();
        assert!(err.to_string().contains("盘古"), "应提示重建：{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "不得改动旧库结构");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 铁律验证：服务与用户是两个独立单元、库不公用。A11服务开库不挂 HR / IT 源库，
    /// 即使 HR 源库文件不存在也能开库（人事数据只从 chain 投影到 main）。
    #[test]
    fn server_opens_db_without_local_hr_source_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_no_hr_open_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let db_dir = dir.join("service");
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_path = db_dir.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        // 建库期会创建 HR 源库（默认资源区），这是盘古侧行为。
        { let _c = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap(); }
        let hr = hr_db_path(db_path.to_str().unwrap());
        assert!(hr.is_file(), "建库期应创建 HR 源库");
        // 模拟服务/用户分离：A11服务目录旁根本没有 HR 源库。
        std::fs::remove_file(&hr).unwrap();
        let it = resource_db_path(db_path.to_str().unwrap());
        if it.is_file() { std::fs::remove_file(&it).unwrap(); }
        // A11服务仍能开库并通过校验——不再要求本地 HR/IT 源库。
        let conn = open_db_at(db_path.to_str().unwrap()).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM main.users", [], |r| r.get(0)).unwrap();
        assert!(n >= 2, "身份副本用户应可读（种子在 main）");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 铁律验证：两目录分离部署时 HR / IT 源库都落到终端目录资源区，
    /// 服务目录旁不再产生任何源库文件。
    #[test]
    fn create_with_res_roots_puts_hr_and_it_in_terminal_dir() {
        let dir = std::env::temp_dir().join(format!(
            "a11_res_roots_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let service = dir.join("service");
        let terminal = dir.join("terminal");
        std::fs::create_dir_all(&service).unwrap();
        std::fs::create_dir_all(&terminal).unwrap();
        let db_path = service.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        let _conn = create_db_at_with_res_roots(db_path.to_str().unwrap(), &terminal, &mut ids).unwrap();

        let hr_t = hr_db_path_of_dir(&terminal);
        let it_t = resource_db_path_of_dir(&terminal);
        assert!(hr_t.is_file(), "HR 源库应在终端目录资源区：{}", hr_t.display());
        assert!(it_t.is_file(), "IT 源库应在终端目录资源区：{}", it_t.display());
        // 服务目录旁不得产生 HR / IT 源库。
        assert!(!hr_db_path(db_path.to_str().unwrap()).exists(), "服务目录旁不应有 HR 源库");
        assert!(!resource_db_path(db_path.to_str().unwrap()).exists(), "服务目录旁不应有 IT 源库");
        drop(_conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_login_by_number() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let mut ids = SystemTimeId::new(1);
        let hash = hash_password("secret1").unwrap();
        let uid = ids.next_id(IdKind::User).as_i64();
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (?1,?2,?3)",
            rusqlite::params![uid, hash, "张三"],
        )
        .unwrap();

        // 号码 = id 本身
        let row = find_login(&conn, &uid.to_string()).unwrap();
        assert_eq!(row.0, uid);

        // 不存在但未越界：统一「工号或密码错误」口径
        assert!(find_login(&conn, "111111111111").is_err());
        // 非数字（旧标识已关闭）：同样拒绝
        assert!(find_login(&conn, "张三").is_err());
        assert!(find_login(&conn, "13800000001").is_err());
        // 越界：直接判工号不存在（不进 argon2）
        let e = find_login(&conn, &NUMBER_LIMIT.to_string()).unwrap_err();
        assert!(e.to_string().contains("工号不存在"));

        // PANGU 11 号走号码登录（此处手工建表，创世种子由盘古注入）
        let pangu_hash = hash_password("pangu-test").unwrap();
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (?1,?2,'盘古')",
            rusqlite::params![PANGU_ID, pangu_hash],
        )
        .unwrap();
        let p = find_login(&conn, "11").unwrap();
        assert_eq!(p.0, PANGU_ID);
    }

    /// 2026-12-25 组织关系定稿：主部门进实体列，非主关系进 relations；
    /// department_members 视图合并两者，v_relations 由 from_id 高位解出 rel_kind。
    #[test]
    fn org_relations_views_merge_primary_and_extra_and_decode_kind() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        conn.execute_batch(INDEX_SCHEMA).unwrap();
        let d1 = (crate::model::IdKind::Department as i64) << 48 | 1001;
        let d2 = (crate::model::IdKind::Department as i64) << 48 | 1002;
        let d3 = (crate::model::IdKind::Department as i64) << 48 | 1003;
        let u1 = 3001i64; // IdKind::User = 0x0000
        let u2 = 3002i64;
        conn.execute(
            "INSERT INTO departments (id,name,parent_id,kind) VALUES (?1,'设计部',?2,0)",
            params![d1, DEPARTMENT_ROOT_ID],
        ).unwrap();
        conn.execute(
            "INSERT INTO departments (id,name,parent_id,kind) VALUES (?1,'设计一所',?2,0)",
            params![d2, d1],
        ).unwrap();
        conn.execute(
            "INSERT INTO departments (id,name,parent_id,kind) VALUES (?1,'市场办',?2,0)",
            params![d3, DEPARTMENT_ROOT_ID],
        ).unwrap();
        conn.execute(
            "INSERT INTO users (id,password,name,primary_dept) VALUES (?1,'x','张三',?2)",
            params![u1, d2],
        ).unwrap();
        conn.execute(
            "INSERT INTO users (id,password,name,primary_dept) VALUES (?1,'x','李四',?2)",
            params![u2, d1],
        ).unwrap();
        // 仅非主关系进 relations：张三兼任设计部、设计一所兼父挂市场办。
        conn.execute(
            "INSERT INTO relations (from_id,to_id) VALUES (?1,?2),(?3,?4)",
            params![u1, d1, d2, d3],
        ).unwrap();

        let members: Vec<(i64, i64)> = {
            let mut st = conn.prepare("SELECT user_id,dept_id FROM department_members ORDER BY user_id,dept_id").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
                .collect::<std::result::Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(members, vec![(u1, d1), (u1, d2), (u2, d1)]);
        let edges: Vec<(i64, i64, i64)> = {
            let mut st = conn.prepare("SELECT from_id,to_id,rel_kind FROM v_relations ORDER BY from_id").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap()
                .collect::<std::result::Result<Vec<_>, _>>().unwrap()
        };
        assert_eq!(edges, vec![(u1, d1, 2), (d2, d3, 1)]);
        let raw: i64 = conn.query_row("SELECT COUNT(*) FROM relations", [], |r| r.get(0)).unwrap();
        assert_eq!(raw, 2, "主关系不得重复进 relations");
    }

    /// HR 全量包 org 快照补齐无人直接隶属的中间部门，投影后无悬空父节点且不误删会话部门。
    #[test]
    fn project_sources_org_snapshot_repairs_intermediate_departments() {
        use crate::model::{block_id_to_wire, ChangeOp, Delta, RawChange, RESOURCE_ID_HR};
        let dir = std::env::temp_dir().join(format!(
            "a11_org_snapshot_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path_s = dir.join(DB_PATH).to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(0);
        let mut conn = create_db_at_slim(&path_s, &mut ids).unwrap();

        let d_top = (crate::model::IdKind::Department as i64) << 48 | 4001;
        let d_mid = (crate::model::IdKind::Department as i64) << 48 | 4002; // 无人直接隶属
        let d_leaf = (crate::model::IdKind::Department as i64) << 48 | 4003;
        let uid = 5001i64;
        let conv = (crate::model::IdKind::Department as i64) << 48 | 4004;
        conn.execute(
            "INSERT INTO main.departments (id,name,parent_id,kind) VALUES (?1,'测试会话',?2,1)",
            params![conv, DEPARTMENT_ROOT_ID],
        ).unwrap();

        let user_change = RawChange::new(
            ChangeOp::Update,
            RESOURCE_ID_HR.as_i64(),
            serde_json::json!({
                "kind": "user",
                "user": {"id": uid, "password": "x", "name": "张三", "phone": "", "email": "", "primary_dept": d_leaf},
                "departments": [{"id": d_leaf, "name": "结构组", "parent_id": d_mid, "kind": 0}],
                "relations": [],
            }).to_string().into_bytes(),
        );
        let org_change = RawChange::new(
            ChangeOp::Update,
            RESOURCE_ID_HR.as_i64(),
            serde_json::json!({
                "kind": "org",
                "departments": [
                    {"id": d_top, "name": "设计事业部", "parent_id": DEPARTMENT_ROOT_ID, "kind": 0},
                    {"id": d_mid, "name": "设计一所", "parent_id": d_top, "kind": 0},
                    {"id": d_leaf, "name": "结构组", "parent_id": d_mid, "kind": 0}
                ],
                "relations": [],
            }).to_string().into_bytes(),
        );
        let hr_block = Delta::from_value(
            RESOURCE_ID_HR,
            crate::model::SystemTimeId::new(0).to_id(IdKind::Delta),
            crate::model::SystemTimeId::new(1000).to_id(IdKind::Delta),
            &[user_change, org_change],
        ).unwrap();
        conn.execute(
            "INSERT INTO chain.deltas (resource_id,id,next_id,payload,created_at) VALUES (?1,'0',?2,?3,1)",
            params![
                block_id_to_wire(hr_block.resource_id.as_i64()),
                block_id_to_wire(hr_block.next_id.time_bits()),
                serde_json::to_string(&hr_block).unwrap(),
            ],
        ).unwrap();

        project_sources(&mut conn).unwrap();
        let dangling: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.departments d \
             WHERE d.kind=0 AND d.parent_id<>?1 \
               AND NOT EXISTS (SELECT 1 FROM main.departments p WHERE p.id=d.parent_id)",
            params![DEPARTMENT_ROOT_ID],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(dangling, 0, "组织部门不应有悬空父节点");
        let mid: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.departments WHERE id=?1", params![d_mid], |r| r.get(0),
        ).unwrap();
        assert_eq!(mid, 1, "无人直接隶属的中间部门必须保留");
        let conv_left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.departments WHERE id=?1 AND kind=1", params![conv], |r| r.get(0),
        ).unwrap();
        assert_eq!(conv_left, 1, "组织投影不得删除会话部门");
        let rel: i64 = conn.query_row(
            "SELECT COUNT(*) FROM main.relations", [], |r| r.get(0),
        ).unwrap();
        assert_eq!(rel, 0, "主部门不得重复进 relations");
        let _ = std::fs::remove_dir_all(dir);
    }
}
