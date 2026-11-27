//! 数据库层：表结构、旧库迁移、创世种子、四类登录标识查找。
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 旧版本使用 uuid TEXT id，检测到大版本变更时重映射为 i64 Id。

use std::collections::HashMap;

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection};

use crate::model::{
    classify_login, valid_card, BeijingTimeId, IdCard, IdKind, LoginKind,
};

use crate::util::{hash_password, now, to_wire};

/// 默认数据库路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）
pub const DB_PATH: &str = "a11_server.db";
/// 创世种子（见 PANGU 设计文档）
pub const PANGU_ID: i64 = 0;
pub const PANGU_USERNAME: &str = "PANGU";

/// 新 schema：所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
const SCHEMA: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             username TEXT UNIQUE NOT NULL,
             password_hash TEXT NOT NULL,
             role TEXT NOT NULL,
             created_at TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             dept TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT NOT NULL DEFAULT '',
             id_card_i64 INTEGER NOT NULL DEFAULT 0,
             must_change_pwd INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS groups (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             created_at TEXT NOT NULL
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
         CREATE INDEX IF NOT EXISTS idx_msg_conv ON messages(conv_id, created_at);";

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
    let users: Vec<(String, String, String, String, String)> = {
        let mut s = conn.prepare("SELECT id,username,password_hash,role,created_at FROM users")?;
        s.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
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
    for (old, _, _, _, _) in &users {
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
    for (_, username, hash, role, created) in &users {
        // 旧数据顺序与 umap 插入顺序一致，用 username 反查其原始 uuid
        let old = users
            .iter()
            .find(|(id, u, _, _, _)| u == username && umap.contains_key(id))
            .map(|(id, _, _, _, _)| id.clone());
        let raw = old.and_then(|o| umap.get(&o).copied()).unwrap_or(0);
        tx.execute(
            "INSERT INTO users (id,username,password_hash,role,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![raw, username, hash, role, created],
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

/// 默认入口：按环境变量 `A11_DB`（缺省 `a11_server.db`）打开/新建数据库。
pub fn init_db(ids: &mut BeijingTimeId) -> Result<Connection> {
    let db_path = std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string());
    init_db_at(&db_path, ids)
}

/// 按指定路径打开/新建数据库：迁移旧库、建表、补列、注入创世种子。
/// 盘古（初始化工具）用这个入口让用户自选保存位置。
pub fn init_db_at(db_path: &str, ids: &mut BeijingTimeId) -> Result<Connection> {
    if !std::path::Path::new(db_path).exists() {
        println!("[初始化] 数据库不存在，新建 {db_path}");
    }
    let conn = Connection::open(db_path).context("打开数据库失败")?;
    migrate_legacy(&conn, ids)?;
    conn.execute_batch(SCHEMA).context("初始化表结构失败")?;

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
        ("id_card_i64", "ALTER TABLE users ADD COLUMN id_card_i64 INTEGER NOT NULL DEFAULT 0"),
        ("must_change_pwd", "ALTER TABLE users ADD COLUMN must_change_pwd INTEGER NOT NULL DEFAULT 0"),
    ] {
        if !existing.iter().any(|c| c == col) {
            conn.execute(ddl, [])?;
            println!("[迁移] users 表已补充字段 {col}");
            // 旧库里的 PANGU 初始密码是硬编码的，补列时一并标记为「首次登录必须改密」。
            // 只在这一次补列时设置：已改过密的库列已存在，不会被重置。
            if col == "must_change_pwd" {
                conn.execute(
                    "UPDATE users SET must_change_pwd=1 WHERE username=?1",
                    params![PANGU_USERNAME],
                )?;
                println!("[迁移] 已标记创世账号 PANGU 需首次改密");
            }
        }
    }

    // 四类登录标识中的可唯一项建部分唯一索引（0 / 空串不参与，允许多人缺失该标识）。
    // 必须在补列之后执行，否则旧库上会因列不存在而失败。
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_users_id_card_i64 ON users(id_card_i64) WHERE id_card_i64<>0;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_users_email ON users(email) WHERE email<>'';",
    )?;

    // 创世种子 PANGU（见 PANGU 设计文档）：
    // 主体 ID = 0（IdKind::User + time 0，领域内核 Id::PANGU），
    // 用户名 PANGU（全大写保留名，注册禁用），硬编码初始密码（存哈希），数据库可改。
    // 创世期它是唯一拥有者（映射为 admin 角色）；正轨期与普通用户平级。
    // 无论新旧库，保证 PANGU 记录存在（托管/应急/特殊公民等生命周期待后续迭代）。
    let has_pangu: i64 = conn.query_row(
        "SELECT COUNT(*) FROM users WHERE username=?1",
        params![PANGU_USERNAME],
        |r| r.get(0),
    )?;
    if has_pangu == 0 {
        let hash = hash_password("admin123")?;
        conn.execute(
            "INSERT OR IGNORE INTO users (id,username,password_hash,role,created_at,name,must_change_pwd) \
             VALUES (?1,?2,?3,'admin',?4,'PANGU',1)",
            params![PANGU_ID, PANGU_USERNAME, hash, now()],
        )?;
        println!("[初始化] 已注入创世账号 PANGU（id=0，创世期拥有者，需首次改密）");
    }
    Ok(conn)
}

pub fn role_of(db: &Connection, uid: i64) -> Result<String> {
    let s: String = db.query_row("SELECT role FROM users WHERE id=?1", params![uid], |r| r.get(0))?;
    Ok(s)
}

/// 该用户是否仍被要求首次改密（创世账号 PANGU 初始密码是公开的，必须改）。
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

pub fn username_of(db: &Connection, uid: i64) -> Result<String> {
    Ok(db.query_row("SELECT username FROM users WHERE id=?1", params![uid], |r| r.get(0))?)
}

/// 登录行：id / username / password_hash / name / dept / phone / email
pub type LoginRow = (i64, String, String, String, String, String, String);

const LOGIN_COLS: &str =
    "SELECT id, username, password_hash, name, dept, phone, email FROM users";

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
            r.get::<_, String>(6)?,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 按四类登录标识定位用户。
///
/// 标识用户的是 `id`（TimeId 生成）；姓名 / 企业邮箱 / 手机号 / 身份证号只是映射到 id 的键：
/// - 手机号保持字符串，直接查 `phone TEXT`（便于 `LIKE` 查找，不压缩）
/// - 企业邮箱用完整地址（大小写不敏感），查 `email TEXT`
/// - 身份证号压缩成 i64 查 `id_card_i64`（**仅作登录标识，不用于 ID**）
/// - 姓名可能重名，命中多条直接拒绝（提示改用唯一标识）
/// - 最后用 `username` 精确匹配兜底（PANGU 保留名、注册用户、旧库账号）
pub fn find_login(db: &Connection, input: &str) -> Result<LoginRow> {
    let input = input.trim();
    let kind = classify_login(input);
    let rows = match kind {
        LoginKind::Phone => query_login_rows(
            db,
            "phone=?1",
            rusqlite::types::Value::Text(input.to_string()),
        )?,
        LoginKind::IdCard => match valid_card(input).and_then(|c| IdCard::parse(&c)) {
            Some(c) => query_login_rows(
                db,
                "id_card_i64=?1",
                rusqlite::types::Value::Integer(c.as_i64()),
            )?,
            None => Vec::new(),
        },
        LoginKind::Name => query_login_rows(
            db,
            "name=?1",
            rusqlite::types::Value::Text(input.to_string()),
        )?,
        LoginKind::Email => query_login_rows(
            db,
            "email=?1",
            rusqlite::types::Value::Text(input.to_ascii_lowercase()),
        )?,
    };
    if rows.len() > 1 {
        return Err(anyhow!(
            "该{}对应多个用户，请改用手机号或身份证号登录",
            kind.label()
        ));
    }
    if let Some(row) = rows.into_iter().next() {
        return Ok(row);
    }
    let fallback = query_login_rows(
        db,
        "username=?1",
        rusqlite::types::Value::Text(input.to_string()),
    )?;
    fallback
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("用户名或密码错误"))
}

/// 该用户 ID 是否为创世种子 PANGU（线上 id 形态比较）。
pub fn is_pangu(uid: &str) -> bool {
    uid == to_wire(PANGU_ID)
}
