//! 数据块
//!
//! 模块入口：声明子模块，re-export 核心类型，定义公共错误类型。
//!
//! # 变更语义（无 `ChangeOp`）
//!
//! 操作类型由资源 ID 的符号和大小编码：
//!
//! - **正数 + `ID >= block.id`** → 新增（资源在块起点之后创建）
//! - **正数 + `ID <  block.id`** → 修改（资源在块起点之前已存在）
//! - **负数**（`-ID`）→ 删除
//!
//! 前提：资源 ID 是服务器生成的 `TimeId`，天然编码了“出生时间”。
//!
//! 移交（改归属）不属于内容变化，走独立接口（改 `grants`），不进 `RawChange`。
//!
//! # 文件结构
//!
//! - `raw_change`：`RawChange`
//! - `changes`：`Changes`
//! - `block`：`Block`

mod block;
mod changes;
mod raw_change;

pub use block::{BeijingBlock, Block};
pub use changes::Changes;
pub use raw_change::RawChange;

// ============================================================
// 错误类型
// ============================================================

/// 合并错误
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeError {
    /// 不连续（self.end != next.id）
    NotContinuous {
        expected: i64,
        got: i64,
    },
}

impl std::fmt::Display for MergeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotContinuous { expected, got } => {
                write!(f, "not continuous: expected id={}, got id={}", expected, got)
            }
        }
    }
}

impl std::error::Error for MergeError {}

/// 推进错误
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvanceError {
    /// 非单调推进
    NotMonotonic {
        current: i64,
        got: i64,
    },
}

impl std::fmt::Display for AdvanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotMonotonic { current, got } => {
                write!(f, "not monotonic: current={}, got={}", current, got)
            }
        }
    }
}

impl std::error::Error for AdvanceError {}