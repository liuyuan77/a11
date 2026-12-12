//! id/time_id.rs
//!
//! 时间标识生成器（纯时间 + 时区泛型）
//!
//! - 内部 `last` 是"目前为止发出的最大时间值"
//! - `next_id(kind)` / `add1_id(kind)`：先更新 `last`，再输出 `Id<OFFSET_MS>`
//! - `to_id(kind)`：只读编码，不更新 `last`
//! - 泛型 `OFFSET_MS` 保留时区信息（编译期正确性）
//!
//! # 生成器语义
//!
//! ```text
//! let mut g: TimeId<U> = TimeId::new(1000);
//!
//! let id1 = g.add1_id(IdKind::User);   // last = 1001, id1 = User:1001
//! let id2 = g.add1_id(IdKind::User);   // last = 1002, id2 = User:1002
//!
//! // 只读编码（不推进状态）：
//! let id_same = g.to_id(IdKind::Resource);   // last = 1002, id_same = Resource:1002
//! ```

use serde::{Deserialize, Serialize};

use const_time::DateTime;

use super::id::{Id, KIND_SHIFT, TIME_MASK};
use super::IdKind;

// ============================================================
// 系统时区常量与别名
// ============================================================

// 常量与别名的**权威定义**在 `crate::system`（系统级单一入口）。
// 这里只重导出，保持 `crate::id::SYSTEM_TZ_OFFSET_MS` 的旧路径可用。
// 纯时间类型（DateTime 等）已直连 const-time，不再走中间层。
pub use crate::system::{SystemTimeId, SYSTEM_TZ_OFFSET_MS};

// ============================================================
// TimeId
// ============================================================

/// 时间标识生成器（纯时间 + 时区泛型）
///
/// 泛型参数 `OFFSET_MS` 是时区偏移（毫秒）。
/// `last` = 该时区下 2000-03-01 00:00 到现在的毫秒数（48 位）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord,
    Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct TimeId<const OFFSET_MS: i64> {
    /// 目前为止发出的最大时间值（48 位毫秒）
    ///
    /// 私有字段：语义约束（48 位上限、负数 = 删除标记、单调性）
    /// 只能通过 `new` / `from_id` / `add1_id` / `next_id` 维护。
    last: i64,
}

impl<const OFFSET_MS: i64> TimeId<OFFSET_MS> {
    /// 构造
    pub const fn new(last: i64) -> Self {
        Self { last }
    }

    /// 当前最大值
    pub const fn as_i64(&self) -> i64 {
        self.last
    }

    // ============================================================
    // 比较
    // ============================================================

    /// self 在 other 之前
    pub const fn is_before(&self, other: &Self) -> bool {
        self.last < other.last
    }

    /// self 在 other 之后
    pub const fn is_after(&self, other: &Self) -> bool {
        self.last > other.last
    }

    // ============================================================
    // 只读编码（不更新 last）
    // ============================================================

    /// 用当前 `last` 编码为 [`Id<OFFSET_MS>`]，**不更新 `last`**
    ///
    /// 用于"同一个时间值配不同 kind"的场景。
    pub const fn to_id(&self, kind: IdKind) -> Id<OFFSET_MS> {
        encode_id(self.last, kind)
    }

    // ============================================================
    // 生成（先更新 last，再输出 Id）
    // ============================================================

    /// 纯递增生成下一个 Id
    ///
    /// 内部先 `last += 1`，再编码为 `Id<OFFSET_MS>`。
    ///
    /// # Panics
    ///
    /// - `last < 0`
    /// - `last >= TIME_MASK`（48 位溢出）
    pub const fn add1_id(&mut self, kind: IdKind) -> Id<OFFSET_MS> {
        assert!(self.last >= 0, "add1_id: cannot add to negative TimeId");
        assert!(self.last < TIME_MASK, "add1_id: overflow (48-bit)");
        self.last += 1;
        encode_id(self.last, kind)
    }

    /// 读时钟生成下一个 Id
    ///
    /// 内部先 `last = max(now, last + 1)`，再编码为 `Id<OFFSET_MS>`。
    pub fn next_id(&mut self, kind: IdKind) -> Id<OFFSET_MS> {
        let now = DateTime::<OFFSET_MS>::now().as_duration().as_millis() & TIME_MASK;

        self.last = if now > self.last {
            now
        } else {
            (self.last + 1) & TIME_MASK
        };

        encode_id(self.last, kind)
    }

    // ============================================================
    // 从 Id 恢复状态
    // ============================================================

    /// 从 [`Id<OFFSET_MS>`] 恢复生成器状态（`last = Id.time_bits()`）
    ///
    /// 用于"从某个 Id 继续生成"。
    pub const fn from_id(id: Id<OFFSET_MS>) -> Self {
        Self { last: id.time_bits() }
    }

    // ============================================================
    // 删除标记（sync::RawChange 依赖）
    // ============================================================

    /// 是否为删除标记（负数）。
    pub const fn is_delete(&self) -> bool {
        self.last < 0
    }

    /// 绝对值（删除标记的绝对值是真实资源时间）。
    pub const fn abs(&self) -> i64 {
        self.last.abs()
    }

    /// 转为删除标记（取负）。
    pub const fn to_delete(&self) -> Self {
        Self { last: -self.last }
    }
}

// ============================================================
// 内部辅助
// ============================================================

