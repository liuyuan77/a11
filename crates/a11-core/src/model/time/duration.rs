// ============================================================
// duration.rs
// ============================================================

//! 精确时长（Duration）
//!
//! 以毫秒（ms）为内部存储单位的连续时间长度。
//!
//! # 设计约定
//! - 构造/取值方法使用全写：`from_millis` / `as_millis`
//! - 链式操作方法使用 SI 单位符号：`.ms()`, `.s()`, `.min()`, `.h()`, `.d()`
//!

use std::ops::{Add, Sub, Mul, Div, Neg, AddAssign, SubAssign};

// ===== 公开常量（无方法支持，供外部使用）=====

// ===== 常量 =====
const MS_PER_SEC: i64 = 1000;
const MS_PER_MIN: i64 = 60 * MS_PER_SEC;
const MS_PER_HOUR: i64 = 60 * MS_PER_MIN;
const MS_PER_DAY: i64 = 24 * MS_PER_HOUR;
const MS_PER_WEEK: i64 = 7 * MS_PER_DAY;

/// 精确时长：以毫秒为单位的连续时间长度
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Duration {
    pub(crate) ms: i64,
}

impl Duration {
    // ===== 构造方法 =====
    pub const fn from_millis(ms: i64) -> Self { Self { ms } }
    pub const fn from_secs(secs: i64) -> Self { Self { ms: secs * MS_PER_SEC } }
    pub const fn from_mins(mins: i64) -> Self { Self { ms: mins * MS_PER_MIN } }
    pub const fn from_hours(hours: i64) -> Self { Self { ms: hours * MS_PER_HOUR } }
    pub const fn from_days(days: i64) -> Self { Self { ms: days * MS_PER_DAY } }
    pub const fn from_weeks(weeks: i64) -> Self { Self { ms: weeks * MS_PER_WEEK } }
    pub const fn zero() -> Self { Self { ms: 0 } }
    // ===== 便捷构造方法 =====
    pub const fn from_hms(hours: i64, minutes: i64, seconds: i64) -> Self {
        Self::from_hours(hours).min(minutes).s(seconds)
    }

    pub const fn from_hms_milli(hours: i64, minutes: i64, seconds: i64, millis: i64) -> Self {
        Self::from_hours(hours).min(minutes).s(seconds).ms(millis)
    }

    // ===== 视图方法 =====
    pub const fn as_millis(&self) -> i64 { self.ms }
    pub const fn as_secs(&self) -> i64 { self.ms.div_euclid(MS_PER_SEC) }
    pub const fn as_mins(&self) -> i64 { self.ms.div_euclid(MS_PER_MIN) }
    pub const fn as_hours(&self) -> i64 { self.ms.div_euclid(MS_PER_HOUR) }
    pub const fn as_days(&self) -> i64 { self.ms.div_euclid(MS_PER_DAY) }
    pub const fn as_weeks(&self) -> i64 { self.ms.div_euclid(MS_PER_WEEK) }

    pub const fn is_zero(&self) -> bool { self.ms == 0 }
    pub const fn is_positive(&self) -> bool { self.ms > 0 }
    pub const fn is_negative(&self) -> bool { self.ms < 0 }
    pub const fn is_non_negative(&self) -> bool { self.ms >= 0 }

    // ===== const 比较方法 =====
    pub const fn lt(self, other: Self) -> bool { self.ms < other.ms }
    pub const fn le(self, other: Self) -> bool { self.ms <= other.ms }
    pub const fn eq(self, other: Self) -> bool { self.ms == other.ms }

    // ===== 链式方法（周作为最大单位，仅由 from_weeks 构造） =====
    pub const fn ms(self, ms: i64) -> Self { Self { ms: self.ms + ms } }
    pub const fn s(self, secs: i64) -> Self { Self { ms: self.ms + secs * MS_PER_SEC } }
    pub const fn min(self, mins: i64) -> Self { Self { ms: self.ms + mins * MS_PER_MIN } }
    pub const fn h(self, hours: i64) -> Self { Self { ms: self.ms + hours * MS_PER_HOUR } }
    pub const fn d(self, days: i64) -> Self { Self { ms: self.ms + days * MS_PER_DAY } }

