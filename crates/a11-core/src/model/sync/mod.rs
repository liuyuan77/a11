//! 数据块
//!
//! 模块入口：声明子模块，re-export 核心类型，定义公共错误类型。
//!
//! # 变更语义（显式 `ChangeOp`）
//!
//! `resource`（id）恒为正、只作资源标识；操作由 [`ChangeOp`] 字段给出：
//!
//! - **Insert(1)** → 增，payload = 整行快照
//! - **Update(2)** → 改，payload = 整行快照
//! - **Delete(3)** → 删，payload 为空
//! - **Mark(4)** → 修改标记，payload = 标记数据
//!
//! 取代旧「id 正负编码删除 + 与块起点比较判增删」规则：操作与标识解耦、判定稳定，
//! 完整上传归零时不再翻转增删判定，并补上原来没有的「修改标记」一类。
//!
//! 移交（改归属）不属于内容变化，走独立接口（改 `grants`），不进 `RawChange`。
//!
//! # 文件结构
//!
//! - `change_op`：`ChangeOp` 操作枚举
//! - `raw_change`：`RawChange`
//! - `changes`：`Changes`
//! - `block`：`Block`

mod block;
mod change_op;
mod changes;
mod merge3;
mod raw_change;

pub use block::{BeijingBlock, Block};
pub use change_op::ChangeOp;
pub use changes::Changes;
pub use merge3::{merge3, MergeConflict, MergeResult};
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