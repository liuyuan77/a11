//! 完整 ID（纯 i64 包装，带时区泛型）
//!
//! ```text
//! bit 63      : 0（符号位）
//! bit 62      : 0（时间压缩标记，暂不实现）
//! bit 61 ~ 48 : kind（14 位）
//! bit 47 ~ 0  : time（48 位毫秒）
//! ```
//!
//! # 时区泛型
//!
//! `Id<OFFSET_MS>` 与 `TimeId<OFFSET_MS>` 时区一致。
//!
//! `Id` 本身是纯 i64 包装，时区只在 `time()` 返回的 `TimeId` 类型上体现。
//! 线上序列化统一为 base64（8 字节小端）字符串，Web 世界不暴露裸 i64，
//! 绕开 JS `Number` 的 2^53 精度问题；不同时区的 `Id` 二进制层面一致，
//! 反序列化时用具体类型区分。
//!
//! # 反序列化现场切换
//!
//! [`Deserialize`] 同时接受两种字符串口径：base64（Web 默认）与纯十进制
//! （工号 / 身份标识录入），另兼容历史上以 JSON 数字直出的裸 i64。

use base64::Engine;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

use super::{IdKind, TimeId};

// ============================================================
// 线上 id 编解码（i64 <-> base64，全站唯一口径）
// ============================================================

/// 线上 id 使用的 base64 引擎（标准字母表，带 padding）。
pub fn wire_engine() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// i64 → 线上 base64 串（8 字节小端）。所有 `Id` 序列化共用的唯一口径。
pub fn wire_encode(raw: i64) -> String {
    wire_engine().encode(raw.to_le_bytes())
}

/// 线上串 → i64：纯十进制串按十进制解（工号现场切换 / 历史库哨兵 `"0"`），
/// 其余按 base64（8 字节小端）解。两者都失败返回 None。
pub fn wire_decode(s: &str) -> Option<i64> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        return s.parse::<i64>().ok();
    }
    let arr: [u8; 8] = wire_engine().decode(s).ok()?.try_into().ok()?;
    Some(i64::from_le_bytes(arr))
}

// ============================================================
// 常量
// ============================================================

/// 符号位
pub const SIGN_BIT: u32 = 63;
/// 时间压缩标记位（暂不使用）
pub const COMPRESS_BIT: u32 = 62;

/// kind 位宽（14 位）
pub const KIND_BITS: u32 = 14;
/// kind 位移
pub const KIND_SHIFT: u32 = 48;
/// kind 掩码
pub const KIND_MASK: u16 = (1 << KIND_BITS) - 1;

/// time 位宽（48 位）
pub const TIME_BITS: u32 = 48;
/// time 掩码
pub const TIME_MASK: i64 = (1i64 << TIME_BITS) - 1;

/// 部门树根节点 id（kind=Department=0x0004，time=0）。
///
/// 位布局：`0x0004 << 48`，即十进制 `1125899906842624`；
/// 高位必须是 Department kind，不能再直接用裸 `0`（裸 0 的 kind 是 User/PANGU）。
pub const DEPARTMENT_ROOT_ID: i64 = (IdKind::Department as i64) << KIND_SHIFT;

/// 是否为部门根节点。
///
/// 兼容早期用裸 `0` 表示根的历史库；新写入一律用 [`DEPARTMENT_ROOT_ID`]。
pub const fn is_department_root(raw: i64) -> bool {
    raw == DEPARTMENT_ROOT_ID || raw == 0
}

// ============================================================
// Id
// ============================================================

/// 完整 ID（纯 i64 包装，带时区泛型）
///
/// 线上形状为 base64 字符串（8 字节小端）；反序列化兼容十进制串与裸数字。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Id<const OFFSET_MS: i64> {
    raw: i64,
}

/// 线上序列化：i64 → base64 字符串，Web 世界不暴露裸 i64。
impl<const OFFSET_MS: i64> Serialize for Id<OFFSET_MS> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&wire_encode(self.raw))
    }
}