/// 用给定 time 编码为 Id（`const fn`，不依赖 `&self`）
const fn encode_id<const OFFSET_MS: i64>(time: i64, kind: IdKind) -> Id<OFFSET_MS> {
    let kind_bits = (kind as i64) << KIND_SHIFT;
    let time_bits = time & TIME_MASK;
    Id::<OFFSET_MS>::from_raw(kind_bits | time_bits)
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::SYSTEM_TZ_OFFSET_MS;

    const U: i64 = crate::system::SYSTEM_TZ_OFFSET_MS;

    // ---------- 构造 / 比较 ----------

    #[test]
    fn test_new() {
        let id = TimeId::<U>::new(12345);
        assert_eq!(id.as_i64(), 12345);
    }

    #[test]
    fn test_default() {
        let id = TimeId::<U>::default();
        assert_eq!(id.as_i64(), 0);
    }

    #[test]
    fn test_compare() {
        let a = TimeId::<U>::new(100);
        let b = TimeId::<U>::new(200);
        assert!(a.is_before(&b));
        assert!(b.is_after(&a));
        assert!(!a.is_after(&b));
    }

    // ---------- 只读编码 ----------

    #[test]
    fn test_to_id() {
        let t = TimeId::<U>::new(12345);
        let id: Id<U> = t.to_id(IdKind::User);
        assert_eq!(id.kind(), Some(IdKind::User));
        assert_eq!(id.time_bits(), 12345);
        // 不更新 last
        assert_eq!(t.as_i64(), 12345);
    }

    #[test]
    fn test_to_id_same_time_different_kind() {
        let t = TimeId::<U>::new(1000);
        let a = t.to_id(IdKind::User);
        let b = t.to_id(IdKind::Resource);
        assert_ne!(a.as_i64(), b.as_i64());
        assert_eq!(a.time_bits(), b.time_bits());
        // 不更新 last
        assert_eq!(t.as_i64(), 1000);
    }

    // ---------- add1_id（纯递增 + 输出） ----------

    #[test]
    fn test_add1_id_updates_last() {
        let mut t = TimeId::<U>::new(0);

        let id1 = t.add1_id(IdKind::User);
        assert_eq!(id1.time_bits(), 1);
        assert_eq!(t.as_i64(), 1);   // 状态已更新

        let id2 = t.add1_id(IdKind::User);
        assert_eq!(id2.time_bits(), 2);
        assert_eq!(t.as_i64(), 2);
    }

    #[test]
    fn test_add1_id_monotonic() {
        let mut t = TimeId::<U>::default();
        let mut prev = 0i64;
        for _ in 0..1000 {
            let id = t.add1_id(IdKind::User);
            assert!(id.time_bits() > prev);
            prev = id.time_bits();
        }
    }

    #[test]
    #[should_panic(expected = "add1_id: cannot add to negative")]
    fn test_add1_id_negative() {
        let mut t = TimeId::<U>::new(-1);
        let _ = t.add1_id(IdKind::User);
    }

    #[test]
    #[should_panic(expected = "add1_id: overflow")]
    fn test_add1_id_overflow() {
        let mut t = TimeId::<U>::new(TIME_MASK);
        let _ = t.add1_id(IdKind::User);
    }

    // ---------- next_id（读时钟 + 输出） ----------

    #[test]
    fn test_next_id() {
        let mut t = TimeId::<U>::default();
        let id = t.next_id(IdKind::User);
        assert_eq!(id.kind(), Some(IdKind::User));
        assert!(id.time_bits() > 0);
        assert_eq!(t.as_i64(), id.time_bits());   // 状态与输出一致
    }

    #[test]
    fn test_next_id_monotonic() {
        let mut t = TimeId::<U>::default();
        let mut prev = 0i64;
        for _ in 0..10 {
            let id = t.next_id(IdKind::User);
            assert!(id.time_bits() > prev);
            prev = id.time_bits();
        }
    }

    #[test]
    fn test_next_id_reasonable_range() {
        let mut t = TimeId::<U>::default();
        let v = t.next_id(IdKind::User).time_bits();
        // 2026 年，相对 2000-03-01 约 8.2e11 ms
        assert!(v > 800_000_000_000, "v = {}", v);
        assert!(v <= TIME_MASK, "v = {}", v);
    }

    // ---------- from_id ----------

    #[test]
    fn test_from_id() {
        let mut t = TimeId::<U>::new(1000);
        let id = t.add1_id(IdKind::Resource);
        let t2 = TimeId::<U>::from_id(id);
        assert_eq!(t2.as_i64(), 1001);
    }

    // ---------- 别名 ----------

    #[test]
    fn test_beijing_alias() {
        let a: SystemTimeId = SystemTimeId::new(12345);
        let b: TimeId<SYSTEM_TZ_OFFSET_MS> = TimeId::new(12345);
        assert_eq!(a, b);
    }

    #[test]
    fn test_beijing_next() {
        let mut g: SystemTimeId = SystemTimeId::default();
        let id = g.next_id(IdKind::User);
        assert!(id.time_bits() > 0);
    }

    // ---------- 序列化 ----------

    #[test]
    fn test_serialize_transparent() {
        let t = TimeId::<U>::new(12345);
        let json = serde_json::to_string(&t).unwrap();
        // serde(transparent) → 直接是 i64
        assert_eq!(json, "12345");

        let back: TimeId<U> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t);
    }
}