    pub const fn add(self, other: Duration) -> Self { Self { ms: self.ms + other.ms } }
    pub const fn sub(self, other: Duration) -> Self { Self { ms: self.ms - other.ms } }
    pub const fn neg(self) -> Self { Self { ms: -self.ms } }
    pub const fn abs(self) -> Self { Self { ms: self.ms.abs() } }

    pub const fn as_hms_tuple(&self) -> (i64, i64, i64) {
        let hours = self.as_hours();
        let rem_ms = self.ms.rem_euclid(MS_PER_HOUR);  // 剩余毫秒数 (0 ~ 3,599,999)
        let minutes = rem_ms / MS_PER_MIN;              // 分钟数 (0 ~ 59)
        let rem_ms = rem_ms % MS_PER_MIN;               // 剩余毫秒数 (0 ~ 59,999)
        let seconds = rem_ms / MS_PER_SEC;              // 秒数 (0 ~ 59)
        (hours, minutes, seconds)
    }

    /// 分解为 (小时, 分钟, 秒, 毫秒) 元组
    pub const fn as_hms_ms_tuple(&self) -> (i64, i64, i64, i64) {
        let hours = self.as_hours();
        let rem_ms = self.ms.rem_euclid(MS_PER_HOUR);
        let minutes = rem_ms / MS_PER_MIN;
        let rem_ms = rem_ms % MS_PER_MIN;
        let seconds = rem_ms / MS_PER_SEC;
        let millis = rem_ms % MS_PER_SEC;
        (hours, minutes, seconds, millis)
    }

    // ============================================================
    // 字段提取方法（一天内的值，0-23 / 0-59 / 0-999）
    // ============================================================

    /// 获取一天内的小时数（0-23）
    pub const fn hour(&self) -> i64 {
        self.ms.rem_euclid(MS_PER_DAY) / MS_PER_HOUR
    }

    /// 获取一小时内的分钟数（0-59）
    pub const fn minute(&self) -> i64 {
       self.ms.rem_euclid(MS_PER_HOUR) / MS_PER_MIN
    }

    /// 获取一分钟内的秒数（0-59）
    pub const fn second(&self) -> i64 {
        self.ms.rem_euclid(MS_PER_MIN) / MS_PER_SEC
    }

    /// 获取一秒内的毫秒数（0-999）
    pub const fn millis(&self) -> i64 {
        self.ms.rem_euclid(MS_PER_SEC)
    }

    // ============================================================
    // 重置方法（将指定字段设置为指定值，其他字段保持不变）
    // ============================================================

    /// 重置小时为指定值（保留天、分钟、秒、毫秒）
    pub const fn with_hour(self, hour: i64) -> Self {
        self.h(hour - self.hour())
    }

    /// 重置分钟为指定值（保留天、小时、秒、毫秒）
    pub const fn with_minute(self, minute: i64) -> Self {
        debug_assert!(minute >= 0 && minute <= 59, "minute must be between 0 and 59");
        self.min(minute - self.minute())
    }

    /// 重置秒为指定值（保留天、小时、分钟、毫秒）
    pub const fn with_second(self, second: i64) -> Self {
        debug_assert!(second >= 0 && second <= 59, "second must be between 0 and 59");
        self.s(second - self.second())
    }

    /// 重置毫秒为指定值（保留天、小时、分钟、秒）
    pub const fn with_millis(self, millis: i64) -> Self {
        debug_assert!(millis >= 0 && millis <= 999, "millis must be between 0 and 999");
        self.ms(millis - self.millis())
    }
}

// ===== 运算符重载 =====
impl Add<Duration> for Duration {
    type Output = Self;
    fn add(self, rhs: Duration) -> Self { self.add(rhs) }
}

