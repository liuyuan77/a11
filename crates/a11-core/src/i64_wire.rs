//! 无领域语义的 64 位整数锚点 `I64`（用于 CPU ProcessorId / MAC 48 位压缩值）。
//!
//! # 与领域 `Id` 的关系：同口径编码、严格类型隔离
//!
//! - 线上编码完全参照 `Id`：统一 **base64（8 字节小端）**，复用
//!   `a11_id::{wire_encode, wire_decode}`；反序列化兼容 base64 串、
//!   十进制串与裸 i64 数字三口径。
//! - 但 `I64` **不是 `Id`**：不实现 `From/Into<Id>`、不占 `IdKind`、
//!   不带 kind/时间分区、不参与 `Id::is_user()` 等任何领域语义。
//!   CPU ProcessorId 是 64 位全位有义的硬件位模式，高 14 位可能恰好
//!   落在合法 `IdKind` 区间，一旦与 `Id` 混用会静默解出伪实体，
//!   因此必须在类型层隔离，不能靠 kind 校验兜底。
//! - 命名 `I64` 与 Rust 原生 `i64` 大小写不同、互不冲突；`as_i64()`
//!   仅供 SQLite INTEGER 绑定与内部运算，不得用于构造 `Id`。

use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 64 位整数锚点：语义为原始位模式，底层以 i64 承载（SQLite INTEGER）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct I64(i64);

impl I64 {
    pub const fn from_i64(v: i64) -> Self {
        Self(v)
    }

    pub const fn as_i64(self) -> i64 {
        self.0
    }

    /// 十六进制串 → 位模式（采集源）。空 / 超 16 位 / 非法一律 `I64(0)`。
    pub fn from_hex(hex: &str) -> Self {
        Self::from_hex_strict(hex).unwrap_or(Self(0))
    }

    /// 严格版本：16 位十六进制（可选 `0x` 前缀）→ `Option<I64>`。
    pub fn from_hex_strict(hex: &str) -> Option<Self> {
        let h = hex.trim();
        let h = h.strip_prefix("0x").or_else(|| h.strip_prefix("0X")).unwrap_or(h);
        if h.is_empty() || h.len() > 16 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u64::from_str_radix(h, 16).ok().map(|v| Self(v as i64))
    }

    /// 位模式 → 16 位大写十六进制串（兼容小写输入）。
    pub fn to_hex(self) -> String {
        format!("{:016X}", self.0 as u64)
    }

    /// 8 字节小端 → `I64`（与线上 base64 同一字节序，与 `I128::from_le_bytes` 对称）。
    pub const fn from_le_bytes(bytes: [u8; 8]) -> Self {
        Self(i64::from_le_bytes(bytes))
    }

    /// `I64` → 8 字节小端（与 `I128::to_le_bytes` 对称）。
    pub const fn to_le_bytes(self) -> [u8; 8] {
        self.0.to_le_bytes()
    }

    /// 线上 base64（8 字节小端，与 `Id` 共用 `wire_encode`）。
    pub fn to_base64(self) -> String {
        a11_id::wire_encode(self.0)
    }

    /// 严格 base64（8 字节小端）→ `I64`；不收十进制串。
    pub fn from_base64(s: &str) -> Option<Self> {
        let arr: [u8; 8] = base64::engine::general_purpose::STANDARD
            .decode(s)
            .ok()?
            .try_into()
            .ok()?;
        Some(Self(i64::from_le_bytes(arr)))
    }

    /// 十进制串 ↔ `I64`（人工核对口径，与 `Id::id_string`/`parse_id` 同形）。
    pub fn to_decimal(self) -> String {
        self.0.to_string()
    }

    pub fn from_decimal(s: &str) -> Option<Self> {
        s.parse::<i64>().ok().map(Self)
    }

    /// 统一线上输出：base64 不透明串（对齐「Web 世界所有 i64 一律 base64」）。
    pub fn to_wire(self) -> String {
        self.to_base64()
    }

    /// 四口径解析：十进制串（含负数，CPU 位模式常为负）按十进制解，
    /// 其余按 8 字节小端 base64 或 16 位十六进制串解。
    /// base64 编码必带 `=` padding，与纯数字无歧义。
    pub fn from_wire(s: &str) -> Option<Self> {
        let t = s.trim();
        if let Ok(v) = t.parse::<i64>() {
            return Some(Self(v));
        }
        if let Some(x) = Self::from_base64(t) {
            return Some(x);
        }
        Self::from_hex_strict(t)
    }

