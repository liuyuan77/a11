//! 运行日志：启动诊断 + 业务审计，落盘到 server.log 并结构化写入身份库 `main.app_log` 表。
//! 盘古建库时写第一条建库审计，服务端日志是它的延续（v3.7 起 app_log 从资源库归位身份库）。
//!
//! GUI 子系统下没有控制台，原来的 `println!` / `eprintln!` 全部不可见，
//! 一旦启动失败（端口占用、库打不开、证书生成失败）用户只会看到"双击没反应"。
//! 这里把启动/关停/错误的关键信息追加写入 exe 同目录的 `server.log`，
//! 控制台构建下同时 `println!`，方便开发期调试。
//!
//! # 结构化入库
//!
//! 纯文本日志「列单一」，不便按级别/来源/事件检索。服务端在 `open_db` 成功后
//! 调 [`attach_log_db`] 注册一个独立连接（WAL，多连接安全），此后：
//! - [`log_line`]  （启动诊断）：写 server.log + `app_log`，source=boot；
//! - [`log_db`]    （业务审计）：由 audit 模块写 a11_audit.log 后转入 `app_log`，source=audit。
//!
//! **`app_log` 表由盘古建库时创建**（见 `a11::db::create_db_at`），服务端只续写内容，
//! 与身份库/会话库同一原则：服务端不建表、不迁移、不注入。这里只打开连接并确认表存在，
//! 若表缺失则只警告并降级为纯文件日志，绝不自行 CREATE（避免服务端获得建表能力）。
//!
//! `app_log.id` 是领域 Id（同项目其它实体）：高 14 位为日志类型 kind
//! （`LogBoot` 启动诊断 / `LogAudit` 业务审计，见 [`IdKind::for_log_source`]），
//! 低 48 位为内部时间（自 2000-03-01 起的毫秒，由 [`TimeId`] 单调生成器产生），
//! 时间直接编码进 id，不再单设 ts 列；管理口按 id 低 48 位还原时间、按高位 kind 解析类型。
//! 早期日志（注册库之前）只写文件，不影响主流程。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a11::model::{BeijingTimeId, IdKind, TimeId};
use rusqlite::{params, Connection};

use crate::util::now;

/// 进程内串行化写 server.log，避免多处输出交错。
static LOG: Mutex<()> = Mutex::new(());
/// 结构化日志库连接（资源库文件，独立连接，注册后双写）。
static LOG_DB: Mutex<Option<Connection>> = Mutex::new(None);
/// 日志 id 的单调时间生成器：低 48 位取当前时间，同毫秒递增，避免主键冲突。
static LOG_IDS: Mutex<TimeId<{ a11::model::Timezone::BEIJING }>> = Mutex::new(BeijingTimeId::new(0));

/// 日志文件路径：exe 同目录 `server.log`；取不到 exe 路径时退回当前目录。
fn log_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("server.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("server.log"))
}

/// 生成下一条日志的领域 id：按来源选日志类型 kind + 低 48 位单调时间。
///
/// `source=boot` → `LogBoot`(0x0006)，其余 → `LogAudit`(0x0007)；
/// 日志类型编码进 id 高位，低 48 位时间不变（用户默认 id 格式）。
fn next_log_id(source: &str) -> i64 {
    let mut g = LOG_IDS.lock().unwrap_or_else(|e| e.into_inner());
    g.next_id(IdKind::for_log_source(source)).as_i64()
}

/// 注册结构化日志库（身份库文件路径，v3.7 起 app_log 在 main）。表由盘古建好，
/// 这里只打开并确认存在，**不建表**。失败只影响入库，文件日志仍正常工作。
pub(crate) fn attach_log_db(db_path: &Path) {
    let conn = match Connection::open(db_path) {
        Ok(c) => c,
        Err(e) => {
            println!("[警告] 日志库打开失败（{}），本轮日志只写文件", e);
            return;
        }
    };
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            params![a11::db::APP_LOG_TABLE],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if exists == 0 {
        println!(
            "[警告] 身份库缺少 {} 表（应由盘古建库），本轮日志只写文件",
            a11::db::APP_LOG_TABLE
        );
        return;
    }
    *LOG_DB.lock().unwrap() = Some(conn);
}

/// 写一条结构化记录到 `app_log`（未注册库时静默跳过，绝不影响主流程）。
fn write_db(level: &str, source: &str, event: &str, subject: &str, detail: &str) {
    let guard = match LOG_DB.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(), // 持有锁的线程 panic 时仍继续写
    };
    if let Some(conn) = guard.as_ref() {
        let _ = conn.execute(
            "INSERT INTO main.app_log(id,level,source,event,subject,detail) VALUES(?1,?2,?3,?4,?5,?6)",
            params![next_log_id(source), level, source, event, subject, detail],
        );
    }
}

/// 追加一行带时间戳的启动/诊断日志；控制台构建下同时打印。
pub(crate) fn log_line(line: &str) {
    // debug/console 构建仍保留控制台输出；release GUI 子系统下这句不会显示，但无害。
    println!("{line}");
    let _guard = match LOG.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = writeln!(f, "[{}] {line}", now());
        let _ = f.flush();
    }
    // 启动诊断整行作为 detail，级别按关键字粗分（够管理口筛选用，不追求精确）。
    let level = if line.contains("失败")
        || line.contains("警告")
        || line.contains("错误")
        || line.contains("WARN")
        || line.contains("ERROR")
    {
        "WARN"
    } else {
        "INFO"
    };
    drop(_guard); // 文件锁与库锁分离，避免交叉持锁
    write_db(level, "boot", "", "", line);
}

/// 业务审计的结构化部分：只入库，不写 server.log（审计自有 a11_audit.log）。
pub(crate) fn log_db(level: &str, source: &str, event: &str, subject: &str, detail: &str) {
    write_db(level, source, event, subject, detail);
}

#[cfg(test)]
mod tests {
    use super::*;
    use a11::util::datetime_of_id;

    #[test]
    fn log_path_is_server_log() {
        let p = log_path();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("server.log"));
    }

    #[test]
    fn log_id_encodes_kind_and_time() {
        let boot = next_log_id("boot");
        let audit = next_log_id("audit");
        let pb = a11::model::BeijingId::from_raw(boot);
        let pa = a11::model::BeijingId::from_raw(audit);
        assert_eq!(pb.kind(), Some(IdKind::LogBoot), "启动日志高 14 位 = LogBoot");
        assert_eq!(pa.kind(), Some(IdKind::LogAudit), "审计日志高 14 位 = LogAudit");
        assert!(pb.is_log_kind(), "两类都属于日志 kind");
        assert!(pa.is_log_kind(), "两类都属于日志 kind");
        assert!(pb.time_bits() > 0, "低 48 位是内部时间毫秒");
        // 管理口展示：从 id 还原的时间非空且形如 YYYY-MM-DD HH:MM:SS。
        let text = datetime_of_id(boot);
        assert_eq!(text.len(), 19, "时间应为 YYYY-MM-DD HH:MM:SS：{text}");
    }

    #[test]
    fn log_ids_are_monotonic_in_same_ms() {
        let a = next_log_id("boot");
        let b = next_log_id("boot");
        assert!(b > a, "单调生成器保证同毫秒也不撞主键");
        assert_eq!(
            a11::model::BeijingId::from_raw(a).kind(),
            a11::model::BeijingId::from_raw(b).kind()
        );
    }

    // app_log 表的列由盘古在 a11-core::db::IDENTITY_SCHEMA 建；列结构断言放在 core 的
    // pangu_creates_three_dbs 测试里（那里才有建表 SQL），服务端侧只验证 id 编码与写入。
}
