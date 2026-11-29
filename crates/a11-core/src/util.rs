//! 通用工具：线上 id 转换、时间戳、密码哈希、数据库行映射。
//!
//! 线上 JSON 一律用十进制字符串承载 id（`id_string` / `parse_id`），
//! 避免 JS Number 精度丢失；收发边界做转换，协议形状对前端零变化。

use anyhow::{anyhow, Result};
use argon2::password_hash::PasswordHash;
use argon2::{Argon2, PasswordHasher, PasswordVerifier};
use rand::rngs::OsRng;

use crate::model::{id_string, parse_id, Message};

/// 线上 id（十进制字符串）→ 领域原始 i64。非法串返回错误。
pub fn to_raw(s: &str) -> Result<i64> {
    let id = parse_id(s).ok_or_else(|| anyhow!("非法 id: {s}"))?;
    if !id.is_valid() {
        return Err(anyhow!("非法 id: {s}"));
    }
    Ok(id.as_i64())
}

/// 领域原始 i64 → 线上 id（十进制字符串）。
pub fn to_wire(raw: i64) -> String {
    id_string(crate::model::Id::<{ crate::model::Timezone::BEIJING }>::from_raw(raw))
}

/// 当前北京时间戳字符串 `YYYY-MM-DD HH:MM:SS`（用项目自有 DateTime，不引 chrono）。
pub fn now() -> String {
    let dt = crate::model::BeijingDateTime::now();
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 从领域 Id 的 48 位时间戳还原 `YYYY-MM-DD HH:MM:SS`（与 [`now`] 同格式）。
/// 用于已去掉 `created_at` 列的表（如 `groups`），协议层继续输出时间。
pub fn datetime_of_id(raw: i64) -> String {
    use crate::model::{BeijingDateTime, Duration, Id, Timezone};
    let id = Id::<{ Timezone::BEIJING }>::from_raw(raw);
    let dt = BeijingDateTime::from_duration(Duration::from_millis(id.time_bits()));
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

pub fn hash_password(password: &str) -> Result<String> {
    use argon2::password_hash::SaltString;
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("密码哈希失败: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, stored: &str) -> bool {
    let parsed = match PasswordHash::new(stored) {
        Ok(p) => p,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// 把 messages 表的一行映射为线上 Message（调用方已按 SELECT 顺序取列）。
pub fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: to_wire(r.get::<_, i64>(0)?),
        conv_id: to_wire(r.get::<_, i64>(1)?),
        sender_id: to_wire(r.get::<_, i64>(2)?),
        sender_name: r.get(3)?,
        content: r.get(4)?,
        created_at: r.get(5)?,
    })
}
