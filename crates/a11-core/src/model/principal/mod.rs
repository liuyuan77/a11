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

pub use group::{Group, BeijingGroup};
pub use relation::{Relation, BeijingRelation, RelationKind};
pub use user::{User, BeijingUser};
pub use relation_set::{RelationSet, BeijingRelationSet};
pub use terminal::{Terminal, BeijingTerminal};

/// 旧内核 sync 模块以 `crate::principal::ResourceId` 引用，这里从 resource 重导出。
pub use crate::resource::ResourceId;
