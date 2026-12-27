//! IT 终端确认流程的能力已下沉到 `a11-core::it_flow`，A11桌面网页版编辑器与
//! 本独立 GUI 共用同一份实现（解析草稿 / 24 列字段 / 保存 / 暂存 Delta）。
//! 此处 re-export 仅为保持 `it_owner::it_flow::*` 的既有引用路径不变。
pub use a11::it_flow::*;
