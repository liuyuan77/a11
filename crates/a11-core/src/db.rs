//! 数据库层：身份库/资源库结构、建库（仅盘古）、开库校验（服务端）、工号登录查找。
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - **建库能力只在盘古工具**（[`create_db_at`]：建表 + 注入 PANGU + 兜底终端）；
//!   服务端只调 [`open_db`]（打开既有库并校验结构，不新建、不迁移、不注入），
//!   避免任何"服务端自动生成身份"的逻辑形成后门（2026-11-29 定调）。
//! - 开发初期无历史包袱：不做旧库迁移/补列，结构不符直接报错，由盘古重建。

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OpenFlags};

use crate::model::{BeijingTimeId, DEPARTMENT_ROOT_ID};

use crate::util::{datetime_i64, hash_password, to_wire};

/// 身份库默认路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）。
/// 身份库含 users/groups/relations/id_cards/terminals，必须由盘古工具创建。
pub const DB_PATH: &str = "a11_identity.db";
/// 资源库固定为身份库同目录 `a11_resource.db`，含 messages/offline_queue。
/// 当前资源库若不存在由服务端创建空表（无身份数据）；
/// 后续方向：按资源来源/修改权拆成多个文件（用户 2026-11-29 初步考虑）。
pub const RESOURCE_DB_FILE: &str = "a11_resource.db";
/// 创世种子（见 PANGU 设计文档）：只以 id 识别，只在盘古建库时注入
pub const PANGU_ID: i64 = 0;

/// 身份库表结构（仅盘古建库时执行）。所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
const IDENTITY_SCHEMA: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT ''
         );
         -- 部门独立表：parent_id 自含层级（根节点 = Department kind 高位 + time 0），成员走 department_members。
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS department_members (
             user_id INTEGER NOT NULL,
             dept_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, dept_id)
         );
         CREATE TABLE IF NOT EXISTS groups (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT ''
         );
         -- 身份证独立表：敏感字段不与 users 同资源，经专用接口查阅。
         CREATE TABLE IF NOT EXISTS id_cards (
             user_id INTEGER PRIMARY KEY,
             id_card_i64 INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS relations (
             id INTEGER NOT NULL,
             parent INTEGER NOT NULL,
             PRIMARY KEY (id, parent)
         );
         CREATE TABLE IF NOT EXISTS terminals (
             id INTEGER PRIMARY KEY,
             -- 主锚点（认定依据，见 terminal.rs）：MachineGuid / System UUID / SN / CPU / MAC 集 / 硬盘序列号集
             -- machine_guid / system_uuid 为 128 位 UUID，库内以 BLOB(16) 压缩存储（读写边界转换）
             machine_guid BLOB NOT NULL DEFAULT x'',
             system_uuid BLOB NOT NULL DEFAULT x'',
             terminal_sn TEXT NOT NULL DEFAULT '',
             cpu INTEGER NOT NULL DEFAULT 0,     -- ProcessorId 的 i64 位模式（压缩存储，认定仍按 16 位 hex 比较）
             mac_set TEXT NOT NULL DEFAULT '',
             disk_serial_set TEXT NOT NULL DEFAULT '',
             -- 资产核对字段（变化只记审计不动作）
             cpu_model TEXT NOT NULL DEFAULT '', -- CPU 完整型号（展示用，如 Intel(R) Core(TM) i5-4590 CPU @ 3.30GHz）
             brand_model TEXT NOT NULL DEFAULT '',
             terminal_kind TEXT NOT NULL DEFAULT '',
             memory TEXT NOT NULL DEFAULT '',
             gpu TEXT NOT NULL DEFAULT '',
             disk_capacity TEXT NOT NULL DEFAULT '',
             os_version TEXT NOT NULL DEFAULT '',
             os_install_time INTEGER NOT NULL DEFAULT 0, -- DateTime 内部 i64 毫秒
             -- 软件辅助项（显示器读取不稳定，仅设备统计参考，永不参与认定）
             monitors TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'pending',  -- builtin / pending / confirmed
             review INTEGER NOT NULL DEFAULT 0,       -- 1 = 同机待核实（重装/锚点变化），权限不衰减
             first_seen INTEGER NOT NULL DEFAULT 0,   -- DateTime 内部 i64 毫秒
             last_hello INTEGER NOT NULL DEFAULT 0,   -- DateTime 内部 i64 毫秒
             audit TEXT NOT NULL DEFAULT '[]'         -- JSON 数组：差异与事件记录（IT 核实依据）
         );
         CREATE INDEX IF NOT EXISTS idx_terminals_guid ON terminals(machine_guid) WHERE length(machine_guid)=16;";

/// 资源库表结构（第一步分库：messages / offline_queue 原样搬入，表结构一字不改）。
/// 建在 ATTACH 的 `res` 库；索引名带 `res.` 限定，表名用未限定名由 SQLite 路由。
const RESOURCE_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS res.messages (
             id INTEGER PRIMARY KEY,
             conv_id INTEGER NOT NULL,
             sender_id INTEGER NOT NULL,
             sender_name TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS res.offline_queue (
             user_id INTEGER NOT NULL,
             message_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, message_id)
         );
         CREATE INDEX IF NOT EXISTS res.idx_msg_conv ON messages(conv_id, created_at);";

/// 唯一性索引（盘古建库时创建；服务端不建索引）。
const INDEX_SCHEMA: &str = "
         CREATE UNIQUE INDEX IF NOT EXISTS idx_id_cards_card ON id_cards(id_card_i64) WHERE id_card_i64<>0;
         CREATE INDEX IF NOT EXISTS idx_users_name ON users(name);
         CREATE INDEX IF NOT EXISTS idx_departments_parent ON departments(parent_id);
         CREATE INDEX IF NOT EXISTS idx_dept_members_dept ON department_members(dept_id);";

/// 把根节点常量展开到建库 SQL（避免 schema 里出现裸 0）。
fn identity_schema() -> String {
    IDENTITY_SCHEMA.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string())
}

