//! 权限主体体系
//!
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
