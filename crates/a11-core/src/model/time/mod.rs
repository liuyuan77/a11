//! 时间库
//!
//! # 时间类型
//!
//! - [`DateTime`]：时间点（时刻）
//! - [`Duration`]：精确时长（物理单位）
//! - [`Period`]：粗略时段（历法单位）
//! - [`TimeRange`]：时间区间（左闭右开）
//! - [`Timezone`]：时区
//!

mod duration;
mod period;
mod timezone;
mod datetime;
mod range;


mod duration_float;

pub use duration::Duration;
pub use period::Period;
pub use timezone::Timezone;
pub use datetime::DateTime;
pub use range::TimeRange;

pub use datetime::BeijingDateTime;
pub use datetime::UtcDateTime;
pub use range::BeijingTimeRange;
pub use range::UtcTimeRange;

// 供 sync 与 protocol 使用：TimeId 与北京时区偏移的根级重导出
pub use crate::id::{TimeId, BeijingTimeId, BEIJING_OFFSET_MS};