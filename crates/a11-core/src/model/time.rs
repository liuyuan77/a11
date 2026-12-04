//! 时间库（重导出层）
//!
//! 纯时间类型已提取为独立零依赖 crate `const-time`（全 const / 时区泛型 / i64 毫秒）。
//! 这里统一重导出，保证内核里 `crate::time::{DateTime, Duration, ...}` 引用零改动。
//!
//! `TimeId` / `BeijingTimeId` / `BEIJING_OFFSET_MS` 属于 ID 编码体系
//! （依赖 serde 与 Id/IdKind），仍由本 crate 的 `id` 模块提供。

pub use const_time::{
    BeijingDateTime, BeijingTimeRange, DateTime, Duration, Period, TimeRange, Timezone,
    UtcDateTime, UtcTimeRange,
};

// 供 sync 与 protocol 使用：TimeId 与北京时区偏移的根级重导出
pub use crate::id::{BeijingTimeId, TimeId, BEIJING_OFFSET_MS};
