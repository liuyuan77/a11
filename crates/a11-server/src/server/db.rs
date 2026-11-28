//! 薄壳：数据库层已下沉到 hongmeng（a11-core::db），这里 re-export 保持
//! `crate::db::xxx` 的既有调用点零改动。建库 / 迁移 / 创世种子都在 core。

pub(crate) use a11::db::*;
