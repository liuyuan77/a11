//! 数据库层：表结构、旧库迁移、创世种子、工号登录查找。
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 旧版本使用 uuid TEXT id，检测到大版本变更时重映射为 i64 Id。

use std::collections::HashMap;

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection};

use crate::model::{BeijingTimeId, IdKind};

use crate::util::{hash_password, now, to_wire};

/// 身份库默认路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）。
/// 第一步分库（2026-11-29）：身份库含 users/groups/relations/id_cards/terminals；
/// 资源库固定为同目录 `a11_resource.db`，含 messages/offline_queue。旧 `a11_server.db`
/// 若存在则作为身份库一次性识别（仍由 A11_DB 指向，或显式改名）。
pub const DB_PATH: &str = "a11_identity.db";
/// 资源库文件名（与身份库同目录推导，不另设环境变量）。
pub const RESOURCE_DB_FILE: &str = "a11_resource.db";
/// 创世种子（见 PANGU 设计文档）：只以 id 识别，不再有登录名
pub const PANGU_ID: i64 = 0;

/// 新 schema：所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
const SCHEMA: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password_hash TEXT NOT NULL,
             role TEXT NOT NULL,
             created_at TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             dept TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT NOT NULL DEFAULT '',
             must_change_pwd INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS groups (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             created_at TEXT NOT NULL
         );
         -- 身份证独立表（2026-11-28 定稿）：敏感字段不与 users 同资源，
         -- 仅「人事」等少数角色可经专用接口查阅；user_id 关联，不进全员快照。
         CREATE TABLE IF NOT EXISTS id_cards (
             user_id INTEGER PRIMARY KEY,
             id_card_i64 INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS relations (
             id INTEGER NOT NULL,
             parent INTEGER NOT NULL,
             PRIMARY KEY (id, parent)
         );
         CREATE TABLE IF NOT EXISTS messages (
             id INTEGER PRIMARY KEY,
             conv_id INTEGER NOT NULL,
             sender_id INTEGER NOT NULL,
             sender_name TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS offline_queue (
             user_id INTEGER NOT NULL,
             message_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, message_id)
         );
         CREATE TABLE IF NOT EXISTS terminals (
             id INTEGER PRIMARY KEY,
             -- 主锚点（认定依据，见 device.rs）：MachineGuid / System UUID / SN / CPU / MAC 集 / 硬盘序列号集
             machine_guid TEXT NOT NULL DEFAULT '',
             system_uuid TEXT NOT NULL DEFAULT '',
             device_sn TEXT NOT NULL DEFAULT '',
             cpu TEXT NOT NULL DEFAULT '',
             mac_set TEXT NOT NULL DEFAULT '',
             disk_serial_set TEXT NOT NULL DEFAULT '',
             -- 资产核对字段（变化只记审计不动作）
             brand_model TEXT NOT NULL DEFAULT '',
             device_kind TEXT NOT NULL DEFAULT '',
             memory TEXT NOT NULL DEFAULT '',
             gpu TEXT NOT NULL DEFAULT '',
             disk_capacity TEXT NOT NULL DEFAULT '',
             os_version TEXT NOT NULL DEFAULT '',
             os_install_time TEXT NOT NULL DEFAULT '',
             -- 软件辅助项（显示器读取不稳定，仅设备统计参考，永不参与认定）
             monitors TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'pending',  -- builtin / pending / confirmed
             review INTEGER NOT NULL DEFAULT 0,       -- 1 = 同机待核实（重装/锚点变化），权限不衰减
             first_seen TEXT NOT NULL DEFAULT '',
             last_hello TEXT NOT NULL DEFAULT '',
             audit TEXT NOT NULL DEFAULT '[]'         -- JSON 数组：差异与事件记录（IT 核实依据）
         );
         CREATE INDEX IF NOT EXISTS idx_msg_conv ON messages(conv_id, created_at);
         CREATE INDEX IF NOT EXISTS idx_terminals_guid ON terminals(machine_guid) WHERE machine_guid<>'';";

/// 资源库表结构（第一步分库：原样搬 messages / offline_queue，表结构一字不改）。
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

/// 资源库路径 = 身份库同目录 `a11_resource.db`（固定文件名，不另设环境变量）。
fn resource_db_path(identity_path: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(identity_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(RESOURCE_DB_FILE),
        _ => std::path::PathBuf::from(RESOURCE_DB_FILE),
    }
}

/// 把 main（旧单库）中的 messages / offline_queue 原样搬到 ATTACH 的 res 库，
/// 随后 DROP main 的表——业务 SQL 的未限定表名即自动落到 res，无需改一行查询。
/// 幂等：main 无 messages 表时直接返回（已是分库结构）。
fn move_resource_tables(conn: &Connection) -> Result<()> {
    let has: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name='messages'",
        [],
        |r| r.get(0),
    )?;
    if has == 0 {
        return Ok(());
    }
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM main.messages", [], |r| r.get(0))?;
    conn.execute_batch(
        "INSERT OR IGNORE INTO res.messages SELECT * FROM main.messages;
         INSERT OR IGNORE INTO res.offline_queue SELECT * FROM main.offline_queue;
         DROP TABLE main.messages;
         DROP TABLE main.offline_queue;",
    )?;
    if count > 0 {
        println!("[分库] 已把 {count} 条消息与离线队列从身份库搬入资源库");
    }
    Ok(())
}

