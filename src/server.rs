//! a11 服务端：认证（argon2 + 角色）、统一会话模型、消息持久化与离线缓存。
//!
//! # 架构
//!
//! 服务端内置 HTTP 服务，浏览器直接访问即用（无独立客户端）：
//!
//! - `GET /`、`GET /css/*`、`GET /js/*` —— 静态网页（frontend/ 目录）
//! - `POST /api/cmd` —— 命令：请求体即一条 `ClientMsg`（JSON），
//!   响应为 `{"ok":true,"responses":[ServerMsg...]}` 或 `{"ok":false,"error":"..."}`
//! - `GET /api/events` —— 事件轮询：返回该会话积压的 `[ServerMsg...]`
//! - `POST /api/import_excel` —— PANGU 特殊公民：上传花名册 xlsx 原始字节，
//!   返回解析出的用户清单预览（不写库）；确认后用 `import_users` 命令入库
//!
//! 会话用 HttpOnly Cookie `a11_sid` 标识；首次访问自动签发匿名会话，
//! 登录成功后同一 token 绑定到用户。
//!
//! # 领域模型约定
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 线上 JSON 仍用十进制字符串承载 id（`id_string` / `parse_id`），
//!   避免 JS Number 精度丢失；收发边界做转换，协议形状对前端零变化。
//! - 会话即 `Group`（`IdKind::Group`），成员关系即 `Relation { id, parent }`：
//!   `relations.id` 是用户，`relations.parent` 是组。2 人组为私聊，≥3 人为群聊。
//! - 私聊在同一对用户间复用，不会重复创建。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

mod import;

use anyhow::{anyhow, Context, Result};
use argon2::password_hash::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use a11::model::{
    classify_login, id_string, parse_id, valid_card,
    BeijingTimeId, Block, Changes, ClientMsg, IdCard, IdKind, LoginKind, Message, RawChange,
    ResourceId, ServerConversation as Conversation, ServerMsg, UserInfo, WireBlock,
};

/// 线上 id（十进制字符串）→ 领域原始 i64。非法串返回错误。
fn to_raw(s: &str) -> Result<i64> {
    let id = parse_id(s).ok_or_else(|| anyhow!("非法 id: {s}"))?;
    if !id.is_valid() {
        return Err(anyhow!("非法 id: {s}"));
    }
    Ok(id.as_i64())
}

/// 领域原始 i64 → 线上 id（十进制字符串）。
fn to_wire(raw: i64) -> String {
    id_string(a11::model::Id::<{ a11::model::Timezone::BEIJING }>::from_raw(raw))
}

// ============================================================
// 会话（HTTP Cookie token → 用户 + 事件积压队列）
// ============================================================

/// 一个浏览器会话。uid 为 None 表示尚未登录（匿名）。
#[derive(Default)]
struct Session {
    uid: Mutex<Option<String>>,
    /// 未被轮询走的服务端事件
    events: Mutex<Vec<ServerMsg>>,
}

impl Session {
    fn push(&self, msg: ServerMsg) {
        self.events.lock().unwrap().push(msg);
    }
    fn drain(&self) -> Vec<ServerMsg> {
        std::mem::take(&mut self.events.lock().unwrap())
    }
}

#[derive(Clone)]
struct AppState {
    db: Arc<Mutex<Connection>>,
    /// token → 会话
    sessions: Arc<Mutex<HashMap<String, Arc<Session>>>>,
    /// 线上 id 字符串 → token（在线用户索引）
    online: Arc<Mutex<HashMap<String, String>>>,
    /// 全局时间 id 生成器（单调，读时钟）
    ids: Arc<Mutex<BeijingTimeId>>,
}

impl AppState {
    /// 生成下一个领域 id，返回线上字符串形式。
    fn new_id(&self, kind: IdKind) -> String {
        let mut generator = self.ids.lock().unwrap();
        let id = generator.next_id(kind);
        to_wire(id.as_i64())
    }

    /// 批量生成 id：首个读时钟 `next_id`，其余 `add1_id`。
    ///
    /// 花名册导入集中发生在 1 毫秒附近，逐条读时钟没有必要；
    /// 一次加锁 + 首个校时 + 后续纯递增即可，且保证严格单调。
    fn new_ids(&self, kind: IdKind, n: usize) -> Vec<String> {
        let mut generator = self.ids.lock().unwrap();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let id = if i == 0 {
                generator.next_id(kind)
            } else {
                generator.add1_id(kind)
            };
            out.push(to_wire(id.as_i64()));
        }
        out
    }

    /// 生成 64 位十六进制随机 token。
    fn new_token() -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// 取 cookie 中的 token；无有效会话则新建匿名会话。
    /// 返回 (token, 会话, 是否为新建会话)。
    fn session_for(&self, token: Option<&str>) -> (String, Arc<Session>, bool) {
        if let Some(t) = token {
            let sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get(t) {
                return (t.to_string(), s.clone(), false);
            }
        }
        let token = Self::new_token();
        let session = Arc::new(Session::default());
        self.sessions
            .lock()
            .unwrap()
            .insert(token.clone(), session.clone());
        (token, session, true)
    }

