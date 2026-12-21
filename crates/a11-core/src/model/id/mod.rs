//! ID 模块（重导出层）
//!
//! **类型真源已独立到 crates.io `a11-id` v0.1.0**（github.com/liuyuan77/a11-id）。
//! 本模块不再自带 `Id` / `IdKind` / `TimeId` 实现，只把该库类型按 A11 既有路径重导出，
//! 保证业务代码 `a11::model::Id` / `a11::DefaultId` / `a11::system::SystemId`
//! 以及 `a11::model::id::*` 全部零改动可用。
//!
//! - i64 位编码、base64 wire（8 字节小端）、十进制/裸数字三口径反序列化：真源在 a11-id；
//! - `const-time` 单一时区（默认 UTC+8）由 a11-id 内部固定取 `DEFAULT_OFFSET_MS`；
//! - kind 分配（A11 段 0x0000~0x0013 + a11cad 段 0x1000~0x1006，0x3FFF 保留）真源在 a11-id；
//! - 新增 kind 须改 a11-id 仓库（枚举 / from_u16 / ALL_KINDS），本仓库不再维护副本。
//!
//! 本地不再保留实现副本，避免 i64 位布局或 wire 格式出现第二套真源。

pub use a11_id::{
    is_department_root, wire_decode, wire_encode, wire_engine, Id, IdKind, TimeId,
    COMPRESS_BIT, DEPARTMENT_ROOT_ID, KIND_BITS, KIND_MASK, KIND_SHIFT,
    SIGN_BIT, SYSTEM_TZ_OFFSET_MS, SystemId, SystemTimeId, TIME_BITS, TIME_MASK,
    DEFAULT_TZ_OFFSET_MS, DefaultId, DefaultTimeId,
};
