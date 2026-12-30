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
    id_string(crate::DefaultId::from_raw(raw))
}

/// 当前北京时间戳字符串 `YYYY-MM-DD HH:MM:SS`（全库统一 const-time）。
pub fn now() -> String {
    let dt = const_time::DefaultDateTime::now();
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 指定北京时间的紧凑时间戳 `YYYYMMDD-HHMMSS`（导出文件名用，全库统一 const-time）。
pub fn compact_stamp(dt: const_time::DefaultDateTime) -> String {
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

/// 当前北京时间的紧凑时间戳 `YYYYMMDD-HHMMSS`。
pub fn file_stamp() -> String {
    compact_stamp(const_time::DefaultDateTime::now())
}

/// 当前北京时间的项目内部 i64（自 2000-03-01 起的毫秒数）。
/// 设备表等需要「存 i64、显示时再格式化」的时间列统一用这个值。
pub fn datetime_i64() -> i64 {
    const_time::DefaultDateTime::now()
        .as_duration()
        .as_millis()
}

/// 内部 i64 → `YYYY-MM-DD HH:MM:SS`；0 表示未填，显示为空。
pub fn datetime_text(raw: i64) -> String {
    if raw == 0 {
        return String::new();
    }
    use const_time::{DefaultDateTime as SystemDateTime, Duration};
    let dt = SystemDateTime::from_duration(Duration::from_millis(raw));
    let (y, mo, d, h, mi, s, _) = dt.ymd_hms();
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}")
}

/// 内部 i64 → ISO 8601（const-time 现成 `to_iso_string()`：毫秒 + 时区后缀，如
/// `2026-12-20T05:08:47.000+08:00`）；0 表示未填，显示为空。
/// 用于 IT 确认界面、采集器安装时间等需要人可读时间的字段；底层仍存毫秒，展示时格式化。
pub fn datetime_iso(raw: i64) -> String {
    if raw == 0 {
        return String::new();
    }
    use const_time::{DefaultDateTime as SystemDateTime, Duration};
    SystemDateTime::from_duration(Duration::from_millis(raw)).to_iso_string()
}

/// 兼容三种文本时间，取前 14 位数字即到秒：
/// - ISO 8601 `YYYY-MM-DDTHH:MM:SS.mmm+08:00`（const-time `to_iso_string()` 输出）；
/// - 旧 TEXT `YYYY-MM-DD HH:MM:SS`；
/// - PowerShell/WMI `YYYYMMDDHHMMSS.mmmmmm+480`。
/// 无法解析返回 0。末尾的毫秒/时区属于展示精度，界面往返不需要（底层存 i64）。
pub fn datetime_i64_from_text(text: &str) -> i64 {
    let digits: String = text
        .trim()
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(14)
        .collect();
    if digits.len() < 14 {
        return 0;
    }
    let num = |a: usize, b: usize| -> Option<i64> { digits.get(a..b)?.parse().ok() };
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(s)) =
        (num(0, 4), num(4, 6), num(6, 8), num(8, 10), num(10, 12), num(12, 14))
    else {
        return 0;
    };
    use const_time::DefaultDateTime as SystemDateTime;
    SystemDateTime::from_ymd(y, mo, d)
        .h(h)
        .min(mi)
        .s(s)
        .as_duration()
        .as_millis()
}

/// 外部 Unix 毫秒 → 内部 i64（const-time 基准）；0 / 负数返回 0。
///
/// 用于采集端从注册表 `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\InstallDate`
/// 等 OS 外部时间**直接数值换算**，绕开本地化日期文本解析——PowerShell 把
/// `Win32_OperatingSystem.InstallDate` 字符串化成 `11/27/2026 14:30:03`，
/// 会被 [`datetime_i64_from_text`] 误读成 1127 年。换算口径唯一入口是 const-time，
/// 业务代码不写死偏移。
pub fn datetime_i64_from_unix_ms(ms: i64) -> i64 {
    if ms <= 0 {
        return 0;
    }
    use const_time::{DefaultDateTime, Duration};
    DefaultDateTime::unix_duration_to_internal(Duration::from_millis(ms)).as_millis()
}

/// 数据库单元格（整数或旧文本）→ 内部 i64。
pub fn datetime_i64_from_value(v: &crate::rusqlite::types::Value) -> i64 {
    use crate::rusqlite::types::Value;
    match v {
        Value::Integer(n) => *n,
        Value::Text(s) => datetime_i64_from_text(s),
        Value::Real(n) => *n as i64,
        _ => 0,
    }
}

