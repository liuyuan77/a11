//! 薄壳：数据库层已下沉到 hongmeng（a11-core::db），这里 re-export 保持
//! `crate::db::xxx` 的既有调用点零改动。A11服务只用 open_db（打开既有库）；
//! 建库 / 创世种子只在盘古工具的 create_db_at 路径。

pub(crate) use a11::db::*;