/// 线上反序列化：base64 串 / 十进制串现场切换，另兼容历史裸 i64 数字。
impl<'de, const OFFSET_MS: i64> Deserialize<'de> for Id<OFFSET_MS> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // visitor 只负责把三种输入归一成裸 i64，时区泛型在外层由具体 Id 类型承载。
        struct RawIdVisitor;

        impl<'de> Visitor<'de> for RawIdVisitor {
            type Value = i64;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("base64 字符串、十进制字符串或 i64 数字形式的 Id")
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<i64, E> {
                wire_decode(s).ok_or_else(|| E::custom(format!("非法 Id 字符串: {s}")))
            }

            fn visit_i64<E: de::Error>(self, v: i64) -> Result<i64, E> {
                Ok(v)
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<i64, E> {
                i64::try_from(v).map_err(|_| E::custom("Id 超出 i64 范围"))
            }
        }

        let raw = deserializer.deserialize_any(RawIdVisitor)?;
        Ok(Id::from_raw(raw))
    }
}

/// 北京时间 ID
// 权威定义在 `crate::system`，这里重导出保持旧路径可用。
pub use crate::system::SystemId;

impl<const OFFSET_MS: i64> Id<OFFSET_MS> {
    /// PANGU（raw = 0，kind = User，time = 0）
    pub const PANGU: Self = Self::from_raw(0);

    /// 从原始 i64 构造（不校验）
    pub const fn from_raw(raw: i64) -> Self {
        Self { raw }
    }

    /// 取原始 i64
    pub const fn as_i64(self) -> i64 {
        self.raw
    }

    // ============================================================
    // 校验
    // ============================================================

    /// 符号位合法（恒 0）
    pub const fn sign_ok(self) -> bool {
        ((self.raw >> SIGN_BIT) & 1) == 0
    }

    /// 压缩标记合法（恒 0）
    pub const fn compress_ok(self) -> bool {
        ((self.raw >> COMPRESS_BIT) & 1) == 0
    }

    /// 整体合法
    pub const fn is_valid(self) -> bool {
        self.sign_ok() && self.compress_ok()
    }

    // ============================================================
    // 分解
    // ============================================================

    /// 提取 kind 位（14 位原始值）
    pub const fn kind_bits(self) -> u16 {
        ((self.raw >> KIND_SHIFT) as u16) & KIND_MASK
    }

    /// 提取 time 位（48 位原始值）
    pub const fn time_bits(self) -> i64 {
        self.raw & TIME_MASK
    }

    /// 提取 kind（枚举）
    pub fn kind(self) -> Option<IdKind> {
        IdKind::from_u16(self.kind_bits())
    }

    /// 提取 time（纯时间，带时区）
    pub const fn time(self) -> TimeId<OFFSET_MS> {
        TimeId::<OFFSET_MS>::new(self.raw & TIME_MASK)
    }

    /// 分解为 `(IdKind, TimeId<OFFSET_MS>)`
    pub fn decompose(self) -> Option<(IdKind, TimeId<OFFSET_MS>)> {
        if !self.is_valid() {
            return None;
        }
        Some((self.kind()?, self.time()))
    }

    // ============================================================
    // 粗分类判断
    // ============================================================

    /// 是否 PANGU（kind = User 且 time = 0）
    pub fn is_pangu(self) -> bool {
        self.kind_bits() == IdKind::User.to_u16() && self.time_bits() == 0
    }

    /// 是否普通用户（kind = User 且 time > 0）
    pub fn is_user(self) -> bool {
        self.kind_bits() == IdKind::User.to_u16() && self.time_bits() > 0
    }

    /// 是否 User 类（PANGU 或普通用户）
    pub fn is_user_kind(self) -> bool {
        self.kind_bits() == IdKind::User.to_u16()
    }

    /// 是否终端
    pub fn is_terminal(self) -> bool {
        self.kind_bits() == IdKind::Terminal.to_u16()
    }

    /// 是否资源实例
    pub fn is_resource(self) -> bool {
        self.kind_bits() == IdKind::Resource.to_u16()
    }

    /// 是否资源类型定义
    pub fn is_resource_kind(self) -> bool {
        self.kind_bits() == IdKind::ResourceKind.to_u16()
    }