/// 把 uid 绑定到 token 会话；若该用户已在别处登录，旧会话失效。
fn bind_session(&self, token: &str, session: &Arc<Session>, uid: String) {
    {
        let mut online = self.online.lock().unwrap();
        if let Some(old_token) = online.get(&uid).cloned() {
            if old_token != token {
                self.sessions.lock().unwrap().remove(&old_token);
            }
        }
        online.insert(uid.clone(), token.to_string());
    }
    *session.uid.lock().unwrap() = Some(uid);
}

    /// 解除 token 会话与用户的绑定。
    fn unbind_session(&self, token: &str, session: &Arc<Session>) {
        if let Some(uid) = session.uid.lock().unwrap().take() {
            let mut online = self.online.lock().unwrap();
            if online.get(&uid).map(String::as_str) == Some(token) {
                online.remove(&uid);
            }
        }
    }
}

// ============================================================
// 业务逻辑（与传输层无关）
// ============================================================

/// 把 messages 表的一行映射为线上 Message（调用方已按 SELECT 顺序取列）。
fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: to_wire(r.get::<_, i64>(0)?),
        conv_id: to_wire(r.get::<_, i64>(1)?),
        sender_id: to_wire(r.get::<_, i64>(2)?),
        sender_name: r.get(3)?,
        content: r.get(4)?,
        created_at: r.get(5)?,
    })
}

fn now() -> String {
    // 用项目自有 DateTime（北京时间），替代 chrono
    let dt = a11::model::BeijingDateTime::now();
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

fn hash_password(password: &str) -> Result<String> {
    use argon2::password_hash::SaltString;
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("密码哈希失败: {e}"))?;
    Ok(hash.to_string())
}

fn verify_password(password: &str, stored: &str) -> bool {
    let parsed = match PasswordHash::new(stored) {
        Ok(p) => p,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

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
             id_card_i64 INTEGER NOT NULL DEFAULT 0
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

fn init_db(ids: &mut BeijingTimeId) -> Result<Connection> {
    // 先检查数据库是否存在：不存在则新建（Connection::open 会自动创建文件）
    let db_path = std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string());
    if !std::path::Path::new(&db_path).exists() {
        println!("[初始化] 数据库不存在，新建 {db_path}");
    }
    let conn = Connection::open(&db_path).context("打开数据库失败")?;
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
    ] {
        if !existing.iter().any(|c| c == col) {
            conn.execute(ddl, [])?;
            println!("[迁移] users 表已补充通讯录字段 {col}");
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
            "INSERT OR IGNORE INTO users (id,username,password_hash,role,created_at,name) VALUES (?1,?2,?3,'admin',?4,'PANGU')",
            params![PANGU_ID, PANGU_USERNAME, hash, now()],
        )?;
        println!("[初始化] 已注入创世账号 PANGU（id=0，创世期拥有者）");
    }
    Ok(conn)
}

fn role_of(db: &Connection, uid: i64) -> Result<String> {
    let s: String = db.query_row("SELECT role FROM users WHERE id=?1", params![uid], |r| r.get(0))?;
    Ok(s)
}

fn is_admin(role: &str) -> bool {
    role == "admin"
}

fn username_of(db: &Connection, uid: i64) -> Result<String> {
    Ok(db.query_row("SELECT username FROM users WHERE id=?1", params![uid], |r| r.get(0))?)
}

/// 登录行：id / username / password_hash / name / dept / phone / email
type LoginRow = (i64, String, String, String, String, String, String);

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
fn find_login(db: &Connection, input: &str) -> Result<LoginRow> {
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

fn users_snapshot(state: &AppState) -> Result<Vec<UserInfo>> {
    let db = state.db.lock().unwrap();
    let online = state.online.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT id, username, role, name, dept, phone, email FROM users ORDER BY username",
    )?;
    let rows = stmt.query_map([], |r| {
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
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, username, role_s, name, dept, phone, email) = row?;
        let id = to_wire(id_raw);
        out.push(UserInfo {
            online: online.contains_key(&id),
            id,
            username,
            name,
            dept,
            phone,
            email,
            role: role_s,
        });
    }
    Ok(out)
}