    /// SQLite 单元格 → `I64`：Integer 直取；Text 兼容 base64、十进制与历史 hex。
    pub fn from_sql(v: &crate::rusqlite::types::Value) -> Option<Self> {
        use crate::rusqlite::types::Value as Sql;
        match v {
            Sql::Integer(n) => Some(Self(*n)),
            Sql::Text(s) => {
                if let Some(x) = Self::from_wire(s) {
                    return Some(x);
                }
                // 兼容迁移前按 TEXT 存储的 16 位 ProcessorId hex。
                if s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Some(Self::from_hex(s));
                }
                None
            }
            _ => None,
        }
    }

    /// 绑定 SQLite INTEGER。禁止把结果传给 `Id::from_raw`。
    pub fn to_sql(self) -> crate::rusqlite::types::Value {
        crate::rusqlite::types::Value::Integer(self.0)
    }
}

impl Serialize for I64 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_wire())
    }
}

impl<'de> Deserialize<'de> for I64 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = I64;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("I64: base64(8 字节小端)、十进制串或 i64 整数")
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<I64, E> {
                I64::from_wire(s).ok_or_else(|| E::custom("非法 I64 线上串"))
            }
            fn visit_i64<E: Error>(self, v: i64) -> Result<I64, E> {
                Ok(I64(v))
            }
            fn visit_u64<E: Error>(self, v: u64) -> Result<I64, E> {
                Ok(I64(v as i64))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl std::fmt::Display for I64 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_wire())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rusqlite::types::Value as Sql;

    const CPU: &str = "BFEBFBFF000306C3";

    #[test]
    fn base64_decimal_hex_roundtrip() {
        let x = I64::from_hex(CPU);
        assert_eq!(x.as_i64(), -4617319920302881085);
        assert_eq!(x.to_hex(), CPU);
        assert_eq!(I64::from_base64(&x.to_base64()), Some(x));
        assert_eq!(I64::from_wire(&x.to_wire()), Some(x));
        assert_eq!(I64::from_decimal(&x.to_decimal()), Some(x));
        // base64 与十进制互换（参考 Id）
        assert_eq!(I64::from_wire(&x.to_decimal()), Some(x));
        assert_eq!(I64::from_wire(&x.to_base64()), Some(x));
        // 小写 hex、十六进制互换与 8 字节小端互换
        assert_eq!(I64::from_hex("bfebfbff000306c3"), x);
        assert_eq!(I64::from_hex_strict(&format!("0x{}", CPU.to_lowercase())), Some(x));
        assert_eq!(I64::from_wire(CPU), Some(x));
        assert_eq!(I64::from_wire(&CPU.to_lowercase()), Some(x));
        assert_eq!(I64::from_le_bytes(x.to_le_bytes()), x);
        assert_eq!(I64::from_base64(&x.to_base64()), Some(I64::from_le_bytes(x.to_le_bytes())));
        // 零与非法 hex
        assert_eq!(I64::from_hex("").as_i64(), 0);
        assert_eq!(I64::from_hex_strict(""), None);
        assert_eq!(I64::from_hex("1234567890ABCDEF0").as_i64(), 0);
    }

    #[test]
    fn serde_three_wire_forms() {
        let x = I64::from_hex(CPU);
        let j = serde_json::to_string(&x).unwrap();
        assert_eq!(j, format!("\"{}\"", x.to_base64()), "serde 输出统一 base64");
        assert_eq!(serde_json::from_str::<I64>(&j).unwrap(), x);
        assert_eq!(serde_json::from_str::<I64>(&format!("\"{}\"", x.to_decimal())).unwrap(), x);
        assert_eq!(serde_json::from_str::<I64>(&x.to_decimal()).unwrap(), x);
        assert!(serde_json::from_str::<I64>("\"not-a-wire\"").is_err());
    }

    #[test]
    fn sql_value_compat_and_reject() {
        let x = I64::from_hex(CPU);
        assert_eq!(I64::from_sql(&x.to_sql()), Some(x));
        assert_eq!(I64::from_sql(&Sql::Text(x.to_wire())), Some(x));
        assert_eq!(I64::from_sql(&Sql::Text(x.to_decimal())), Some(x));
        assert_eq!(I64::from_sql(&Sql::Text(CPU.to_string())), Some(x));
        assert_eq!(I64::from_sql(&Sql::Null), None);
    }
}