/// 数据库行取时间列（兼容旧 TEXT），统一得到内部 i64。
pub fn datetime_i64_from_row(
    row: &crate::rusqlite::Row<'_>,
    idx: usize,
) -> crate::rusqlite::Result<i64> {
    Ok(datetime_i64_from_value(&row.get::<_, crate::rusqlite::types::Value>(idx)?))
}

/// ProcessorId 十六进制串（16 位，64 bit）→ i64 位模式，用于库内压缩存储。
/// 解析失败（空串 / 非 hex / 超长）返回 0。例：`BFEBFBFF000306C3`。
pub fn cpu_hex_to_i64(hex: &str) -> i64 {
    crate::I64::from_hex(hex).as_i64()
}

/// 库内 i64 位模式 → ProcessorId 十六进制串（16 位大写）；0 表示未填，返回空串。
pub fn cpu_i64_to_hex(v: i64) -> String {
    if v == 0 {
        return String::new();
    }
    crate::I64::from_i64(v).to_hex()
}

/// 数据库单元格（Integer i64 / Text base64 / 十进制 / 旧 TEXT hex）→ ProcessorId 十六进制串。
/// 统一委托 [`crate::I64`]，兼容迁移前的旧库；0 表示未填，返回空串。
pub fn cpu_hex_from_value(v: &crate::rusqlite::types::Value) -> String {
    match crate::I64::from_sql(v) {
        Some(x) if x.as_i64() != 0 => x.to_hex(),
        _ => String::new(),
    }
}

/// MAC 规范化文本（`AA-BB-CC-DD-EE-FF`，12 位十六进制）→ 48 位 i64 值，用于库内压缩存储。
/// 只取十六进制数字；不足/超过 12 位或为空返回 0。例：`AA-BB-CC-DD-EE-FF` → `0xAABBCCDDEEFF`。
/// 48 位最大 `0xFFFFFFFFFFFF` 仍在 i64 正数区，无符号问题。
pub fn mac_text_to_i64(text: &str) -> i64 {
    let hex: Vec<u8> = text.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
    if hex.len() != 12 {
        return 0;
    }
    let s = std::str::from_utf8(&hex).unwrap_or("");
    u64::from_str_radix(s, 16).map(|v| v as i64).unwrap_or(0)
}

/// 库内 48 位 i64 → 规范化 MAC 文本（`AA-BB-CC-DD-EE-FF` 大写）；0 表示未填，返回空串。
pub fn mac_i64_to_text(v: i64) -> String {
    if v == 0 {
        return String::new();
    }
    let h = format!("{:012X}", v as u64);
    format!(
        "{}-{}-{}-{}-{}-{}",
        &h[0..2], &h[2..4], &h[4..6], &h[6..8], &h[8..10], &h[10..12]
    )
}

/// 数据库单元格（整数压缩值或旧 TEXT 行）→ MAC 文本，兼容迁移前旧库。
pub fn mac_hex_from_value(v: &crate::rusqlite::types::Value) -> String {
    use crate::rusqlite::types::Value;
    match v {
        Value::Integer(n) => mac_i64_to_text(*n),
        Value::Text(s) => s.trim().to_string(),
        _ => String::new(),
    }
}

/// GUID/UUID 文本或 I128 线上串 → **16 字节小端 BLOB**（`I128::to_le_bytes`）。
/// 接受 32 位 hex / 36 字符 GUID / 16 字节小端 base64；空或非法返回空 Vec
/// （对应 SQLite 空 BLOB，保住 `length(machine_guid)=16` 索引语义）。
pub fn guid_text_to_blob(text: &str) -> Vec<u8> {
    let t = text.trim();
    if t.is_empty() {
        return Vec::new();
    }
    let x = crate::I128::from_base64(t)
        .or_else(|| crate::I128::from_hex_strict(t))
        .unwrap_or(crate::I128::ZERO);
    if x.is_zero() {
        Vec::new()
    } else {
        x.to_le_bytes().to_vec()
    }
}

/// 数据库单元格（小端 BLOB(16) 或旧 TEXT）→ 标准小写连字符 GUID 文本。
/// 空 BLOB / 全零 → 空串；旧库 TEXT 原样小写透传（后续仍经 normalize_guid 兜底）。
pub fn guid_hex_from_value(v: &crate::rusqlite::types::Value) -> String {
    use crate::rusqlite::types::Value;
    match v {
        Value::Blob(b) if b.len() == 16 => {
            let mut arr = [0u8; 16];
            arr.copy_from_slice(b);
            let x = crate::I128::from_le_bytes(arr);
            if x.is_zero() { String::new() } else { x.to_guid() }
        }
        Value::Text(s) => s.trim().to_lowercase(),
        _ => String::new(),
    }
}

