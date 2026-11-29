//! const-time — 零依赖、全 const 的日期时间库
//!
//! 设计目标：**干净、快捷、可在编译期完成计算**。
//!
//! - 只依赖 Rust 标准库，无 chrono / time 等第三方依赖
//! - 所有构造、字段读写、运算均为 `const fn`，可在 `const` 上下文中使用
//! - 时区作为 const 泛型参数 `DateTime<const OFFSET_MS: i64>`，编译期保证时区正确
//! - 内部以单个 `i64` 毫秒存储，基准点为 **2000-03-01 00:00:00.000（当地时区）**
//!
//! # 类型
//!
//! - [`DateTime`]：时间点（时刻），别名 [`BeijingDateTime`] / [`UtcDateTime`]
//! - [`Duration`]：精确时长（物理单位，毫秒）
//! - [`Period`]：粗略时段（历法单位，年 / 月 / 季度）
//! - [`TimeRange`]：时间区间（左闭右开 `[start, end)`）
//! - [`Timezone`]：时区偏移常量（毫秒）
//!
//! # 示例
//!
//! ```
//! use const_time::{BeijingDateTime, Duration, Period};
//!
//! const DT: BeijingDateTime = BeijingDateTime::from_ymd(2026, 7, 11).h(14).min(30);
//! assert_eq!(DT.ymd_hms(), (2026, 7, 11, 14, 30, 0, 0));
//! assert_eq!(DT.to_iso_string(), "2026-07-11T14:30:00.000+08:00");
//!
//! const NEXT: BeijingDateTime = DT.cross(Period::from_months(3));
//! assert_eq!(NEXT.to_date_string(), "2026-10-11");
//!
//! const LATER: BeijingDateTime = DT.add(Duration::from_hours(5));
//! assert_eq!(LATER.hour(), 19);
//! ```

#![forbid(unsafe_code)]

mod datetime;
mod datetime_string;
mod duration;
mod duration_float;
mod period;
mod range;
mod timezone;

pub use datetime::{BeijingDateTime, DateTime, UtcDateTime};
pub use duration::Duration;
pub use period::Period;
pub use range::{BeijingTimeRange, TimeRange, UtcTimeRange};
pub use timezone::Timezone;

/// 北京时间偏移（毫秒，UTC+8），便于下游做 const 泛型参数。
pub const BEIJING_OFFSET_MS: i64 = Timezone::BEIJING;
