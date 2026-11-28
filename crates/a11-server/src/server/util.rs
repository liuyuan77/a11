//! 薄壳：通用工具已下沉到 hongmeng（a11-core::util），这里 re-export 保持
//! `crate::util::xxx` 的既有调用点零改动。

pub(crate) use a11::util::*;
