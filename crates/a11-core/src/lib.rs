//! a11 共享库：客户端与服务端共用的领域模型与线路协议。
//!
//! 领域内核按 `D:\source\a11\src-tauri\bridge` 的既有设计移植到 `model/`。
//! 内核内部沿用 `crate::id` / `crate::principal` / `crate::sync` 这类根级引用；
//! 纯时间类型直连 const-time，由本文件统一重导出为根级别名（见下方「时间类型」段）。

pub mod model;

// 系统时区：常量真源在下面的 lib.rs 顶层（DEFAULT_TZ_OFFSET_MS），
// system.rs 只做 SYSTEM_TZ_* / System* 的兼容重导出与守护测试。
pub mod system;

pub mod db;
// 数据库结构唯一真源：所有建表 SQL 集中于此，结构变更只改这个文件。
pub mod schema;
pub mod transfer;
pub mod terminal;
// 资源类型清单与开天播种（资源类型是数据，id 即插件号）
pub mod resource_types;
pub mod enroll;
pub mod util;
pub mod md;
pub mod area_code;
pub mod hr_views;
pub mod hr_import;
pub mod hr_sync;
// 花名册 → 人事表导入（依赖 calamine，仅盘古 roster feature）
#[cfg(feature = "roster")]
pub mod hr_xlsx;

// 花名册 xlsx 解析（仅初始化工具启用，server 不带 calamine）。
// 严格校验与账号推导已下沉到始终编译的 `enroll`，pangu 与 server 共用。
#[cfg(feature = "roster")]
pub mod roster;

// 根级重导出：兼容内核里的 crate::xxx 引用
pub use model::id;
pub use model::principal;
pub use model::resource;
pub use model::sync;

// ============================================================
// 时间类型：直接来自 const-time（不再经过 model/time.rs 中间层）
// ============================================================
// 纯时间类型统一从 const-time 重导出。这里在守护白名单内，
// 是唯一允许出现 Timezone / UtcDateTime 等业务禁用符号的重导出点
// （业务代码只用 Default* 别名，见下方与 system.rs）。
pub use const_time::{
    DateTime, Duration, Period, TimeRange, Timezone, UtcDateTime, UtcTimeRange,
};
// 注：DefaultDateTime / DefaultTimeRange 由下方 `pub type` 定义（等价 const_time 的同名类型），
// 作为系统默认时区别名，避免与重导出重复。

// 兼容旧协议路径：既有 a11::protocol::X 引用继续可用
pub use model as protocol;

// 依赖重导出：下游（pangu 等）直接用 a11::rusqlite，避免版本漂移
pub use rusqlite;

// ============================================================
// 默认时区常量与默认领域类型（crate 级，唯一权威）
// ============================================================
//
// 用户 2026-12-08 定调：像 BeijingTimeId 一样定义「默认 TimeId」，
// 时区常量放在 lib.rs，业务代码用默认别名，不再手写 `TimeId<{...}>` 泛型实参。
// 泛型本身仍开放，需要别的时区时直接 `TimeId<{OTHER_OFFSET}>`，通用性不减。

/// 系统默认时区偏移（毫秒）。真源在 const-time：`DEFAULT_OFFSET_MS` 由
/// `tz-beijing`（默认）/ `tz-utc` feature 决定，当前构建默认 = 北京时间（UTC+8）。
///
/// 这是全项目唯一的时区偏移真源。业务代码不要直接写 `Timezone::BEIJING`
/// 或裸数字，一律走 [`DefaultTimeId`] / [`DefaultId`] / [`sync::DefaultDelta`] 等别名；
/// 兼容名 `SYSTEM_TZ_OFFSET_MS` 由 `system.rs` 重导出，两者值恒等。
pub const DEFAULT_TZ_OFFSET_MS: i64 = const_time::DEFAULT_OFFSET_MS;

/// 默认服务器地址。用户 2026-12-14 定调：服务器固定为 `10.17.0.55`，
/// 业务口 HTTPS 42024（管理口 42025 只绑 127.0.0.1，不对外）。
/// 所有客户端（nvwa / asset / pangu）的预填与示例一律取此常量，不再散写 IP。
pub const DEFAULT_SERVER_URL: &str = "https://10.17.0.55:42024";

/// 默认时区下的增量（定义在 [`sync::Delta`]，根级别名与其他 `Default*` 类型并列）。
pub use sync::DefaultDelta;

/// 默认时区下的时间标识生成器（发号、增量起点、ID 时间解码都用它）。
pub type DefaultTimeId = model::id::TimeId<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的 ID。
pub type DefaultId = model::id::Id<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的日期时间（显示还原、输入解析）。
/// 直接重导出 const-time 的 `DefaultDateTime`，随 `tz-*` feature 切换。
pub type DefaultDateTime = const_time::DefaultDateTime;
/// 默认时区下的时间区间。
/// 直接重导出 const-time 的 `DefaultTimeRange`，随 `tz-*` feature 切换。
pub type DefaultTimeRange = const_time::DefaultTimeRange;
/// 默认时区下的用户。
pub type DefaultUser = model::principal::User<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的组（群 / 部门）。
pub type DefaultGroup = model::principal::Group<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的关系。
pub type DefaultRelation = model::principal::Relation<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的关系集。
pub type DefaultRelationSet = model::principal::RelationSet<{ DEFAULT_TZ_OFFSET_MS }>;
/// 默认时区下的终端。
pub type DefaultTerminal = model::principal::Terminal<{ DEFAULT_TZ_OFFSET_MS }>;