    /// 是否组
    pub fn is_group(self) -> bool {
        self.kind_bits() == IdKind::Group.to_u16()
    }

    /// 是否运行日志（Log / LogBoot / LogAudit 三类）
    pub fn is_log_kind(self) -> bool {
        self.kind().map(|k| k.is_log()).unwrap_or(false)
    }
}

impl<const OFFSET_MS: i64> std::fmt::Display for Id<OFFSET_MS> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.kind_bits(), self.time().as_i64())
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    const U: i64 = crate::system::SYSTEM_TZ_OFFSET_MS;

    type TestId = Id<U>;

    fn user(t: i64) -> TestId {
        TimeId::<U>::new(t).to_id(IdKind::User)
    }
    fn terminal(t: i64) -> TestId {
        TimeId::<U>::new(t).to_id(IdKind::Terminal)
    }
    fn resource(t: i64) -> TestId {
        TimeId::<U>::new(t).to_id(IdKind::Resource)
    }
    fn resource_kind(t: i64) -> TestId {
        TimeId::<U>::new(t).to_id(IdKind::ResourceKind)
    }
    fn group(t: i64) -> TestId {
        TimeId::<U>::new(t).to_id(IdKind::Group)
    }

    // ---------- 原测试保留 ----------

    #[test]
    fn test_roundtrip_raw() {
        let raw = 0x0100_0000_0000_1234i64;
        let id = TestId::from_raw(raw);
        assert_eq!(id.as_i64(), raw);
    }

    #[test]
    fn test_extract() {
        let raw = (0x0100i64 << 48) | 0x1234;
        let id = TestId::from_raw(raw);
        assert_eq!(id.kind_bits(), 0x0100);
        assert_eq!(id.time().as_i64(), 0x1234);
    }

    #[test]
    fn test_sign_ok() {
        assert!(TestId::from_raw(0).sign_ok());
        assert!(!TestId::from_raw(-1).sign_ok());
    }

    #[test]
    fn test_compress_ok() {
        assert!(TestId::from_raw(0).compress_ok());
        assert!(!TestId::from_raw(1i64 << COMPRESS_BIT).compress_ok());
    }

    #[test]
    fn test_decompose() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        let (kind, time) = TestId::from_raw(raw).decompose().unwrap();
        assert_eq!(kind, IdKind::User);
        assert_eq!(time.as_i64(), 1000);
    }

    #[test]
    fn test_decompose_invalid() {
        assert!(TestId::from_raw(-1).decompose().is_none());
    }

    #[test]
    fn test_display() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        let id = TestId::from_raw(raw);
        assert_eq!(format!("{}", id), format!("{}:{}", IdKind::User as u16, 1000));
    }

    #[test]
    fn test_beijing_alias() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        let a: SystemId = SystemId::from_raw(raw);
        let b: Id<U> = Id::from_raw(raw);
        assert_eq!(a, b);
    }

    // ---------- 线上 serde：base64 出、三口径入 ----------

    #[test]
    fn test_serialize_is_base64() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        let id = TestId::from_raw(raw);
        let json = serde_json::to_string(&id).unwrap();
        // 线上形状 = base64 字符串（带引号），不再是裸 i64
        assert_eq!(json, format!("\"{}\"", wire_encode(raw)));
        assert_ne!(json, raw.to_string());
    }

    #[test]
    fn test_deserialize_three_forms() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        let id = TestId::from_raw(raw);

        // 1) base64 串（默认线上形状）
        let b64json = format!("\"{}\"", wire_encode(raw));
        assert_eq!(serde_json::from_str::<TestId>(&b64json).unwrap(), id);

        // 2) 十进制串（工号 / 身份标识现场切换）
        let decjson = format!("\"{raw}\"");
        assert_eq!(serde_json::from_str::<TestId>(&decjson).unwrap(), id);

        // 3) 裸数字（历史内部 JSON 兼容）
        let numjson = raw.to_string();
        assert_eq!(serde_json::from_str::<TestId>(&numjson).unwrap(), id);
    }

    #[test]
    fn test_serde_roundtrip_base64() {
        let id = user(1000);
        let json = serde_json::to_string(&id).unwrap();
        let back: TestId = serde_json::from_str(&json).unwrap();
        assert_eq!(back, id);
    }

    #[test]
    fn test_deserialize_rejects_garbage() {
        assert!(serde_json::from_str::<TestId>("\"!!!not-valid!!!\"").is_err());
        assert!(serde_json::from_str::<TestId>("\"\"").is_err());
    }

    #[test]
    fn test_wire_encode_decode_roundtrip() {
        for raw in [0i64, 1, 1000, (IdKind::User as i64) << 48 | 1234, i64::MAX >> 2] {
            let w = wire_encode(raw);
            assert_eq!(wire_decode(&w), Some(raw), "base64 往返: {raw}");
            let d = raw.to_string();
            assert_eq!(wire_decode(&d), Some(raw), "十进制往返: {raw}");
        }
    }

    // ---------- 新增：time_bits ----------

    #[test]
    fn test_time_bits() {
        let raw = ((IdKind::User as i64) << 48) | 1000;
        assert_eq!(TestId::from_raw(raw).time_bits(), 1000);
    }

    // ---------- 新增：is_* 判断 ----------

    #[test]
    fn test_pangu() {
        let p = TestId::PANGU;
        assert!(p.is_pangu());
        assert!(!p.is_user());
        assert!(p.is_user_kind());
        assert_eq!(p.as_i64(), 0);
        assert_eq!(p.kind_bits(), IdKind::User.to_u16());
        assert_eq!(p.time_bits(), 0);
    }

    #[test]
    fn test_user() {
        let u = user(1000);
        assert!(!u.is_pangu());
        assert!(u.is_user());
        assert!(u.is_user_kind());
        assert!(!u.is_terminal());
        assert!(!u.is_group());
    }

    #[test]
    fn test_terminal() {
        let t = terminal(2000);
        assert!(t.is_terminal());
        assert!(!t.is_user());
        assert!(!t.is_user_kind());
        assert!(!t.is_pangu());
        assert!(!t.is_resource());
    }

    #[test]
    fn test_resource() {
        let r = resource(3000);
        assert!(r.is_resource());
        assert!(!r.is_resource_kind());
        assert!(!r.is_terminal());
        assert!(!r.is_group());
    }

    #[test]
    fn test_resource_kind() {
        let rk = resource_kind(4000);
        assert!(rk.is_resource_kind());
        assert!(!rk.is_resource());
    }

    #[test]
    fn test_group() {
        let g = group(5000);
        assert!(g.is_group());
        assert!(!g.is_user());
        assert!(!g.is_terminal());
        assert!(!g.is_resource());
    }

    #[test]
    fn test_department_root_high_bits() {
        let root = TestId::from_raw(DEPARTMENT_ROOT_ID);
        assert_eq!(DEPARTMENT_ROOT_ID, 0x0004i64 << 48);
        assert_eq!(root.kind_bits(), IdKind::Department.to_u16());
        assert_eq!(root.time_bits(), 0);
        assert_eq!(root.kind(), Some(IdKind::Department));
        assert!(is_department_root(DEPARTMENT_ROOT_ID));
        assert!(is_department_root(0), "兼容历史库中的裸 0 根节点");
        assert!(!is_department_root(1));
    }

    #[test]
    fn test_is_methods_mutually_exclusive() {
        // 5 类 ID 的 is_* 判断互斥
        let ids = [
            (user(1000), "user"),
            (terminal(2000), "terminal"),
            (resource(3000), "resource"),
            (resource_kind(4000), "resource_kind"),
            (group(5000), "group"),
        ];
        for (id, name) in ids {
            let flags = [
                id.is_user() && name == "user",
                id.is_terminal() && name == "terminal",
                id.is_resource() && name == "resource",
                id.is_resource_kind() && name == "resource_kind",
                id.is_group() && name == "group",
            ];
            // 恰好一个为 true
            assert_eq!(
                flags.iter().filter(|&&b| b).count(),
                1,
                "id {} ({}): {:?}",
                id.as_i64(),
                name,
                flags
            );
        }
    }
}