fn conversations_snapshot(state: &AppState, uid: &str) -> Result<Vec<Conversation>> {
    let uid_raw = to_raw(uid)?;
    let db = state.db.lock().unwrap();
    let mut stmt = db.prepare(
        "SELECT g.id, g.name, g.created_at FROM groups g
         JOIN relations r ON r.parent = g.id
         WHERE r.id = ?1 ORDER BY g.created_at DESC",
    )?;
    let rows = stmt.query_map(params![uid_raw], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id_raw, name, created_at) = row?;
        let mut mstmt = db.prepare("SELECT id FROM relations WHERE parent=?1 ORDER BY id")?;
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
    Ok(out)
}

/// 把事件投递给某个在线用户的事件队列。
fn send_to(state: &AppState, uid: &str, msg: ServerMsg) {
    let token = {
        let online = state.online.lock().unwrap();
        online.get(uid).cloned()
    };
    if let Some(token) = token {
        let session = {
            let sessions = state.sessions.lock().unwrap();
            sessions.get(&token).cloned()
        };
        if let Some(s) = session {
            s.push(msg);
        }
    }
}

fn broadcast_users(state: &AppState) {
    let users = match users_snapshot(state) {
        Ok(u) => u,
        Err(e) => {
            eprintln!("[警告] 生成用户列表失败: {e}");
            return;
        }
    };
    let sessions = state.sessions.lock().unwrap();
    for s in sessions.values() {
        if s.uid.lock().unwrap().is_some() {
            s.push(ServerMsg::Users { users: users.clone() });
        }
    }
}

/// PANGU 特殊公民流程守卫：登录者必须是 PANGU，且用户数 < 2（服务端仅 PANGU）。
fn check_import_allowed(state: &AppState, session: &Arc<Session>) -> Result<()> {
    let uid = session
        .uid
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| anyhow!("尚未登录"))?;
    if uid != to_wire(PANGU_ID) {
        return Err(anyhow!("仅创世账号 PANGU 可执行用户导入"));
    }
    let count: i64 = {
        let db = state.db.lock().unwrap();
        db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?
    };
    if count >= 2 {
        return Err(anyhow!("用户数已 ≥ 2，用户导入入口已关闭"));
    }
    Ok(())
}

/// 上传 xlsx → 解析花名册 → 返回预览（不写库）
///
/// 导入只在服务器启用时执行一次，故严格校验：不合规的行整行不导入，
/// `skipped_rows` 逐行给出原因，后续由「人员录入」补录。
fn import_preview(state: &AppState, session: &Arc<Session>, bytes: &[u8]) -> Result<serde_json::Value> {
    check_import_allowed(state, session)?;
    let (mut users, skipped) = import::parse_roster(bytes)?;
    // 服务端重新推导登录名 / 初始密码（前端只负责展示与回传原始字段）
    for u in &mut users {
        let (username, password, warning) = import::build_account(&u.name, &u.phone, &u.id_card);
        u.username = username;
        u.password = password;
        u.warning = warning;
    }
    Ok(serde_json::json!({
        "ok": true,
        "users": users,
        "total": users.len(),
        "skipped": skipped.len(),
        "skipped_rows": skipped,
    }))
}

