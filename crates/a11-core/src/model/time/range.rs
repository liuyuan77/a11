//! 时间区间（Time Range）
//!
//! 时间区间连续排列，互不重叠，首尾相接。语义为左闭右开区间 `[start, end)`。

use super::datetime::DateTime;
use super::duration::Duration;
use std::ops::Range;
use super::Timezone;

// ============================================================
// TimeRange
// ============================================================

/// 时间区间 [start, end)
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TimeRange<const U: i64> {
    start: DateTime<U>,
    end: DateTime<U>,
}

#[allow(dead_code)]
pub type BeijingTimeRange = TimeRange<{ Timezone::BEIJING }>;
#[allow(dead_code)]
pub type UtcTimeRange     = TimeRange<{ Timezone::UTC }>;

impl<const U: i64> TimeRange<U> {
    // ------------------------------------------------------------
    // 构造器
    // ------------------------------------------------------------

    /// 创建区间 [start, end)
    pub const fn new(start: DateTime<U>, end: DateTime<U>) -> Self {
        debug_assert!(start.lt(end), "TimeRange::new: start must be < end");
        Self { start, end }
    }

    /// 单点区间 [at, at+1ms)
    pub const fn point(at: DateTime<U>) -> Self {
        Self::new(at, at.ms(1))
    }

    /// 从起始时间和时长创建
    pub const fn from_start_duration(start: DateTime<U>, duration: Duration) -> Self {
        Self::new(start, start.add(duration))
    }

    /// 从结束时间和时长向前创建 [end - duration, end)
    pub const fn from_end_backward(end: DateTime<U>, duration: Duration) -> Self {
        Self::new(end.sub(duration), end)
    }

    // ------------------------------------------------------------
    // 查询方法
    // ------------------------------------------------------------

    pub const fn start(self) -> DateTime<U> {
        self.start
    }

    pub const fn end(self) -> DateTime<U> {
        self.end
    }

    pub const fn duration(self) -> Duration {
        self.end.diff(self.start)
    }

    // ------------------------------------------------------------
    // 判断方法
    // ------------------------------------------------------------

    /// 判断时间点是否在区间内
    pub const fn contains(self, t: DateTime<U>) -> bool {
        self.start.le(t) && t.lt(self.end)
    }

    /// 判断是否包含另一个区间
    pub const fn contains_range(self, other: Self) -> bool {
        self.start.le(other.start) && other.end.le(self.end)
    }

    /// 判断是否相邻
    pub const fn is_adjacent_to(self, other: Self) -> bool {
        self.end.eq(other.start) || other.end.eq(self.start)
    }

    /// 合并相邻区间（必须首尾相接，不支持重叠）
    pub const fn merge(self, other: Self) -> Option<Self> {
        if self.end.eq(other.start) {
            Some(TimeRange::new(self.start, other.end))
        } else if self.start.eq(other.end) {
            Some(TimeRange::new(other.start, self.end))
        } else {
            None
        }
    }

    // ------------------------------------------------------------
    // 转换方法
    // ------------------------------------------------------------

    pub const fn to_parts(self) -> (DateTime<U>, DateTime<U>) {
        (self.start, self.end)
    }
}

// ============================================================
// 类型转换
// ============================================================

impl<const U: i64> From<(DateTime<U>, DateTime<U>)> for TimeRange<U> {
    fn from((start, end): (DateTime<U>, DateTime<U>)) -> Self {
        Self::new(start, end)
    }
}

impl<const U: i64> From<TimeRange<U>> for (DateTime<U>, DateTime<U>) {
    fn from(range: TimeRange<U>) -> Self {
        (range.start, range.end)
    }
}

impl<const U: i64> From<Range<DateTime<U>>> for TimeRange<U> {
    fn from(range: Range<DateTime<U>>) -> Self {
        Self::new(range.start, range.end)
    }
}

impl<const U: i64> From<TimeRange<U>> for Range<DateTime<U>> {
    fn from(range: TimeRange<U>) -> Self {
        range.start..range.end
    }
}

impl<const U: i64> From<[DateTime<U>; 2]> for TimeRange<U> {
    fn from([start, end]: [DateTime<U>; 2]) -> Self {
        Self::new(start, end)
    }
}