/// 旧版本使用 uuid TEXT id；检测到大版本变更时把历史数据重映射为 i64 Id。
fn migrate_legacy(conn: &Connection, ids: &mut BeijingTimeId) -> Result<()> {
    let mut stmt = conn.prepare("PRAGMA table_info(users)")?;
    let cols = stmt.query_map([], |r| {
        Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let legacy = cols
        .filter_map(std::result::Result::ok)
        .any(|(name, ty)| name == "id" && ty.eq_ignore_ascii_case("TEXT"));
    if !legacy {
        return Ok(());
    }
    println!("[迁移] 检测到旧版 TEXT id 架构，正在升级为 i64 Id ...");

    // 先把旧数据全部读入内存（按 uuid 字符串）
    let users: Vec<(String, String, String, String)> = {
        let mut s = conn.prepare("SELECT id,password_hash,role,created_at FROM users")?;
        s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let groups: Vec<(String, String, String)> = {
        let mut s = conn.prepare("SELECT id,name,created_at FROM conversations")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let members: Vec<(String, String)> = {
        let mut s = conn.prepare("SELECT conv_id,user_id FROM conversation_members")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let messages: Vec<(String, String, String, String, String, String)> = {
        let mut s = conn.prepare(
            "SELECT id,conv_id,sender_id,sender_name,content,created_at FROM messages",
        )?;
        s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?
    };
    let offline: Vec<(String, String)> = {
        let mut s = conn.prepare("SELECT user_id,message_id FROM offline_queue")?;
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?
    };

    // 为每条旧记录分配新的领域 id
    let mut umap: HashMap<String, i64> = HashMap::new();
    for (old, _, _, _) in &users {
        umap.insert(old.clone(), ids.next_id(IdKind::User).as_i64());
    }
    let mut gmap: HashMap<String, i64> = HashMap::new();
    for (old, _, _) in &groups {
        gmap.insert(old.clone(), ids.next_id(IdKind::Group).as_i64());
    }
    let mut mmap: HashMap<String, i64> = HashMap::new();
    for (old, _, _, _, _, _) in &messages {
        mmap.insert(old.clone(), ids.next_id(IdKind::Resource).as_i64());
    }

    // 重建为新 schema
    conn.execute_batch(
        "DROP TABLE IF EXISTS offline_queue;
         DROP TABLE IF EXISTS messages;
         DROP TABLE IF EXISTS conversation_members;
         DROP TABLE IF EXISTS conversations;
         DROP TABLE IF EXISTS users;
         DROP TABLE IF EXISTS groups;
         DROP TABLE IF EXISTS relations;",
    )?;
    conn.execute_batch(SCHEMA)?;

    let tx = conn.unchecked_transaction()?;
    for (idx, (_, hash, role, created)) in users.iter().enumerate() {
        // 旧数据顺序与 umap 插入顺序一致，按序号反查其原始 uuid
        let raw = umap.get(&users[idx].0).copied().unwrap_or(0);
        tx.execute(
            "INSERT INTO users (id,password_hash,role,created_at) VALUES (?1,?2,?3,?4)",
            params![raw, hash, role, created],
        )?;
    }
    for (old, name, created) in &groups {
        tx.execute(
            "INSERT INTO groups (id,name,created_at) VALUES (?1,?2,?3)",
            params![gmap[old], name, created],
        )?;
    }
    for (conv, user) in &members {
        if let (Some(&p), Some(&u)) = (gmap.get(conv), umap.get(user)) {
            tx.execute(
                "INSERT OR IGNORE INTO relations (id,parent) VALUES (?1,?2)",
                params![u, p],
            )?;
        }
    }
    for (old, conv, sender, sender_name, content, created) in &messages {
        let (Some(&mid), Some(&c), Some(&s)) =
            (mmap.get(old), gmap.get(conv), umap.get(sender))
        else {
            continue;
        };
        tx.execute(
            "INSERT INTO messages (id,conv_id,sender_id,sender_name,content,created_at)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![mid, c, s, sender_name, content, created],
        )?;
    }
    for (user, msg) in &offline {
        if let (Some(&u), Some(&m)) = (umap.get(user), mmap.get(msg)) {
            tx.execute(
                "INSERT OR IGNORE INTO offline_queue (user_id,message_id) VALUES (?1,?2)",
                params![u, m],
            )?;
        }
    }
    tx.commit()?;
    println!("[迁移] 完成：用户 {} / 会话 {} / 消息 {}", users.len(), groups.len(), messages.len());
    Ok(())
}

/// 默认入口：按环境变量 `A11_DB`（缺省 `a11_identity.db`）打开/新建身份库，
/// 同时 ATTACH 同目录 `a11_resource.db` 作为资源库。
pub fn init_db(ids: &mut BeijingTimeId) -> Result<Connection> {
    let db_path = std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string());
    init_db_at(&db_path, ids)
}

/// 按指定路径打开/新建身份库：迁移旧库、建表、补列、注入创世种子，
/// 再 ATTACH 同目录资源库并原样搬入消息类表。
/// pangu（初始化工具）用这个入口让用户自选保存位置。
pub fn init_db_at(db_path: &str, ids: &mut BeijingTimeId) -> Result<Connection> {
    if !std::path::Path::new(db_path).exists() {
        println!("[初始化] 数据库不存在，新建 {db_path}");
    }
    let conn = Connection::open(db_path).context("打开身份库失败")?;
    migrate_legacy(&conn, ids)?;
    conn.execute_batch(SCHEMA).context("初始化表结构失败")?;

    // 第一步分库：ATTACH 资源库（同目录固定文件名），建资源表并搬入消息/离线队列。
    // 放在所有身份库迁移之后：旧单库经上述补列/剥离逻辑后，messages 仍在 main，
    // 这里统一搬走；新库则 main 本就没有 messages，直接建 res 表即可。
    let res_path = resource_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS res",
        params![res_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 资源库失败")?;
    conn.execute_batch("PRAGMA res.journal_mode=WAL;")
        .context("资源库开启 WAL 失败")?;
    conn.execute_batch(RESOURCE_SCHEMA)
        .context("初始化资源库表结构失败")?;
    move_resource_tables(&conn).context("消息表分库搬迁失败")?;

    // 兼容旧库：CREATE TABLE IF NOT EXISTS 不会给已存在的表加列，
    // 这里按列是否存在幂等补齐企业通讯录字段（旧版导入只存了登录名）。
    let existing: Vec<String> = conn
        .prepare("PRAGMA table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for (col, ddl) in [
        ("name", "ALTER TABLE users ADD COLUMN name TEXT NOT NULL DEFAULT ''"),
        ("dept", "ALTER TABLE users ADD COLUMN dept TEXT NOT NULL DEFAULT ''"),
        ("phone", "ALTER TABLE users ADD COLUMN phone TEXT NOT NULL DEFAULT ''"),
        ("email", "ALTER TABLE users ADD COLUMN email TEXT NOT NULL DEFAULT ''"),
        ("must_change_pwd", "ALTER TABLE users ADD COLUMN must_change_pwd INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !existing.iter().any(|c| c == col) {
            conn.execute(ddl, [])?;
            println!("[迁移] users 表已补充字段 {col}");
            // 全员统一首次改密：补列时把所有存量账号标记为必须改密，
            // 只在这一次补列时设置：已改过密的库列已存在，不会被重置。
            if col == "must_change_pwd" {
                conn.execute("UPDATE users SET must_change_pwd=1", [])?;
                println!("[迁移] 已标记全部账号需首次改密");
            }
        }
    }

    // 身份证剥离迁移（2026-11-28 定稿）：旧库 users.id_card_i64 → 独立表 id_cards，
    // 迁完即删列（敏感字段不再与姓名/邮箱同表）。
    let has_id_card_col = conn
        .prepare("PRAGMA table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<String>, _>>()?
        .iter()
        .any(|c| c == "id_card_i64");
    if has_id_card_col {
        conn.execute(
            "INSERT OR IGNORE INTO id_cards (user_id, id_card_i64) \
             SELECT id, id_card_i64 FROM users WHERE id_card_i64<>0",
            [],
        )?;
        conn.execute_batch(
            "DROP INDEX IF EXISTS idx_users_id_card_i64;\
             ALTER TABLE users DROP COLUMN id_card_i64;",
        )?;
        println!("[迁移] 身份证已剥离至独立表 id_cards（users.id_card_i64 已删除）");
    }

    // username 剥离（2026-11-29 定稿）：登录只用工号 id，登录名列不再保留。
    // username 带 UNIQUE 约束，SQLite 不能直接 DROP COLUMN，重建 users 表。
    let has_username_col = conn
        .prepare("PRAGMA table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<String>, _>>()?
        .iter()
        .any(|c| c == "username");
    if has_username_col {
        conn.execute_batch(
            "ALTER TABLE users RENAME TO users_old;
             CREATE TABLE users (
                 id INTEGER PRIMARY KEY,
                 password_hash TEXT NOT NULL,
                 role TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 name TEXT NOT NULL DEFAULT '',
                 dept TEXT NOT NULL DEFAULT '',
                 phone TEXT NOT NULL DEFAULT '',
                 email TEXT NOT NULL DEFAULT '',
                 must_change_pwd INTEGER NOT NULL DEFAULT 0
             );
             INSERT INTO users (id,password_hash,role,created_at,name,dept,phone,email,must_change_pwd)
                 SELECT id,password_hash,role,created_at,name,dept,phone,email,must_change_pwd FROM users_old;
             DROP TABLE users_old;",
        )?;
        println!("[迁移] username 列已剥离（登录只用工号 id）");
    }

    // 可唯一登录标识的部分唯一索引（0 不参与，允许多人缺失该标识）。
    // 必须在补列之后执行，否则旧库上会因列不存在而失败。
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_id_cards_card ON id_cards(id_card_i64) WHERE id_card_i64<>0;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_users_email ON users(email) WHERE email<>'';",
    )?;

    // 创世种子 PANGU（见 PANGU 设计文档）：
    // 主体 ID = 0（IdKind::User + time 0，领域内核 Id::PANGU），不再有登录名。
    // 硬编码初始密码（存哈希），首次登录强制改密；创世期映射 admin，正轨期与普通用户平级。
    // 无论新旧库，保证 PANGU 记录存在。
    let has_pangu: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE id=?1",
        params![PANGU_ID],
        |r| r.get(0),
    )?;
    if has_pangu == 0 {
        let hash = hash_password("admin123")?;
        conn.execute(
            "INSERT OR IGNORE INTO users (id,password_hash,role,created_at,name,must_change_pwd) \
             VALUES (?1,?2,'admin',?3,'PANGU',1)",
            params![PANGU_ID, hash, now()],
        )?;
        println!("[初始化] 已注入创世账号 PANGU（id=0，需首次改密）");
    }

    // 兜底设备 Terminal:0（与 PANGU 同构的系统内置记录，全库一条、不属任何人）：
    // 浏览器与未确认设备的 device_id 都用它，不采指纹（用户 2026-11-28 定调）。
    conn.execute(
        "INSERT OR IGNORE INTO terminals (id, machine_guid, status, first_seen) \
         VALUES (?1, '', 'builtin', ?2)",
        params![crate::device::TERMINAL_FALLBACK_ID, now()],
    )?;

    Ok(conn)
}

pub fn role_of(db: &Connection, uid: i64) -> Result<String> {
    let s: String = db.query_row("SELECT role FROM users WHERE id=?1", params![uid], |r| r.get(0))?;
    Ok(s)
}

/// 该用户是否仍被要求首次改密（所有账号初始密码均可推导，必须改）。
pub fn must_change_pwd(db: &Connection, uid: i64) -> Result<bool> {
    let v: i64 = db.query_row(
        "SELECT must_change_pwd FROM users WHERE id=?1",
        params![uid],
        |r| r.get(0),
    )?;
    Ok(v != 0)
}

pub fn is_admin(role: &str) -> bool {
    role == "admin"
}

/// 登录行：id / password_hash / name / dept / phone / email
pub type LoginRow = (i64, String, String, String, String, String);

const LOGIN_COLS: &str =
    "SELECT id, password_hash, name, dept, phone, email FROM users";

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
            r.get::<_, String>(5)?,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 号码直登（2026-11-28 定稿）：号码 = 用户 id 本身（kind=0x0000 + 48 位毫秒）。
///
/// 合法号码范围 `0 ≤ n < [`NUMBER_LIMIT`]`；越界（非数字 / 负数 / 超界）直接判
/// 「号码不存在」，不进入 argon2 校验（`api_auth::login` 对未命中统一处理）。
/// PANGU = 0 也走号码登录，创世期特权由角色体现，登录路径无特殊分支。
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
/// 统一口径「工号或密码错误」防枚举）。旧四类标识（姓名/邮箱/手机/身份证）
/// 登录已关闭；身份证已剥离至 `id_cards` 表，仅人事角色可查阅。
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

/// 该角色是否可查阅身份证（人事等少数人：admin 与 hr）。
pub fn can_view_idcards(role: &str) -> bool {
    role == "admin" || role == "hr"
}

/// 该用户 ID 是否为创世种子 PANGU（线上 id 形态比较）。
pub fn is_pangu(uid: &str) -> bool {
    uid == to_wire(PANGU_ID)
}

// ============================================================
// 测试：号码直登
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::hash_password;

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
    fn split_moves_messages_to_attached_resource_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_split_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_identity.db");
        let res_path = dir.join("a11_resource.db");
        let path_s = id_path.to_string_lossy().to_string();

        // 模拟旧单库：users + messages/offline_queue 都在 main
        {
            let c = Connection::open(&id_path).unwrap();
            c.execute_batch(SCHEMA).unwrap();
            c.execute(
                "INSERT INTO messages (id,conv_id,sender_id,sender_name,content,created_at)
                 VALUES (1,10,2,'张三','hi','2026-11-29')",
                [],
            )
            .unwrap();
            c.execute("INSERT INTO offline_queue (user_id,message_id) VALUES (2,1)", [])
                .unwrap();
        }
        // 初始化：应把消息搬入资源库、DROP main 的表
        let mut ids = BeijingTimeId::new(1);
        let conn = init_db_at(&path_s, &mut ids).unwrap();

        let main_tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM main.sqlite_master WHERE type='table' AND name IN ('messages','offline_queue')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(main_tables, 0, "身份库不应再有消息表");
        let res_msg: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
        let res_off: i64 = conn.query_row("SELECT COUNT(*) FROM offline_queue", [], |r| r.get(0)).unwrap();
        assert_eq!((res_msg, res_off), (1, 1), "消息应原样搬入资源库");
        drop(conn);

        // 再开一次：幂等，不再搬迁、数据仍在
        let conn = init_db_at(&path_s, &mut ids).unwrap();
        let res_msg: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(res_msg, 1);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_login_by_number() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        let mut ids = BeijingTimeId::new(1);
        let hash = hash_password("secret1").unwrap();
        let uid = ids.next_id(IdKind::User).as_i64();
        conn.execute(
            "INSERT INTO users (id,password_hash,role,created_at,name) VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![uid, hash, "user", "2026-01-01", "张三"],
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

        // PANGU 0 号走号码登录（此处手工建表，创世种子另行注入）
        let pangu_hash = hash_password("pangu-test").unwrap();
        conn.execute(
            "INSERT INTO users (id,password_hash,role,created_at,name) VALUES (0,?1,'admin','2026-01-01','盘古')",
            rusqlite::params![pangu_hash],
        )
        .unwrap();
        let p = find_login(&conn, "0").unwrap();
        assert_eq!(p.0, PANGU_ID);
    }
}