/// 处理单条客户端命令，返回应直接响应给调用方的 ServerMsg 列表。
/// 广播/他人事件通过 send_to / broadcast_users 投递。
fn handle_msg(
    state: &AppState,
    token: &str,
    session: &Arc<Session>,
    msg: ClientMsg,
) -> Result<Vec<ServerMsg>> {
    let mut out = Vec::new();
    match msg {
        ClientMsg::Register { username, password } => {
            let username = username.trim().to_string();
            if username.is_empty() || username.len() > 24 || username.contains(' ') {
                return Err(anyhow!("用户名不能为空、不能含空格且不超过 24 字节"));
            }
            if username.eq_ignore_ascii_case(PANGU_USERNAME) {
                return Err(anyhow!("用户名 PANGU 为系统保留（创世种子），不可注册"));
            }
            if password.len() < 6 {
                return Err(anyhow!("密码至少 6 位"));
            }
            let hash = hash_password(&password)?;
            let id = state.new_id(IdKind::User);
            let id_raw = to_raw(&id)?;
            let db = state.db.lock().unwrap();
            db.execute(
                "INSERT INTO users (id,username,password_hash,role,created_at,name) VALUES (?1,?2,?3,?4,?5,?6)",
                params![id_raw, username, hash, "user", now(), username],
            )
            .map_err(|e| {
                if e.to_string().contains("UNIQUE") {
                    anyhow!("用户名已存在")
                } else {
                    anyhow!("注册失败: {e}")
                }
            })?;
            out.push(ServerMsg::Ok {
                message: "注册成功，请登录".to_string(),
            });
        }

        ClientMsg::Login { username, password } => {
            let (id_raw, real_username, hash, my_name, my_dept, my_phone, my_email) = {
                let db = state.db.lock().unwrap();
                find_login(&db, &username)?
            };
            if !verify_password(&password, &hash) {
                return Err(anyhow!("用户名或密码错误"));
            }
            let role = {
                let db = state.db.lock().unwrap();
                role_of(&db, id_raw)?
            };
            let id = to_wire(id_raw);

            state.bind_session(token, session, id.clone());

            let users = users_snapshot(state)?;
            let conversations = conversations_snapshot(state, &id)?;
            // PANGU 特殊公民：服务端仅 PANGU 一个用户时，引导网页进入花名册导入界面
            let needs_import = real_username == PANGU_USERNAME && users.len() < 2;
            out.push(ServerMsg::Ready {
                me: UserInfo {
                    id: id.clone(),
                    username: real_username,
                    name: my_name,
                    dept: my_dept,
                    phone: my_phone,
                    email: my_email,
                    role,
                    online: true,
                },
                users,
                conversations,
                needs_import,
            });

            // 离线消息补发：作为登录响应直接返回
            let pending: Vec<Message> = {
                let db = state.db.lock().unwrap();
                let mut stmt = db.prepare(
                    "SELECT m.id, m.conv_id, m.sender_id, m.sender_name, m.content, m.created_at
                     FROM offline_queue q JOIN messages m ON m.id = q.message_id
                     WHERE q.user_id = ?1 ORDER BY m.created_at",
                )?;
                let rows = stmt.query_map(params![id_raw], row_to_message)?;
                rows.collect::<std::result::Result<Vec<_>, _>>()?
            };
            for m in &pending {
                out.push(ServerMsg::Message { message: m.clone() });
            }
            if !pending.is_empty() {
                let db = state.db.lock().unwrap();
                db.execute("DELETE FROM offline_queue WHERE user_id=?1", params![id_raw])?;
            }
            out.push(ServerMsg::OfflineDelivered {
                count: pending.len(),
            });

            broadcast_users(state);
        }

        ClientMsg::Logout => {
            state.unbind_session(token, session);
            broadcast_users(state);
            out.push(ServerMsg::Ok {
                message: "已退出登录".to_string(),
            });
        }

        ClientMsg::ListUsers => {
            out.push(ServerMsg::Users {
                users: users_snapshot(state)?,
            });
        }

        ClientMsg::ListConversations => {
            let uid = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            out.push(ServerMsg::Conversations {
                conversations: conversations_snapshot(state, &uid)?,
            });
        }

        ClientMsg::CreateConversation { name, member_ids } => {
            let me = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            let me_raw = to_raw(&me)?;
            let mut others: Vec<String> = member_ids;
            others.sort();
            others.dedup();
            others.retain(|m| m != &me);
            if others.is_empty() {
                return Err(anyhow!("请选择成员"));
            }
            let mut others_raw: Vec<i64> = others
                .iter()
                .map(|m| to_raw(m))
                .collect::<Result<Vec<_>>>()?;
            others_raw.sort_unstable();
            others_raw.dedup();

            let mut members_raw = others_raw.clone();
            members_raw.push(me_raw);
            members_raw.sort_unstable();

            {
                let db = state.db.lock().unwrap();
                for m in &members_raw {
                    let exists: Option<i64> = db
                        .query_row("SELECT 1 FROM users WHERE id=?1", params![m], |r| r.get(0))
                        .optional()?;
                    if exists.is_none() {
                        return Err(anyhow!("成员不存在"));
                    }
                }
                if members_raw.len() > 2 && !is_admin(&role_of(&db, me_raw)?) {
                    return Err(anyhow!("仅管理员可创建群聊（3 人及以上）"));
                }
            }

            let conv = if members_raw.len() == 2 {
                let existing: Option<(i64, String, String)> = {
                    let db = state.db.lock().unwrap();
                    let other = others_raw[0];
                    db.query_row(
                        "SELECT g.id, g.name, g.created_at FROM groups g
                         WHERE (SELECT COUNT(*) FROM relations r WHERE r.parent=g.id)=2
                           AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?1)
                           AND EXISTS (SELECT 1 FROM relations r WHERE r.parent=g.id AND r.id=?2)
                         LIMIT 1",
                        params![me_raw, other],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?
                };
                if let Some((id_raw, cname, created)) = existing {
                    Conversation {
                        id: to_wire(id_raw),
                        name: cname,
                        members: members_raw.iter().map(|&m| to_wire(m)).collect(),
                        created_at: created,
                    }
                } else {
                    create_conv(state, "", &members_raw)?
                }
            } else {
                create_conv(state, &name, &members_raw)?
            };

            for m in &conv.members {
                send_to(
                    state,
                    m,
                    ServerMsg::ConversationCreated {
                        conversation: conv.clone(),
                    },
                );
            }
        }

        ClientMsg::SendMessage { conv_id, content } => {
            let me = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            let me_raw = to_raw(&me)?;
            let conv_raw = to_raw(&conv_id)?;
            let content = content.trim().to_string();
            if content.is_empty() {
                return Err(anyhow!("消息不能为空"));
            }
            let (members_raw, sender_name) = {
                let db = state.db.lock().unwrap();
                let in_conv: Option<i64> = db
                    .query_row(
                        "SELECT 1 FROM relations WHERE parent=?1 AND id=?2",
                        params![conv_raw, me_raw],
                        |r| r.get(0),
                    )
                    .optional()?;
                if in_conv.is_none() {
                    return Err(anyhow!("你不是该会话成员"));
                }
                let mut stmt = db.prepare("SELECT id FROM relations WHERE parent=?1")?;
                let members = stmt
                    .query_map(params![conv_raw], |r| r.get::<_, i64>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                (members, username_of(&db, me_raw)?)
            };

            let id = state.new_id(IdKind::Resource);
            let id_raw = to_raw(&id)?;
            let msg = Message {
                id,
                conv_id: conv_id.clone(),
                sender_id: me,
                sender_name,
                content,
                created_at: now(),
            };
            {
                let db = state.db.lock().unwrap();
                db.execute(
                    "INSERT INTO messages (id,conv_id,sender_id,sender_name,content,created_at)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                    params![id_raw, conv_raw, to_raw(&msg.sender_id)?, msg.sender_name, msg.content, msg.created_at],
                )?;
            }

            let mut offline = Vec::new();
            for &m in &members_raw {
                let mid = to_wire(m);
                let token_of = {
                    let online = state.online.lock().unwrap();
                    online.get(&mid).cloned()
                };
                if let Some(t) = token_of {
                    let target = {
                        let sessions = state.sessions.lock().unwrap();
                        sessions.get(&t).cloned()
                    };
                    if let Some(s) = target {
                        s.push(ServerMsg::Message { message: msg.clone() });
                        continue;
                    }
                }
                offline.push(mid);
            }
            if !offline.is_empty() {
                let db = state.db.lock().unwrap();
                for uid in offline {
                    db.execute(
                        "INSERT OR IGNORE INTO offline_queue (user_id,message_id) VALUES (?1,?2)",
                        params![to_raw(&uid)?, id_raw],
                    )?;
                }
            }
        }

        ClientMsg::ListMessages {
            conv_id,
            before,
            limit,
        } => {
            let me = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            let me_raw = to_raw(&me)?;
            let conv_raw = to_raw(&conv_id)?;
            // 必须是会话成员才能拉历史
            let in_conv: Option<i64> = {
                let db = state.db.lock().unwrap();
                db.query_row(
                    "SELECT 1 FROM relations WHERE parent=?1 AND id=?2",
                    params![conv_raw, me_raw],
                    |r| r.get(0),
                )
                .optional()?
            };
            if in_conv.is_none() {
                return Err(anyhow!("你不是该会话成员"));
            }
            let before_raw: Option<i64> = if before.is_empty() {
                None
            } else {
                Some(to_raw(&before)?)
            };
            let cap = limit.clamp(1, 200);
            let take = (cap + 1) as i64; // 多取一条判断 has_more
            let (mut rows, has_more) = {
                let db = state.db.lock().unwrap();
                // before 缺省时用 i64::MAX 作上界（所有 id 都小于它），统一占位符避免参数数量不一致
                let upper = before_raw.unwrap_or(i64::MAX);
                let mut stmt = db.prepare(
                    "SELECT id,conv_id,sender_id,sender_name,content,created_at
                     FROM messages WHERE conv_id=?1 AND id<?2
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let collected = stmt
                    .query_map(params![conv_raw, upper, take], row_to_message)?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let more = collected.len() > cap;
                let page = collected.into_iter().take(cap).collect::<Vec<_>>();
                (page, more)
            };
            rows.reverse(); // 按 id 升序下发，前端直接追加到顶部
            out.push(ServerMsg::Messages {
                conv_id,
                messages: rows,
                has_more,
            });
        }

        ClientMsg::PullBlocks { since, limit } => {
            let me = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            let me_raw = to_raw(&me)?;
            let since_raw: i64 = if since.is_empty() {
                0
            } else {
                to_raw(&since)?
            };
            let take = (limit.clamp(1, 200) + 1) as i64;
            // 取当前用户可见的所有会话中、id 在 (since, +∞) 的消息
            let collected: Vec<Message> = {
                let db = state.db.lock().unwrap();
                let mut stmt = db.prepare(
                    "SELECT m.id,m.conv_id,m.sender_id,m.sender_name,m.content,m.created_at
                     FROM messages m
                     JOIN relations r ON r.parent = m.conv_id AND r.id = ?1
                     WHERE m.id > ?2
                     ORDER BY m.id ASC LIMIT ?3",
                )?;
                stmt.query_map(params![me_raw, since_raw, take], row_to_message)?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            let has_more = collected.len() > limit.clamp(1, 200);
            let page = collected
                .into_iter()
                .take(limit.clamp(1, 200))
                .collect::<Vec<_>>();

            let blocks: Vec<WireBlock> = if page.is_empty() {
                Vec::new()
            } else {
                let start = BeijingTimeId::new(since_raw);
                let end_raw = to_raw(&page.last().unwrap().id)?;
                let end = BeijingTimeId::new(end_raw);
                let changes = Changes::from_vec(
                    page.iter()
                        .map(|m| {
                            let raw = to_raw(&m.id)?;
                            let rid = ResourceId::new(BeijingTimeId::new(raw));
                            let payload = serde_json::to_vec(m)?;
                            Ok(RawChange::alive(rid, payload))
                        })
                        .collect::<Result<Vec<_>>>()?,
                );
                let block = Block::new(start, end, changes);
                vec![WireBlock::from_domain(&block)]
            };
            out.push(ServerMsg::Blocks { blocks, has_more });
        }

        ClientMsg::SetRole { user_id, role } => {
            let me = session.uid.lock().unwrap().clone().ok_or_else(|| anyhow!("尚未登录"))?;
            let me_raw = to_raw(&me)?;
            let target_raw = to_raw(&user_id)?;
            {
                let db = state.db.lock().unwrap();
                if !is_admin(&role_of(&db, me_raw)?) {
                    return Err(anyhow!("仅管理员可修改角色"));
                }
                db.execute(
                    "UPDATE users SET role=?1 WHERE id=?2",
                    params![role, target_raw],
                )?;
            }
            out.push(ServerMsg::Ok {
                message: "角色已更新".to_string(),
            });
            broadcast_users(state);
        }

        ClientMsg::ImportUsers { users } => {
            check_import_allowed(state, session)?;
            let mut created = 0usize;
            // 未写入的行逐条记录原因（导入只做一次，落选人员靠「人员录入」补录）
            let mut skipped_rows: Vec<import::ImportSkipped> = Vec::new();

            // 待写入行：(username, hash, name, dept, phone, email, id_card_i64)
            let mut pending: Vec<(String, String, String, String, String, String, i64)> =
                Vec::new();
            {
                let db = state.db.lock().unwrap();
                for u in &users {
                    // 防御前端篡改：按与解析阶段完全相同的严格规则复核，
                    // 任一不合规即整行不写入（宁少勿错）。
                    let (phone, email, card) =
                        match import::validate_row(&u.name, &u.phone, &u.email, &u.id_card) {
                            Ok(v) => v,
                            Err(reason) => {
                                skipped_rows.push(import::ImportSkipped {
                                    name: u.name.clone(),
                                    phone: u.phone.clone(),
                                    dept: u.dept.clone(),
                                    reason: reason.to_string(),
                                });
                                continue;
                            }
                        };
                    // 不信任前端传入的 username/password，服务端按花名册原始字段重新推导
                    let (username, password, _) = import::build_account(&u.name, &phone, &card);
                    if username.is_empty()
                        || password.is_empty()
                        || username.eq_ignore_ascii_case(PANGU_USERNAME)
                        || username.len() > 24
                    {
                        skipped_rows.push(import::ImportSkipped {
                            name: u.name.clone(),
                            phone: phone.clone(),
                            dept: u.dept.clone(),
                            reason: format!("登录名不可用（{username}）"),
                        });
                        continue;
                    }
                    // 身份证压缩成 i64，仅作登录标识；用户 ID 仍由 TimeId 生成。
                    // 手机号保持字符串写入 phone TEXT，不压缩。
                    let id_card_i64 = if card.is_empty() {
                        0
                    } else {
                        IdCard::parse(&card).map(|c| c.as_i64()).unwrap_or(0)
                    };
                    // 与库内已有用户查重：登录名 / 企业邮箱 / 身份证都必须是登录标识，不得歧义
                    let dup: Option<String> = db
                        .query_row(
                            "SELECT CASE
                                WHEN EXISTS(SELECT 1 FROM users WHERE username=?1) THEN '登录名'
                                WHEN EXISTS(SELECT 1 FROM users WHERE email=?2 AND email<>'') THEN '企业邮箱'
                                WHEN ?3<>0 AND EXISTS(SELECT 1 FROM users WHERE id_card_i64=?3) THEN '身份证'
                                ELSE NULL END",
                            params![username, email, id_card_i64],
                            |r| r.get(0),
                        )
                        .unwrap_or(None);
                    if let Some(what) = dup {
                        skipped_rows.push(import::ImportSkipped {
                            name: u.name.clone(),
                            phone: phone.clone(),
                            dept: u.dept.clone(),
                            reason: format!("与已有用户{what}重复"),
                        });
                        continue;
                    }
                    let hash = hash_password(&password)?;
                    pending.push((
                        username,
                        hash,
                        u.name.clone(),
                        u.dept.clone(),
                        phone,
                        email,
                        id_card_i64,
                    ));
                }
            }

            // 一次加锁批量生成 id：首个 next_id 读时钟，其余 add1_id（同 1ms 附近）
            let ids = state.new_ids(IdKind::User, pending.len());
            {
                let db = state.db.lock().unwrap();
                for (row, id) in pending.iter().zip(ids.iter()) {
                    let (username, hash, name, dept, phone, email, id_card_i64) = row;
                    let res = db.execute(
                        "INSERT INTO users (id,username,password_hash,role,created_at,name,dept,phone,email,id_card_i64) VALUES (?1,?2,?3,'user',?4,?5,?6,?7,?8,?9)",
                        params![
                            id.as_str(), username, hash, now(), name, dept, phone, email,
                            id_card_i64
                        ],
                    );
                    match res {
                        Ok(_) => created += 1,
                        // 唯一索引兜底冲突（并发 / 库内已有同类登录标识）
                        Err(_) => skipped_rows.push(import::ImportSkipped {
                            name: name.clone(),
                            phone: phone.clone(),
                            dept: dept.clone(),
                            reason: "写入冲突（登录名 / 企业邮箱 / 身份证与已有用户重复）"
                                .to_string(),
                        }),
                    }
                }
            }
            if created == 0 {
                return Err(anyhow!(
                    "没有可导入的用户（{} 行全部不合规或与已有用户重复）",
                    skipped_rows.len()
                ));
            }
            out.push(ServerMsg::ImportDone {
                created,
                skipped: skipped_rows.len(),
                skipped_rows,
            });
            broadcast_users(state);
        }
    }
    Ok(out)
}

fn create_conv(state: &AppState, name: &str, members: &[i64]) -> Result<Conversation> {
    let id = state.new_id(IdKind::Group);
    let id_raw = to_raw(&id)?;
    let created = now();
    let db = state.db.lock().unwrap();
    db.execute(
        "INSERT INTO groups (id,name,created_at) VALUES (?1,?2,?3)",
        params![id_raw, name, created],
    )?;
    for &m in members {
        db.execute(
            "INSERT OR IGNORE INTO relations (id,parent) VALUES (?1,?2)",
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

// ============================================================
// HTTP 层（手写最小实现：静态文件 + /api/cmd + /api/events）
// ============================================================

const COOKIE_NAME: &str = "a11_sid";
const MAX_HEAD: usize = 32 * 1024;
/// xlsx 上传需要更大的请求体上限（花名册文件通常几十 KB ~ 几 MB）
const MAX_BODY: usize = 32 * 1024 * 1024;
const FRONTEND_DIR: &str = "frontend";

/// 默认数据库路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）
const DB_PATH: &str = "a11_server.db";
/// 创世种子（见 PANGU 设计文档）
const PANGU_ID: i64 = 0;
const PANGU_USERNAME: &str = "PANGU";

struct Request {
    method: String,
    path: String,
    cookie_token: Option<String>,
    body: Vec<u8>,
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    set_cookie: Option<String>,
}

impl Response {
    fn json(body: String) -> Self {
        Response {
            status: 200,
            content_type: "application/json; charset=utf-8",
            body: body.into_bytes(),
            set_cookie: None,
        }
    }
    fn text(status: u16, body: &str) -> Self {
        Response {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
            set_cookie: None,
        }
    }
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 从 Cookie 头提取 token。
fn parse_cookie(header: &str) -> Option<String> {
    let prefix = format!("{COOKIE_NAME}=");
    for pair in header.split(';') {
        let pair = pair.trim();
        if let Some(v) = pair.strip_prefix(&prefix) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 读取并解析一个 HTTP 请求（支持 GET/POST + Content-Length body）。
async fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let (mut reader, _) = stream.split();
    let mut reader = BufReader::new(&mut reader);

    // 读头部（逐行，直到空行）
    let mut head = String::new();
    let mut total = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(anyhow!("连接已关闭"));
        }
        total += n;
        if total > MAX_HEAD {
            return Err(anyhow!("请求头过大"));
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        head.push_str(trimmed);
        head.push('\n');
    }

    let mut lines = head.lines();
    let request_line = lines.next().ok_or_else(|| anyhow!("空请求"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let path = parts.next().unwrap_or("/").to_string();

    let mut content_length = 0usize;
    let mut cookie = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k.as_str() {
                "content-length" => {
                    content_length = v.parse().map_err(|_| anyhow!("Content-Length 非法"))?
                }
                "cookie" => cookie = parse_cookie(v),
                _ => {}
            }
        }
    }
    if content_length > MAX_BODY {
        return Err(anyhow!("请求体过大"));
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).await?;
    }

    // 去掉 query string
    let path = path.split('?').next().unwrap_or("/").to_string();
    Ok(Request { method, path, cookie_token: cookie, body })
}

/// 静态文件：路径安全检查 + 读文件。
async fn serve_static(path: &str) -> Response {
    let rel = if path == "/" { "/index.html" } else { path };
    if rel.contains("..") {
        return Response::text(400, "非法路径");
    }
    let fs_path = format!("{FRONTEND_DIR}{}", rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    match tokio::fs::read(&fs_path).await {
        Ok(bytes) => Response {
            status: 200,
            content_type: mime_of(rel),
            body: bytes,
            set_cookie: None,
        },
        Err(_) => Response::text(404, "404 Not Found"),
    }
}

/// 处理一个 HTTP 请求并生成响应。
async fn handle_request(state: &AppState, req: Request) -> Response {
    // 动态 API
    if req.path == "/api/cmd" {
        if req.method != "POST" {
            return Response::text(405, "仅支持 POST");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let mut resp = match serde_json::from_slice::<ClientMsg>(&req.body) {
            Ok(msg) => match handle_msg(state, &token, &session, msg) {
                Ok(responses) => Response::json(format!(
                    "{}",
                    serde_json::json!({ "ok": true, "responses": responses })
                )),
                Err(e) => Response::json(format!(
                    "{}",
                    serde_json::json!({ "ok": false, "error": e.to_string() })
                )),
            },
            Err(e) => Response::json(format!(
                "{}",
                serde_json::json!({ "ok": false, "error": format!("协议格式错误: {e}") })
            )),
        };
        if fresh {
            resp.set_cookie = Some(format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax"));
        }
        return resp;
    }
    if req.path == "/api/events" {
        if req.method != "GET" {
            return Response::text(405, "仅支持 GET");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let events = session.drain();
        let mut resp = Response::json(format!(
            "{}",
            serde_json::json!({ "ok": true, "events": events })
        ));
        if fresh {
            resp.set_cookie = Some(format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax"));
        }
        return resp;
    }
    if req.path == "/api/import_excel" {
        if req.method != "POST" {
            return Response::text(405, "仅支持 POST");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let mut resp = match import_preview(state, &session, &req.body) {
            Ok(v) => Response::json(v.to_string()),
            Err(e) => Response::json(
                serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            ),
        };
        if fresh {
            resp.set_cookie = Some(format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax"));
        }
        return resp;
    }

    // 其余路径一律按静态文件处理（仅 GET）
    if req.method != "GET" && req.method != "HEAD" {
        return Response::text(405, "仅支持 GET");
    }
    serve_static(&req.path).await
}

async fn write_response(stream: &mut TcpStream, resp: Response) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n",
        resp.status,
        status_text(resp.status),
        resp.content_type,
        resp.body.len()
    );
    if let Some(cookie) = &resp.set_cookie {
        head.push_str(&format!("Set-Cookie: {cookie}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    let _ = stream.write_all(&resp.body).await; // 客户端提前断开属正常
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
    Ok(())
}

async fn handle_conn(mut stream: TcpStream, state: AppState) -> Result<()> {
    let req = match read_request(&mut stream).await {
        Ok(r) => r,
        Err(_) => return Ok(()), // 解析失败/连接关闭：直接结束
    };
    let resp = handle_request(&state, req).await;
    let _ = write_response(&mut stream, resp).await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:42024".to_string());
    // 时间 id 生成器：next_id 每次读时钟并保证单调，初始值 0 即可
    let mut ids = BeijingTimeId::new(0);
    let conn = init_db(&mut ids)?;
    let state = AppState {
        db: Arc::new(Mutex::new(conn)),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        online: Arc::new(Mutex::new(HashMap::new())),
        ids: Arc::new(Mutex::new(ids)),
    };

    let listener = TcpListener::bind(&addr).await.context("绑定端口失败")?;
    println!("[a11 服务端] 已启动，浏览器访问 http://{addr}");

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let st = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle_conn(stream, st).await {
                        eprintln!("[警告] 请求异常: {e}");
                    }
                });
            }
            Err(e) => eprintln!("[警告] 接受连接失败: {e}"),
        }
    }
}
