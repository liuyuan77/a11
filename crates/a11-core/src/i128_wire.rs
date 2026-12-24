//! 无领域语义的 128 位整数锚点 `I128`（当前用于 MachineGuid / System UUID）。
//!
//! # 与领域 `Id`、与 `I64` 的关系：同口径编码、严格类型隔离
//!
//! - 线上编码参照 `Id` / `I64`：统一 **base64（16 字节小端）**；反序列化兼容
//!   base64 串、十进制串（含负数）、32 位十六进制串与旧版 36 字符 GUID 文本。
//!   `I128(0)` 表示「未采集 / 缺席」，线上序列化为空串 `""`（沿用历史空 machine_guid
//!   语义：盘古通道、匿名通道、缺失回落 Terminal:0 均靠空值判定）。
//! - 数据库用 **16 字节小端 BLOB**（`to_le_bytes` / `from_le_bytes`），与线上
//!   base64 的字节序完全一致；旧库按 GUID 文本顺序（大端）存储的 BLOB 由
//!   `db::ensure_guid_le_format` 在开库时一次性原子转换，设备身份不变。
//! - `I128` **不是 `Id` 也不是 `I64`**：不实现 `From/Into<Id>` 或 `From/Into<I64>`、
//!   不占 `IdKind`、不带 kind/时间分区、不参与任何领域语义。128 位硬件 GUID 的
//!   任意 64 位片段都可能落在合法 `IdKind` 区间，必须在类型层隔离。
//! - 命名 `I128` 与 Rust 原生 `i128` 大小写不同、互不冲突；`as_i128()` 仅用于
//!   内部数值运算，不得用于构造 `Id`。

use base64::Engine;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 128 位整数锚点：语义为原始位模式，底层以 i128 承载（SQLite BLOB(16) 小端）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct I128(i128);

impl I128 {
    /// 缺席 / 未采集到的哨兵值（线上空串、库内空 BLOB）。
    pub const ZERO: Self = Self(0);

    pub const fn from_i128(v: i128) -> Self {
        Self(v)
    }

    pub const fn as_i128(self) -> i128 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// 十六进制串 → 位模式（采集源）。接受带 `-` 的 GUID 文本与 `0x` 前缀；
    /// 空 / 非 32 位十六进制 / 非法一律 `I128(0)`。
    pub fn from_hex(hex: &str) -> Self {
        Self::from_hex_strict(hex).unwrap_or(Self(0))
    }

    /// 严格版本：32 位十六进制（忽略空格、连字符与 `0x` 前缀）→ `Option<I128>`。
    pub fn from_hex_strict(hex: &str) -> Option<Self> {
        let t = hex.trim();
        let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
        let digits: String = t.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
        if digits.len() != 32 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u128::from_str_radix(&digits, 16).ok().map(|v| Self(v as i128))
    }

    /// 位模式 → 32 位大写十六进制串（与 GUID 文本一一对应，去掉连字符）。
    pub fn to_hex(self) -> String {
        format!("{:032X}", self.0 as u128)
    }

    /// 位模式 → 标准小写连字符 GUID 文本 `8-4-4-4-12`（展示 / 审计口径）。
    pub fn to_guid(self) -> String {
        let h = self.to_hex().to_lowercase();
        format!(
            "{}-{}-{}-{}-{}",
            &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]
        )
    }

    /// 16 字节小端 → `I128`（数据库 BLOB 口径，与线上 base64 同一字节序）。
    pub const fn from_le_bytes(bytes: [u8; 16]) -> Self {
        Self(i128::from_le_bytes(bytes))
    }

    /// `I128` → 16 字节小端（数据库 BLOB 绑定口径）。
    pub const fn to_le_bytes(self) -> [u8; 16] {
        self.0.to_le_bytes()
    }

    /// 线上 base64（16 字节小端）。
    pub fn to_base64(self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.to_le_bytes())
    }

    /// 严格 base64（16 字节小端）→ `I128`；不收十进制串。
    pub fn from_base64(s: &str) -> Option<Self> {
        let arr: [u8; 16] = base64::engine::general_purpose::STANDARD
            .decode(s)
            .ok()?
            .try_into()
            .ok()?;
        Some(Self::from_le_bytes(arr))
    }

    /// 十进制串 ↔ `I128`（人工核对口径，与 `I64::to_decimal` 同形）。
    pub fn to_decimal(self) -> String {
        self.0.to_string()
    }

    pub fn from_decimal(s: &str) -> Option<Self> {
        s.trim().parse::<i128>().ok().map(Self)
    }

    /// 统一线上输出：缺席 `I128(0)` 为空串，其余为 16 字节小端 base64 不透明串。
    pub fn to_wire(self) -> String {
        if self.is_zero() {
            String::new()
        } else {
            self.to_base64()
        }
    }

    /// 多口径解析：空串 → `I128(0)`；十进制串（含负数）按十进制解；
    /// 其余按 base64（16 字节小端）或 32 位 hex / 36 字符 GUID 文本解。
    /// 兼容新旧客户端：base64 编码必带 `=` padding，与纯数字无歧义。
    pub fn from_wire(s: &str) -> Option<Self> {
        let t = s.trim();
        if t.is_empty() {
            return Some(Self(0));
        }
        if let Ok(v) = t.parse::<i128>() {
            return Some(Self(v));
        }
        if let Some(x) = Self::from_base64(t) {
            return Some(x);
        }
        Self::from_hex_strict(t)
    }

    /// SQLite 单元格 → `I128`：空 BLOB / 16 字节小端 BLOB、Text 兼容多口径、
    /// Integer 兼容历史数值。
    pub fn from_sql(v: &crate::rusqlite::types::Value) -> Option<Self> {
        use crate::rusqlite::types::Value as Sql;
        match v {
            Sql::Blob(b) if b.is_empty() => Some(Self(0)),
            Sql::Blob(b) if b.len() == 16 => {
                let mut arr = [0u8; 16];
                arr.copy_from_slice(b);
                Some(Self::from_le_bytes(arr))
            }
            Sql::Text(s) => Self::from_wire(s),
            Sql::Integer(n) => Some(Self(*n as i128)),
            _ => None,
        }
    }

    /// 绑定 SQLite BLOB(16) 小端；缺席 `I128(0)` 绑空 BLOB 以兼容
    /// `length(machine_guid)=16` 索引与 `x''` 默认值。
    pub fn to_sql(self) -> crate::rusqlite::types::Value {
        crate::rusqlite::types::Value::Blob(
            if self.is_zero() { Vec::new() } else { self.to_le_bytes().to_vec() },
        )
    }
}