impl Sub<Duration> for Duration {
    type Output = Self;
    fn sub(self, rhs: Duration) -> Self { self.sub(rhs) }
}

impl Mul<i64> for Duration {
    type Output = Self;
    fn mul(self, rhs: i64) -> Self { Self { ms: self.ms * rhs } }
}

impl Div<i64> for Duration {
    type Output = Self;
    fn div(self, rhs: i64) -> Self { Self { ms: self.ms / rhs } }
}

impl Neg for Duration {
    type Output = Self;
    fn neg(self) -> Self { self.neg() }
}

impl AddAssign<Duration> for Duration {
    fn add_assign(&mut self, rhs: Duration) {
        self.ms += rhs.ms;
    }
}

impl SubAssign<Duration> for Duration {
    fn sub_assign(&mut self, rhs: Duration) {
        self.ms -= rhs.ms;
    }
}

impl std::iter::Sum for Duration {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Duration::zero(), |acc, d| acc.add(d))
    }
}

impl<'a> std::iter::Sum<&'a Duration> for Duration {
    fn sum<I: Iterator<Item = &'a Duration>>(iter: I) -> Self {
        iter.fold(Duration::zero(), |acc, d| acc.add(*d))
    }
}

// ============================================================
// 符号-绝对值分解（供展示 / ISO 输出使用）
// ============================================================
impl Duration {
    /// 分解为 (符号, |时|, |分|, |秒|)，符号 ∈ {-1, 0, +1}
    ///
    /// 与 `as_hms_tuple` 的区别：
    /// - `as_hms_tuple`：字段式，首位带符号、后续字段全正（如 -3661s → (-2, 58, 59)）
    /// - `as_hms_signed`：符号 + 绝对值（如 -3661s → (-1, 1, 1, 1)）
    ///
    /// 适合人类可读展示，如 "-(1h 1m 1s)"
    pub const fn as_hms_signed(&self) -> (i64, i64, i64, i64) {
        let sign = if self.ms < 0 { -1 } else if self.ms > 0 { 1 } else { 0 };
        let abs = self.ms.abs();
        let h = abs / MS_PER_HOUR;
        let rem = abs % MS_PER_HOUR;
        let m = rem / MS_PER_MIN;
        let rem = rem % MS_PER_MIN;
        let s = rem / MS_PER_SEC;
        (sign, h, m, s)
    }

    /// 分解为 (符号, |时|, |分|, |秒|, |毫秒|)，符号 ∈ {-1, 0, +1}
    pub const fn as_hms_ms_signed(&self) -> (i64, i64, i64, i64, i64) {
        let sign = if self.ms < 0 { -1 } else if self.ms > 0 { 1 } else { 0 };
        let abs = self.ms.abs();
        let h = abs / MS_PER_HOUR;
        let rem = abs % MS_PER_HOUR;
        let m = rem / MS_PER_MIN;
        let rem = rem % MS_PER_MIN;
        let s = rem / MS_PER_SEC;
        let ms = rem % MS_PER_SEC;
        (sign, h, m, s, ms)
    }
}



// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_construction() {
        assert_eq!(Duration::from_millis(1000).as_millis(), 1000);
        assert_eq!(Duration::from_secs(1).as_millis(), 1000);
        assert_eq!(Duration::from_mins(1).as_millis(), 60_000);
        assert_eq!(Duration::from_hours(1).as_millis(), 3_600_000);
        assert_eq!(Duration::from_days(1).as_millis(), 86_400_000);
        assert_eq!(Duration::from_weeks(1).as_millis(), 604_800_000);
        assert_eq!(Duration::zero().as_millis(), 0);
    }

    #[test]
    fn test_chain() {
        let d = Duration::from_hours(3).min(45).s(5);
        assert_eq!(d.as_millis(), 3 * 3_600_000 + 45 * 60_000 + 5 * 1000);

        let d = Duration::from_days(1).h(2).min(30);
        assert_eq!(d.as_millis(), 86_400_000 + 2 * 3_600_000 + 30 * 60_000);

        let d = Duration::from_weeks(2).d(3);
        assert_eq!(d.as_millis(), 2 * 604_800_000 + 3 * 86_400_000);

        let d = Duration::from_secs(1).ms(500);
        assert_eq!(d.as_millis(), 1500);
    }

    #[test]
    fn test_to_methods() {
        let d = Duration::from_secs(3661);
        assert_eq!(d.as_secs(), 3661);
        assert_eq!(d.as_mins(), 61);
        assert_eq!(d.as_hours(), 1);
        assert_eq!(d.as_days(), 0);

        // 负数向下取整
        let d = Duration::from_secs(-3661);
        assert_eq!(d.as_secs(), -3661);
        assert_eq!(d.as_mins(), -62);
        assert_eq!(d.as_hours(), -2);

        let d = Duration::from_millis(-500);
        assert_eq!(d.as_secs(), -1);
    }

    #[test]
    fn test_operators() {
        let d1 = Duration::from_secs(3);
        let d2 = Duration::from_secs(5);

        assert_eq!((d1 + d2).as_millis(), 8000);
        assert_eq!((d2 - d1).as_millis(), 2000);
        assert_eq!((d1 * 2).as_millis(), 6000);
        assert_eq!((d2 / 2).as_millis(), 2500);

        assert_eq!((-d1).as_millis(), -3000);
        assert_eq!(d1.neg().as_millis(), -3000);
    }

    #[test]
    fn test_abs() {
        let d = Duration::from_secs(-3);
        assert_eq!(d.abs().as_millis(), 3000);
        assert_eq!(d.abs().as_secs(), 3);
    }

    #[test]
    fn test_is_zero_positive_negative() {
        assert!(Duration::zero().is_zero());
        assert!(Duration::from_secs(1).is_positive());
        assert!(Duration::from_secs(-1).is_negative());
    }

    #[test]
    fn test_sum() {
        let durations = vec![
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(3),
        ];
        let total: Duration = durations.iter().sum();
        assert_eq!(total.as_secs(), 6);

        let total: Duration = durations.into_iter().sum();
        assert_eq!(total.as_secs(), 6);
    }

    #[test]
    fn test_from_hms() {
        let d = Duration::from_hms(1, 30, 15);
        assert_eq!(d.as_secs(), 5415);
        assert_eq!(d.as_millis(), 5_415_000);
        
        let d = Duration::from_hms_milli(1, 30, 15, 500);
        assert_eq!(d.as_millis(), 5_415_500);
    }

    #[test]
    fn test_add_assign() {
        let mut d1 = Duration::from_secs(3);
        let d2 = Duration::from_secs(5);
        d1 += d2;
        assert_eq!(d1.as_secs(), 8);
    }

    #[test]
    fn test_sub_assign() {
        let mut d1 = Duration::from_secs(8);
        let d2 = Duration::from_secs(5);
        d1 -= d2;
        assert_eq!(d1.as_secs(), 3);
    }

    #[test]
    fn test_as_hms_tuple() {
        // 正数
        assert_eq!(Duration::from_secs(3661).as_hms_tuple(), (1, 1, 1));
        assert_eq!(Duration::from_secs(3600).as_hms_tuple(), (1, 0, 0));
        assert_eq!(Duration::from_secs(60).as_hms_tuple(), (0, 1, 0));
        assert_eq!(Duration::from_secs(1).as_hms_tuple(), (0, 0, 1));
        assert_eq!(Duration::from_secs(0).as_hms_tuple(), (0, 0, 0));
        
        // 负数（div_euclid 语义）
        assert_eq!(Duration::from_secs(-3661).as_hms_tuple(), (-2, 58, 59));
        assert_eq!(Duration::from_secs(-3600).as_hms_tuple(), (-1, 0, 0));
        assert_eq!(Duration::from_secs(-60).as_hms_tuple(), (-1, 59, 0));  // -3600 + 3540
        assert_eq!(Duration::from_secs(-1).as_hms_tuple(), (-1, 59, 59));
        assert_eq!(Duration::from_secs(-59).as_hms_tuple(), (-1, 59, 1));
        
        // 混合
        let d = Duration::from_hms(2, 30, 15).ms(500);
        assert_eq!(d.as_hms_tuple(), (2, 30, 15));
    }

    #[test]
    fn test_duration_field_methods() {
        // 跨天测试：25小时1分1秒500毫秒
        let d = Duration::from_secs(25 * 3600 + 61).ms(500);
        
        assert_eq!(d.as_hours(), 25);      // 总小时数
        assert_eq!(d.hour(), 1);           // 一天内小时数 (25-24=1)
        assert_eq!(d.minute(), 1);
        assert_eq!(d.second(), 1);
        assert_eq!(d.millis(), 500);
        
        // 正常情况
        let d = Duration::from_millis(3661_500);
        assert_eq!(d.hour(), 1);
        assert_eq!(d.minute(), 1);
        assert_eq!(d.second(), 1);
        assert_eq!(d.millis(), 500);
        
        // 零值
        let d = Duration::zero();
        assert_eq!(d.hour(), 0);
        assert_eq!(d.minute(), 0);
        assert_eq!(d.second(), 0);
        assert_eq!(d.millis(), 0);
    }
    #[test]
    fn test_chain_const() {
        const D: Duration = Duration::from_hours(3).min(45).s(5);
        assert_eq!(D.as_millis(), 3 * 3_600_000 + 45 * 60_000 + 5 * 1000);
    }

    #[test]
    fn test_from_hms_const() {
        const D: Duration = Duration::from_hms(1, 30, 15);
        assert_eq!(D.as_secs(), 5415);
    }
    
    #[test]
    fn test_with_methods() {
        let d = Duration::from_hms(2, 30, 15).ms(500);
        
        assert_eq!(d.with_hour(5).as_hms_tuple(), (5, 30, 15));
        assert_eq!(d.with_minute(45).as_hms_tuple(), (2, 45, 15));
        assert_eq!(d.with_second(0).as_hms_tuple(), (2, 30, 0));
        assert_eq!(d.with_millis(0).as_millis(), 2 * 3_600_000 + 30 * 60_000 + 15 * 1000);
    }

    #[test]
    fn test_as_hms_signed() {
        // 正数
        assert_eq!(Duration::from_secs(3661).as_hms_signed(), (1, 1, 1, 1));
        assert_eq!(Duration::from_secs(3600).as_hms_signed(), (1, 1, 0, 0));
        assert_eq!(Duration::from_secs(60).as_hms_signed(),   (1, 0, 1, 0));
        assert_eq!(Duration::from_secs(1).as_hms_signed(),    (1, 0, 0, 1));
        assert_eq!(Duration::zero().as_hms_signed(),          (0, 0, 0, 0));

        // 负数：符号统一为 -1，其余为绝对值
        assert_eq!(Duration::from_secs(-3661).as_hms_signed(), (-1, 1, 1, 1));
        assert_eq!(Duration::from_secs(-3600).as_hms_signed(), (-1, 1, 0, 0));
        assert_eq!(Duration::from_secs(-60).as_hms_signed(),   (-1, 0, 1, 0));
        assert_eq!(Duration::from_secs(-1).as_hms_signed(),    (-1, 0, 0, 1));
    }

    #[test]
    fn test_as_hms_ms_signed() {
        let d = Duration::from_hms_milli(2, 30, 15, 500);
        assert_eq!(d.as_hms_ms_signed(),          (1, 2, 30, 15, 500));
        assert_eq!((-d).as_hms_ms_signed(),       (-1, 2, 30, 15, 500));
        assert_eq!(Duration::zero().as_hms_ms_signed(), (0, 0, 0, 0, 0));
    }
}