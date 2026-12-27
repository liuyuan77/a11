//! it_owner-core：IT 资源拥有人插件（一资源一插件）。
//!
//! - 轻量面（默认开启）：`ledger_xlsx` / `ledger_export` 负责「IT 本地库全部设备 →
//!   21 列设备信息登记表.xlsx」，`plugin` 负责 `--managed` IPC（含 `ExportLedger`）与两阶段同步；
//!   A11桌面只经 IPC 拉起 `it_owner.exe`，不链接本库。
//! - 语义面对齐链路（`align`）：依赖 `a11-semantic`（fastembed / ONNX），只有 `it_owner.exe`
//!   本体的默认 feature `semantic` 开启，避免宿主机 `a11.exe` 连带背负模型依赖。

pub mod it_flow;
pub mod ledger_export;
pub mod ledger_xlsx;
pub mod plugin;

#[cfg(feature = "semantic")]
pub mod align;
#[cfg(feature = "semantic")]
pub use align::*;

pub use plugin::{serve_managed, InfodevPlugin};
