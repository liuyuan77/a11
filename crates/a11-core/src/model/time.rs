//! 时间库（重导出层）
//!
//! 纯时间类型已提取为独立零依赖 crate `const-time`（全 const / 时区泛型 / i64 毫秒）。
//! 这里统一重导出，保证内核里 `crate::time::{DateTime, Duration, ...}` 引用零改动。
//!
//! **时区口径**：全项目只有一个系统时区（北京时间 UTC+8），权威声明在
//! [`crate::system`]。`const_time` 里的地名类型在这里被改名为系统名，
//! 业务代码不再出现 `BeijingDateTime`。
//!
//! `TimeId` / `SystemTimeId` / `SYSTEM_TZ_OFFSET_MS` 属于 ID 编码体系
//! （依赖 serde 与 Id/IdKind），仍由 `id` 模块提供。

pub use const_time::{
    DateTime, DefaultDateTime as SystemDateTime, DefaultTimeRange as SystemTimeRange, Duration,
    Period, TimeRange, Timezone, UtcDateTime, UtcTimeRange,
};

// 供 sync 与 protocol 使用：TimeId 与系统时区偏移的根级重导出
pub use crate::id::{SystemTimeId, TimeId, SYSTEM_TZ_OFFSET_MS};
