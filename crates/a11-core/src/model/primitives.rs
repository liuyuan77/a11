//! 自有基元（Primitives）：颜色与信号状态。
//!
//! 排它原则：领域层只用自有类型，不向外暴露第三方库类型。
//! 原始实现位于旧 bridge 的 color.rs / signal.rs，这里合并为一个基元模块。

include!("color.rs");
include!("signal.rs");