/// 从领域 Id 的 48 位时间戳还原 `YYYY-MM-DD HH:MM:SS`（与 [`now`] 同格式）。
/// 用于已去掉 `created_at` 列的表（如 `groups`），协议层继续输出时间。
pub fn datetime_of_id(raw: i64) -> String {
    use const_time::{DefaultDateTime as SystemDateTime, Duration};
    let id = crate::DefaultId::from_raw(raw);
    let dt = SystemDateTime::from_duration(Duration::from_millis(id.time_bits()));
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
/// 消息行映射：列序固定为
/// `id, conv_id, sender_id, sender_name, content, created_at, state`。
/// 调用方的 SELECT 必须按此顺序取七列（state 可 `COALESCE(x.state,0)` 兜底老库）。
pub fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: to_wire(r.get::<_, i64>(0)?),
        conv_id: to_wire(r.get::<_, i64>(1)?),
        sender_id: to_wire(r.get::<_, i64>(2)?),
        sender_name: r.get(3)?,
        content: r.get(4)?,
        created_at: r.get(5)?,
        state: r.get::<_, i64>(6)?,
        notice: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datetime_text_from_internal_i64() {
        use const_time::DefaultDateTime as SystemDateTime;
        let raw = SystemDateTime::from_ymd(2026, 11, 30)
            .h(0)
            .min(43)
            .s(10)
            .as_duration()
            .as_millis();
        assert_eq!(datetime_text(raw), "2026-11-30 00:43:10");
        assert_eq!(datetime_text(0), "");
    }

    #[test]
    fn unix_ms_roundtrips_through_const_time() {
        // 本机真实安装时间：注册表 InstallDate=1795761003（Unix 秒）。
        let ms = 1_795_761_003_i64 * 1000;
        let internal = datetime_i64_from_unix_ms(ms);
        assert_eq!(internal, 843_921_003_000);
        assert_eq!(datetime_text(internal), "2026-11-27 14:30:03");
        // 规范文本再经旧解析函数无损还原（下游无需改动的关键）。
        assert_eq!(datetime_i64_from_text(&datetime_text(internal)), internal);
        assert_eq!(datetime_i64_from_unix_ms(0), 0);
        assert_eq!(datetime_i64_from_unix_ms(-1), 0);
    }

    #[test]
    fn datetime_iso_uses_const_time_iso_string() {
        use const_time::DefaultDateTime as SystemDateTime;
        let raw = SystemDateTime::from_ymd(2026, 11, 30)
            .h(0).min(43).s(10).as_duration().as_millis();
        // const-time 现成函数：带毫秒与时区后缀；0 仍显示空。
        assert_eq!(datetime_iso(raw), "2026-11-30T00:43:10.000+08:00");
        assert_eq!(datetime_iso(0), "");
    }

    #[test]
    fn compact_stamp_formats_beijing_filename_time() {
        let dt = const_time::DefaultDateTime::from_ymd(2026, 11, 29)
            .h(18).min(56).s(19);
        assert_eq!(compact_stamp(dt), "20261129-185619");
    }

    #[test]
    fn datetime_i64_parses_legacy_wmi_and_iso_text() {
        let expected = datetime_i64_from_text("2026-01-01 12:00:00");
        assert!(expected > 0);
        assert_eq!(datetime_i64_from_text("20260101120000.000000+480"), expected);
        // ISO 8601（const-time to_iso_string 输出）往返取前 14 位数字到秒。
        assert_eq!(datetime_i64_from_text("2026-01-01T12:00:00.000+08:00"), expected);
        assert_eq!(datetime_i64_from_text(""), 0);
    }

    #[test]
    fn datetime_i64_from_sql_value_handles_integer_and_text() {
        use crate::rusqlite::types::Value;
        let raw = datetime_i64_from_text("2026-01-01 12:00:00");
        assert_eq!(datetime_i64_from_value(&Value::Integer(raw)), raw);
        assert_eq!(datetime_i64_from_value(&Value::Text("2026-01-01 12:00:00".into())), raw);
        assert_eq!(datetime_i64_from_value(&Value::Null), 0);
    }

    #[test]
    fn cpu_hex_i64_roundtrip() {
        let hex = "BFEBFBFF000306C3";
        let v = cpu_hex_to_i64(hex);
        // 该值超过 i64::MAX，存进去是负数，但位模式无损。
        assert!(v < 0, "高位为 1 时应为负数位模式");
        assert_eq!(cpu_i64_to_hex(v), hex);
        // 小写输入也能还原成大写。
        assert_eq!(cpu_i64_to_hex(cpu_hex_to_i64("bfebfbff000306c3")), hex);
    }

    #[test]
    fn cpu_hex_handles_empty_invalid_and_legacy_text() {
        use crate::rusqlite::types::Value;
        assert_eq!(cpu_hex_to_i64(""), 0);
        assert_eq!(cpu_hex_to_i64("  "), 0);
        assert_eq!(cpu_hex_to_i64("not-hex"), 0);
        assert_eq!(cpu_hex_to_i64("1234567890ABCDEF0"), 0); // 17 位超长
        assert_eq!(cpu_i64_to_hex(0), "");
        // 旧库 TEXT 原样透传；Integer 走位模式还原。
        assert_eq!(cpu_hex_from_value(&Value::Text("BFEBFBFF000306C3".into())), "BFEBFBFF000306C3");
        let v = cpu_hex_to_i64("BFEBFBFF000306C3");
        assert_eq!(cpu_hex_from_value(&Value::Integer(v)), "BFEBFBFF000306C3");
        assert_eq!(cpu_hex_from_value(&Value::Null), "");
    }

    #[test]
    fn mac_text_i64_roundtrip() {
        assert_eq!(mac_text_to_i64("AA-BB-CC-DD-EE-FF"), 0xAABBCCDDEEFFi64);
        assert_eq!(mac_text_to_i64("aa:bb:cc:dd:ee:ff"), 0xAABBCCDDEEFFi64);
        assert_eq!(mac_text_to_i64("AABBCCDDEEFF"), 0xAABBCCDDEEFFi64);
        assert_eq!(mac_i64_to_text(0xAABBCCDDEEFFi64), "AA-BB-CC-DD-EE-FF");
        assert_eq!(mac_i64_to_text(0), "");
        // 全 1 的 48 位 MAC 仍在正数区。
        assert_eq!(mac_i64_to_text(mac_text_to_i64("FF-FF-FF-FF-FF-FF")), "FF-FF-FF-FF-FF-FF");
        assert_eq!(mac_text_to_i64(""), 0);
        assert_eq!(mac_text_to_i64("AA-BB-CC"), 0);
        assert_eq!(mac_text_to_i64("GG-HH-II-JJ-KK-LL"), 0);
    }

    #[test]
    fn mac_hex_from_value_compat() {
        use crate::rusqlite::types::Value;
        assert_eq!(mac_hex_from_value(&Value::Integer(0xAABBCCDDEEFF)), "AA-BB-CC-DD-EE-FF");
        assert_eq!(mac_hex_from_value(&Value::Text("AA-BB-CC-DD-EE-FF".into())), "AA-BB-CC-DD-EE-FF");
        assert_eq!(mac_hex_from_value(&Value::Null), "");
    }

    #[test]
    fn guid_blob_roundtrip() {
        let text = "0ea3ea04-b02a-4155-a749-0e34802eca66";
        let blob = guid_text_to_blob(text);
        assert_eq!(blob.len(), 16);
        assert_eq!(blob, crate::I128::from_hex(text).to_le_bytes().to_vec());
        assert_eq!(
            guid_hex_from_value(&crate::rusqlite::types::Value::Blob(blob.clone())),
            text
        );
        // I128 线上 base64 与 BLOB(16) 同一字节序
        let wire = crate::I128::from_hex(text).to_wire();
        assert_eq!(guid_text_to_blob(&wire), blob);
        // 大写输入也还原成小写标准形态。
        let upper = "0EA3EA04-B02A-4155-A749-0E34802ECA66";
        assert_eq!(
            guid_hex_from_value(&crate::rusqlite::types::Value::Blob(guid_text_to_blob(upper))),
            text
        );
    }

    #[test]
    fn guid_blob_handles_empty_invalid_legacy_text() {
        use crate::rusqlite::types::Value;
        // 空 / 非 32 hex → 空 BLOB，读回空串。
        for s in ["", "  ", "abc", "not-a-guid"] {
            let b = guid_text_to_blob(s);
            assert!(b.is_empty(), "s={s}");
            assert_eq!(guid_hex_from_value(&Value::Blob(b)), "");
        }
        // 空 blob / 非 16 长度 blob / Null → 空串。
        assert_eq!(guid_hex_from_value(&Value::Blob(vec![])), "");
        assert_eq!(guid_hex_from_value(&Value::Blob(vec![0; 15])), "");
        assert_eq!(guid_hex_from_value(&Value::Null), "");
        // 旧库 TEXT 原样小写透传。
        assert_eq!(
            guid_hex_from_value(&Value::Text("0EA3EA04-B02A-4155-A749-0E34802ECA66".into())),
            "0ea3ea04-b02a-4155-a749-0e34802eca66"
        );
    }
}