impl<const U: i64> From<TimeRange<U>> for [DateTime<U>; 2] {
    fn from(range: TimeRange<U>) -> Self {
        [range.start, range.end]
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{datetime::BeijingDateTime, duration::Duration};

    fn dt(ms: i64) -> BeijingDateTime {
        BeijingDateTime::from_duration(Duration::from_millis(ms))
    }

    // ============================================================
    // 构造器测试
    // ============================================================

    #[test]
    fn test_new() {
        let start = BeijingDateTime::from_ymd(2026, 8, 18);
        let end = start.ms(10);
        let r = TimeRange::new(start, end);

        assert_eq!(r.start(), start);
        assert_eq!(r.end(), end);
        assert!(r.contains(start));
        assert!(r.contains(end.ms(-1)));
        assert!(!r.contains(end));
    }

    #[test]
    fn test_point() {
        let at = BeijingDateTime::from_ymd(2026, 8, 18).h(10).min(30);
        let r = TimeRange::point(at);

        assert!(r.contains(at));
        assert!(!r.contains(at.ms(1)));
        assert_eq!(r.duration(), Duration::from_millis(1));
    }

    #[test]
    fn test_from_start_duration() {
        let start = dt(1000);
        let duration = Duration::from_millis(500);
        let r = TimeRange::from_start_duration(start, duration);

        assert_eq!(r.start(), start);
        assert_eq!(r.end(), dt(1500));
        assert_eq!(r.duration(), duration);
    }

    #[test]
    fn test_from_end_backward() {
        let end = dt(1000);
        let duration = Duration::from_millis(500);
        let r = TimeRange::from_end_backward(end, duration);

        assert_eq!(r.start(), dt(500));
        assert_eq!(r.end(), end);
        assert_eq!(r.duration(), duration);
    }

    // ============================================================
    // 查询方法测试
    // ============================================================

    #[test]
    fn test_duration() {
        assert_eq!(
            TimeRange::new(dt(1000), dt(2000)).duration(),
            Duration::from_millis(1000)
        );
    }

    // ============================================================
    // 判断方法测试：contains
    // ============================================================

    #[test]
    fn test_contains() {
        let r = TimeRange::new(dt(1000), dt(2000));

        assert!(r.contains(dt(1500)));   // 内部点
        assert!(r.contains(dt(1000)));   // 左边界（包含）
        assert!(!r.contains(dt(2000)));  // 右边界（不包含）
        assert!(!r.contains(dt(999)));   // 左边界外
        assert!(!r.contains(dt(2001)));  // 右边界外
    }

    // ============================================================
    // 判断方法测试：contains_range
    // ============================================================

    #[test]
    fn test_contains_range() {
        let outer = TimeRange::new(dt(1000), dt(5000));
        let inner = TimeRange::new(dt(2000), dt(3000));

        assert!(outer.contains_range(inner));
        assert!(!inner.contains_range(outer));

        let exact = TimeRange::new(dt(1000), dt(5000));
        assert!(outer.contains_range(exact));

        let left_out = TimeRange::new(dt(999), dt(3000));
        assert!(!outer.contains_range(left_out));

        let right_out = TimeRange::new(dt(2000), dt(5001));
        assert!(!outer.contains_range(right_out));
    }

    // ============================================================
    // 判断方法测试：is_adjacent_to / merge
    // ============================================================

    #[test]
    fn test_is_adjacent_to() {
        let r1 = TimeRange::new(dt(1000), dt(2000));

        let r2 = TimeRange::new(dt(2000), dt(3000));
        assert!(r1.is_adjacent_to(r2));
        assert!(r2.is_adjacent_to(r1));

        let r3 = TimeRange::new(dt(500), dt(1000));
        assert!(r1.is_adjacent_to(r3));
        assert!(r3.is_adjacent_to(r1));

        let r4 = TimeRange::new(dt(3000), dt(4000));
        assert!(!r1.is_adjacent_to(r4));

        let r5 = TimeRange::new(dt(1500), dt(2500));
        assert!(!r1.is_adjacent_to(r5));
    }

    #[test]
    fn test_merge() {
        let r1 = TimeRange::new(dt(1000), dt(2000));

        let r2 = TimeRange::new(dt(2000), dt(3000));
        let merged = r1.merge(r2).unwrap();
        assert_eq!(merged.start(), dt(1000));
        assert_eq!(merged.end(), dt(3000));

        let r3 = TimeRange::new(dt(500), dt(1000));
        let merged = r1.merge(r3).unwrap();
        assert_eq!(merged.start(), dt(500));
        assert_eq!(merged.end(), dt(2000));

        let r4 = TimeRange::new(dt(3000), dt(4000));
        assert!(r1.merge(r4).is_none());

        // 重叠区间不可合并
        let r5 = TimeRange::new(dt(1500), dt(2500));
        assert!(r1.merge(r5).is_none());
    }

    // ============================================================
    // 转换方法测试
    // ============================================================

    #[test]
    fn test_to_parts() {
        let r = TimeRange::new(dt(1000), dt(2000));
        let (s, e) = r.to_parts();
        assert_eq!(s, dt(1000));
        assert_eq!(e, dt(2000));
    }

    #[test]
    fn test_conversions() {
        let start = dt(1000);
        let end = dt(2000);

        let r1: BeijingTimeRange = (start, end).into();
        let (s, e): (BeijingDateTime, BeijingDateTime) = r1.into();
        assert_eq!(s, start);
        assert_eq!(e, end);

        let r2: BeijingTimeRange = [start, end].into();
        let arr: [BeijingDateTime; 2] = r2.into();
        assert_eq!(arr, [start, end]);

        let r3: BeijingTimeRange = (start..end).into();
        let range: Range<BeijingDateTime> = r3.into();
        assert_eq!(range.start, start);
        assert_eq!(range.end, end);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "start must be < end")]
    fn test_new_panic_on_empty() {
        let _ = TimeRange::new(dt(1000), dt(1000));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "start must be < end")]
    fn test_new_panic_on_invalid() {
        let _ = TimeRange::new(dt(2000), dt(1000));
    }
}