/// 身份库实际路径：环境变量 `A11_DB` 优先，否则当前目录默认文件。
///
/// 管理口「身份库阅读」与 [`open_db`] 共用同一解析入口，确保页面展示的路径
/// 就是服务端真正打开的那个文件（避免两处各写一遍逻辑导致展示与实际不一致）。
pub fn identity_db_path() -> String {
    std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string())
}

/// 资源库路径 = 身份库同目录 `a11_resource.db`（固定文件名，不另设环境变量）。
/// 公开给管理口展示实际路径；推导规则仍只此一份。
pub fn resource_db_path(identity_path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(identity_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(RESOURCE_DB_FILE),
        _ => std::path::PathBuf::from(RESOURCE_DB_FILE),
    }
}

/// 统计指定 schema（main / res）里的表数量。schema 只传内部常量，无注入风险。
fn count_table(conn: &Connection, schema: &str, table: &str) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM {schema}.sqlite_master WHERE type='table' AND name=?1"
    );
    Ok(conn.query_row(&sql, params![table], |r| r.get(0))?)
}

/// 服务端开库前的结构校验：身份库必须恰好是盘古建出的当前形态。
/// 不做任何 ALTER/DROP；发现旧结构直接报错，让用户用盘古重建。
fn verify_identity(conn: &Connection) -> Result<()> {
    for table in ["users", "groups", "relations", "id_cards", "terminals", "departments", "department_members"] {
        if count_table(conn, "main", table)? == 0 {
            bail!("身份库缺少必需表 {table}；请先用盘古工具建库");
        }
    }
    let cols: Vec<String> = conn
        .prepare("PRAGMA main.table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for col in ["id", "password", "name", "phone", "email"] {
        if !cols.iter().any(|c| c == col) {
            bail!("身份库 users 缺少列 {col}；请先用盘古工具重建库");
        }
    }
    for col in ["username", "role", "created_at", "must_change_pwd", "id_card_i64", "password_hash", "dept"] {
        if cols.iter().any(|c| c == col) {
            bail!("身份库 users 含已废弃列 {col}；开发初期不做迁移，请用盘古工具重建库");
        }
    }
    for (table, need) in [
        ("departments", vec!["id", "name", "parent_id"]),
        ("department_members", vec!["user_id", "dept_id"]),
    ] {
        let cols: Vec<String> = conn
            .prepare(&format!("PRAGMA main.table_info({table})"))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for col in need {
            if !cols.iter().any(|c| c == col) {
                bail!("身份库 {table} 缺少列 {col}；请先用盘古工具重建库");
            }
        }
    }
    for table in ["messages", "offline_queue"] {
        if count_table(conn, "main", table)? > 0 {
            bail!("身份库不应含资源表 {table}；请用盘古工具重建库");
        }
    }
    Ok(())
}

/// 盘古工具专用：在指定路径创建身份库 + 同目录资源库。
/// - 已存在库：打开复用（不删数据），仅补建缺失的表/索引；
/// - 注入 PANGU 创世账号与兜底终端 Terminal:0（仅此路径有写身份数据能力）。
/// `ids` 保留在签名里供调用方在返回的连接上继续分配领域 id（批量导入）。
pub fn create_db_at(db_path: &str, _ids: &mut BeijingTimeId) -> Result<Connection> {
    if std::path::Path::new(db_path).exists() {
        println!("[盘古] 打开已有身份库（不删除数据）：{db_path}");
    } else {
        println!("[盘古] 新建身份库：{db_path}");
    }
    let conn = Connection::open(db_path).context("打开/创建身份库失败")?;
    // 根节点高位必须是 Department kind（0x0004），不是裸 0（裸 0 的 kind 是 User/PANGU）。
    let schema = identity_schema();
    conn.execute_batch(&schema).context("创建身份表失败")?;

    // 身份库不得残留资源表：有则拒绝，避免静默丢数据（开发初期无历史库需迁移）。
    for table in ["messages", "offline_queue"] {
        if count_table(&conn, "main", table)? > 0 {
            bail!("身份库内发现资源表 {table}，请先用新版盘古重建库");
        }
    }

    let res_path = resource_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS res",
        params![res_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 资源库失败")?;
    conn.execute_batch("PRAGMA res.journal_mode=WAL;")
        .context("资源库开启 WAL 失败")?;
    conn.execute_batch(RESOURCE_SCHEMA)
        .context("创建资源库表失败")?;
    conn.execute_batch(INDEX_SCHEMA).context("创建索引失败")?;

    // 创世种子 PANGU：id=0，硬编码初始密码（存哈希），权限全员一致，无强制改密。
    let has_pangu: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE id=?1",
        params![PANGU_ID],
        |r| r.get(0),
    )?;
    if has_pangu == 0 {
        let hash = hash_password("admin123")?;
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (?1,?2,'PANGU')",
            params![PANGU_ID, hash],
        )?;
        println!("[盘古] 已注入创世账号 PANGU（id=0）");
    }

    // 兜底设备 Terminal:0：浏览器与未确认设备共用，不采指纹（用户 2026-11-28 定调）。
    conn.execute(
        "INSERT OR IGNORE INTO terminals (id, machine_guid, status, first_seen) \
         VALUES (?1, x'', 'builtin', ?2)",
        params![crate::terminal::TERMINAL_FALLBACK_ID, datetime_i64()],
    )?;

    verify_identity(&conn)?;
    Ok(conn)
}