impl Serialize for I128 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_wire())
    }
}

impl<'de> Deserialize<'de> for I128 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = I128;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("I128: base64(16 字节小端)、十进制串、32 位 hex、GUID 文本或整数")
            }
            fn visit_str<E: Error>(self, s: &str) -> Result<I128, E> {
                I128::from_wire(s).ok_or_else(|| E::custom("非法 I128 线上串"))
            }
            fn visit_i64<E: Error>(self, v: i64) -> Result<I128, E> {
                Ok(I128(v as i128))
            }
            fn visit_u64<E: Error>(self, v: u64) -> Result<I128, E> {
                Ok(I128(v as i128))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

impl std::fmt::Display for I128 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_wire())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rusqlite::types::Value as Sql;

    const GUID: &str = "c12d6597-9e65-4d93-a695-9361a0366044";
    const HEX: &str = "C12D65979E654D93A6959361A0366044";

    #[test]
    fn base64_decimal_hex_le_bytes_roundtrip() {
        let x = I128::from_hex(GUID);
        assert_eq!(x.to_hex(), HEX);
        assert_eq!(x.to_guid(), GUID);
        assert_eq!(I128::from_hex(&HEX), x);
        assert_eq!(I128::from_hex(&format!("0x{}", HEX.to_lowercase())), x);
        assert_eq!(I128::from_hex_strict("not-a-guid"), None);
        assert_eq!(I128::from_hex("").as_i128(), 0);

        let bytes = x.to_le_bytes();
        assert_eq!(I128::from_le_bytes(bytes), x);
        assert_eq!(x.to_base64(), base64::engine::general_purpose::STANDARD.encode(bytes));
        assert_eq!(I128::from_base64(&x.to_base64()), Some(x));
        assert_eq!(I128::from_wire(&x.to_wire()), Some(x));
        assert_eq!(I128::from_decimal(&x.to_decimal()), Some(x));
        // 四种口径互换
        assert_eq!(I128::from_wire(&x.to_decimal()), Some(x));
        assert_eq!(I128::from_wire(&x.to_base64()), Some(x));
        assert_eq!(I128::from_wire(GUID), Some(x));
        assert_eq!(I128::from_wire(&HEX), Some(x));
        assert_eq!(I128::from_wire("").unwrap().as_i128(), 0);
        assert_eq!(I128(0).to_wire(), "");
    }

    #[test]
    fn negative_high_bit_roundtrip() {
        let x = I128::from_hex_strict("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF").unwrap();
        assert!(x.as_i128() < 0);
        assert_eq!(I128::from_wire(&x.to_decimal()), Some(x));
        assert_eq!(I128::from_wire(&x.to_base64()), Some(x));
        assert_eq!(x.to_hex(), "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF");
    }

    #[test]
    fn serde_wire_forms() {
        let x = I128::from_hex(GUID);
        let j = serde_json::to_string(&x).unwrap();
        assert_eq!(j, format!("\"{}\"", x.to_base64()), "serde 输出统一 base64");
        assert_eq!(serde_json::from_str::<I128>(&j).unwrap(), x);
        assert_eq!(serde_json::from_str::<I128>(&format!("\"{}\"", x.to_decimal())).unwrap(), x);
        assert_eq!(serde_json::from_str::<I128>(&format!("\"{}\"", GUID)).unwrap(), x);
        assert_eq!(serde_json::from_str::<I128>("\"\"").unwrap(), I128(0));
        assert_eq!(serde_json::to_string(&I128(0)).unwrap(), "\"\"");
        assert!(serde_json::from_str::<I128>("\"not-a-wire\"").is_err());
    }

    #[test]
    fn sql_value_compat_and_reject() {
        let x = I128::from_hex(GUID);
        assert_eq!(I128::from_sql(&x.to_sql()), Some(x));
        assert_eq!(x.to_sql(), Sql::Blob(x.to_le_bytes().to_vec()));
        assert_eq!(I128::from_sql(&Sql::Blob(vec![])), Some(I128(0)));
        assert_eq!(I128::from_sql(&Sql::Text(x.to_wire())), Some(x));
        assert_eq!(I128::from_sql(&Sql::Text(x.to_decimal())), Some(x));
        assert_eq!(I128::from_sql(&Sql::Text(GUID.to_string())), Some(x));
        assert_eq!(I128::from_sql(&Sql::Null), None);
    }
}
