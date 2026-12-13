//! ID 模块
//!
//! - `kind`：`IdKind` 枚举（14 位）
//! - `id`：`Id` 纯 i64 包装
//! - `time_id`：`TimeId` 纯时间，`to_id(kind)` 组合

mod id;
mod kind;
mod time_id;

pub use id::{
    Id, SystemId,
    COMPRESS_BIT, DEPARTMENT_ROOT_ID, KIND_BITS, KIND_MASK, KIND_SHIFT,
    SIGN_BIT, TIME_BITS, TIME_MASK, is_department_root,
    wire_decode, wire_encode, wire_engine,
};
pub use kind::IdKind;
pub use time_id::{TimeId, SystemTimeId, SYSTEM_TZ_OFFSET_MS};