/// 服务端按指定路径打开既有身份库：只校验，不新建、不迁移、不注入种子。
/// 资源库若不存在则创建一份空库（仅消息表，无身份数据）。
pub fn open_db_at(db_path: &str) -> Result<Connection> {
    if !std::path::Path::new(db_path).exists() {
        bail!(
            "身份库不存在：{db_path}\n请先用盘古工具建库：pangu.exe --init \"{db_path}\""
        );
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("打开身份库失败（请用盘古工具建库）")?;
    verify_identity(&conn)?;

    let res_path = resource_db_path(db_path);
    let res_existed = res_path.exists();
    conn.execute(
        "ATTACH DATABASE ?1 AS res",
        params![res_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 资源库失败")?;
    conn.execute_batch("PRAGMA res.journal_mode=WAL;")?;
    if res_existed {
        for table in ["messages", "offline_queue"] {
            if count_table(&conn, "res", table)? == 0 {
                bail!("资源库缺少必需表 {table}；请用盘古工具重建库");
            }
        }
    } else {
        println!("[资源库] 不存在，创建空库：{}", res_path.display());
        conn.execute_batch(RESOURCE_SCHEMA).context("创建资源库失败")?;
    }
    Ok(conn)
}

/// 服务端入口：按环境变量 `A11_DB`（缺省 `a11_identity.db`）打开既有身份库。
/// 与旧 `init_db()` 的区别：库不存在时报错退出，绝不自建身份库。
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
/// PANGU = 0 也走号码登录，无特殊登录分支。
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
/// 当前号码为 12 位 → `8501 2345 6789`；0 号（PANGU）与 ≤4 位号码原样显示。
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
    use crate::model::IdKind;
    use crate::util::hash_password;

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

    #[test]
    fn resource_db_path_is_next_to_identity_db() {
        let dir = std::env::temp_dir().join("a11_path_helper_test");
        let id = dir.join(DB_PATH);
        assert_eq!(resource_db_path(id.to_str().unwrap()), dir.join(RESOURCE_DB_FILE));
        // 相对路径（无父目录）时回落为当前目录的文件名。
        assert_eq!(
            resource_db_path(DB_PATH),
            std::path::PathBuf::from(RESOURCE_DB_FILE)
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
    fn pangu_creates_both_dbs_and_server_only_opens() {
        let dir = std::env::temp_dir().join(format!(
            "a11_pangu_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_identity.db");
        let path_s = id_path.to_string_lossy().to_string();

        // 只有盘古能建库：身份库 5 表 + 资源库 2 表，PANGU 与兜底终端已注入。
        let mut ids = BeijingTimeId::new(1);
        {
            let conn = create_db_at(&path_s, &mut ids).unwrap();
            let pangu: i64 = conn
                .query_row("SELECT COUNT(*) FROM users WHERE id=0", [], |r| r.get(0))
                .unwrap();
            assert_eq!(pangu, 1, "PANGU 应由盘古注入");
            let fallback: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM terminals WHERE id=?1",
                    params![crate::terminal::TERMINAL_FALLBACK_ID],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fallback, 1, "兜底终端应由盘古注入");
            for table in ["messages", "offline_queue"] {
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0);
                assert_eq!(count_table(&conn, "res", table).unwrap(), 1);
            }
        }

        // 服务端只打开：文件已存在时可读；再开仍幂等。
        {
            let conn = open_db_at(&path_s).unwrap();
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 1);
        }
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
        assert!(!path.exists(), "服务端不得创建身份库文件");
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

    #[test]
    fn find_login_by_number() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let mut ids = BeijingTimeId::new(1);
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

        // PANGU 0 号走号码登录（此处手工建表，创世种子由盘古注入）
        let pangu_hash = hash_password("pangu-test").unwrap();
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (0,?1,'盘古')",
            rusqlite::params![pangu_hash],
        )
        .unwrap();
        let p = find_login(&conn, "0").unwrap();
        assert_eq!(p.0, PANGU_ID);
    }
}
