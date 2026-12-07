//! a11 共享库：客户端与服务端共用的领域模型与线路协议。
//!
//! 领域内核按 `D:\source\a11\src-tauri\bridge` 的既有设计移植到 `model/`。
//! 内核内部沿用 `crate::time` / `crate::id` / `crate::principal` / `crate::sync`
//! 这类根级引用，这里把 model 的子模块再导出为根级别名，使内核零改动即可编译。

pub mod model;

// 系统级常量（时区）= 全项目唯一权威，业务代码只用这里的 SYSTEM_TZ_* 与 System*
pub mod system;

pub mod db;
pub mod transfer;
pub mod terminal;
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
pub use model::time;

// 兼容旧协议路径：既有 a11::protocol::X 引用继续可用
pub use model as protocol;

// 依赖重导出：下游（pangu 等）直接用 a11::rusqlite，避免版本漂移
pub use rusqlite;
