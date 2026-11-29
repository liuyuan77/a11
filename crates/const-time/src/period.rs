// ============================================================
// period.rs
// ============================================================

//! 粗略时段（Period）

use std::ops::{Add, Sub, Mul, Div, Neg};

// ===== 常量 =====
const MONTHS_PER_YEAR: i64 = 12;
const MONTHS_PER_QUARTER: i64 = 3;

/// 粗略时段：以年、月为单位的计划性时间长度
///
/// - 仅用于计划场景（如"3个月后交付"）
/// - 可正可负
/// - ❌ 不混入"日"或更小单位（无锚定时无意义）
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Period {
    pub(crate) months: i64,
}

impl Period {
    // ===== 构造方法 =====
    pub const fn from_months(months: i64) -> Self { Self { months } }
    pub const fn from_years(years: i64) -> Self {
        Self { months: years * MONTHS_PER_YEAR }
    }
    pub const fn from_quarters(quarters: i64) -> Self {
        Self { months: quarters * MONTHS_PER_QUARTER }
    }
    pub const fn zero() -> Self { Self { months: 0 } }

    // ===== 视图方法 =====
    pub const fn as_months(&self) -> i64 { self.months }
    pub const fn is_zero(&self) -> bool { self.months == 0 }
    pub const fn is_positive(&self) -> bool { self.months > 0 }
    pub const fn is_negative(&self) -> bool { self.months < 0 }

    pub const fn as_years(&self) -> i64 {
        self.months.div_euclid(MONTHS_PER_YEAR)
    }

    pub const fn as_quarters(&self) -> i64 {
        self.months.div_euclid(MONTHS_PER_QUARTER)
    }

    pub const fn remaining_months_in_quarter(&self) -> i64 {
        self.months.rem_euclid(MONTHS_PER_QUARTER)
    }

    pub const fn remaining_months(&self) -> i64 {
        self.months.rem_euclid(MONTHS_PER_YEAR)
    }

    // ============================================================
    // 字段提取方法（年、月）
    // ============================================================

    /// 获取年份（从总月数中提取）
    pub const fn year(&self) -> i64 {
        self.as_years()
    }

    /// 获取月份（0-11，从总月数中提取）
    pub const fn month(&self) -> i64 {
        self.months.rem_euclid(MONTHS_PER_YEAR)
    }

    // ============================================================
    // 重置方法（将指定字段设置为指定值，其他字段保持不变）
    // ============================================================

    /// 重置年份为指定值（保留月份）
    pub const fn with_year(self, year: i64) -> Self {
        Self::from_years(year).m(self.month())
    }

    /// 重置月份为指定值（保留年份）
    pub const fn with_month(self, month: i64) -> Self {
        Self::from_years(self.year()).m(month)
    }

    // ===== 链式构造（运算符风格，返回新值） =====
    
    pub const fn m(self, months: i64) -> Self { Self { months: self.months + months } }
    pub const fn y(self, years: i64) -> Self { Self { months: self.months + years * MONTHS_PER_YEAR } }
    pub const fn q(self, quarters: i64) -> Self { Self { months: self.months + quarters * MONTHS_PER_QUARTER } }

    pub const fn add(self, other: Period) -> Self { Self { months: self.months + other.months } }
    pub const fn sub(self, other: Period) -> Self { Self { months: self.months - other.months } }
    pub const fn neg(self) -> Self { Self { months: -self.months } }
    pub const fn abs(self) -> Self { Self { months: self.months.abs() } }
}

// ===== 运算符重载 =====
impl Add for Period {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self { months: self.months + rhs.months }
    }
}

impl Sub for Period {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self { months: self.months - rhs.months }
    }
}

impl Neg for Period {
    type Output = Self;
    fn neg(self) -> Self {
        Self { months: -self.months }
    }
}

impl Mul<i64> for Period {
    type Output = Self;
    fn mul(self, rhs: i64) -> Self {
        Self { months: self.months * rhs }
    }
}

impl Div<i64> for Period {
    type Output = Self;
    fn div(self, rhs: i64) -> Self {
        Self { months: self.months.div_euclid(rhs) }
    }
}

impl std::iter::Sum for Period {
    fn sum<I: Iterator<Item = Self>>(iter: I) -> Self {
        iter.fold(Period::zero(), |acc, p| acc + p)
    }
}

impl<'a> std::iter::Sum<&'a Period> for Period {
    fn sum<I: Iterator<Item = &'a Period>>(iter: I) -> Self {
        iter.fold(Period::zero(), |acc, p| acc + *p)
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
        assert_eq!(Period::from_months(6).as_months(), 6);
        assert_eq!(Period::from_years(1).as_months(), 12);
        assert_eq!(Period::from_quarters(2).as_months(), 6);
        assert_eq!(Period::zero().as_months(), 0);
    }

    #[test]
    fn test_chain() {
        let p = Period::from_months(1)
            .m(2)
            .y(1)
            .q(1);
        // 1 + 2 + 12 + 3 = 18
        assert_eq!(p.as_months(), 18);
    }

    #[test]
    fn test_as_methods() {
        let p = Period::from_months(13);
        assert_eq!(p.as_years(), 1);
        assert_eq!(p.as_quarters(), 4);
        assert_eq!(p.remaining_months_in_quarter(), 1);
        assert_eq!(p.remaining_months(), 1);

        // 负数向下取整
        let p = Period::from_months(-13);
        assert_eq!(p.as_years(), -2); // -13个月 = -2年余11个月
        assert_eq!(p.as_quarters(), -5);
        assert_eq!(p.remaining_months_in_quarter(), 2);
        assert_eq!(p.remaining_months(), 11);
    }

    #[test]
    fn test_operators() {
        let p1 = Period::from_months(3);
        let p2 = Period::from_months(5);

        assert_eq!((p1 + p2).as_months(), 8);
        assert_eq!((p2 - p1).as_months(), 2);
        assert_eq!((p1 * 2).as_months(), 6);
        assert_eq!((p2 / 2).as_months(), 2);

        assert_eq!((-p1).as_months(), -3);
    }

    #[test]
    fn test_abs() {
        let p = Period::from_months(-3);
        assert_eq!(p.abs().as_months(), 3);
    }

    #[test]
    fn test_is_zero_positive_negative() {
        assert!(Period::zero().is_zero());
        assert!(Period::from_months(1).is_positive());
        assert!(Period::from_months(-1).is_negative());
    }

    #[test]
    fn test_sum() {
        let periods = vec![
            Period::from_months(1),
            Period::from_months(2),
            Period::from_months(3),
        ];
        let total: Period = periods.iter().sum();
        assert_eq!(total.as_months(), 6);

        let total: Period = periods.into_iter().sum();
        assert_eq!(total.as_months(), 6);
    }
}