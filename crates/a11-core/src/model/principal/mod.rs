//! 权限主体体系
//!
//! - `ResourceId`：资源统一标识（sync::RawChange 依赖）
//! - `User` / `Terminal` / `Group`：主体实体
//! - `Relation`：主体间的层级边

mod group;
mod relation;
mod user;
mod relation_set;
mod terminal;

pub use group::{Group, SystemGroup};
pub use relation::{Relation, SystemRelation, RelationKind};
pub use user::{User, SystemUser};
pub use relation_set::{RelationSet, SystemRelationSet};
pub use terminal::{Terminal, SystemTerminal};

/// 旧内核 sync 模块以 `crate::principal::ResourceId` 引用，这里从 resource 重导出。
pub use crate::resource::ResourceId;
