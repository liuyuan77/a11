//! 数据块
//!
//! 模块入口：声明子模块，re-export 核心类型，定义公共错误类型。
//!
//! # 变更语义（显式 `ChangeOp`）
//!
//! `resource`（id）恒为正、只作资源标识；操作由 `crate::model::ChangeOp` 字段给出
//!（操作枚举属内容语义，定义在 `model/change_op.rs`，不在本同步模块）：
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
//! - `raw_change`：`RawChange`（变更原子）+ `normalize_changes` 集合工具
//! - `delta`：顶层增量包 [`Delta`]（区间 + 归属 + 不透明字节载荷）
//! - `web_delta`：Web 版增量包 [`WebDelta`]（领域 Delta ↔ Web JSON 的形状与转换；Delta 的自定义 serde 委托它完成）
//!
//! 载荷编解码直接用 serde：`Delta::from_value` / `into_value` 泛型约束是
//! `Serialize` / `DeserializeOwned`，**serde 的 trait 就是接口**，不自造编解码 trait。
//! 变更项集合直接用 `Vec<RawChange>`（serde 为裸数组），无专用包装类型；
//! `Delta` 不认识 `RawChange`，结构化视图由调用方显式 `into_value::<Vec<RawChange>>()` 取得。

mod delta;
mod raw_change;
mod web_delta;

pub use delta::{Delta, SystemDelta};
pub use raw_change::{normalize_changes, RawChange, ROW_ID_KEY};
pub use web_delta::WebDelta;