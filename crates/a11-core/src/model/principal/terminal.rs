//! 设备（Terminal）主体
//!
//! 旧内核在 IdKind 里定义了 Terminal，但 principal 目录未提供实体文件，
//! 这里补齐。设备归属通过 `owner_id`（用户）表达，符合旧设计。

use serde::{Deserialize, Serialize};

use crate::id::{Id, IdKind};
use const_time::DefaultDateTime;

/// 北京时间设备
pub use crate::system::SystemTerminal;

/// 设备（终端）实体
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Terminal {
    /// 主键（kind = Terminal）
    pub id: Id,
    /// 设备名
    pub name: String,
    /// 归属用户
    pub owner_id: Id,
    /// 注册时间（内部使用，不进线上协议）
    #[serde(skip)]
    pub registered_at: DefaultDateTime,
}

impl Terminal {
    pub fn new(id: Id, name: String, owner_id: Id) -> Self {
        Self {
            id,
            name,
            owner_id,
            registered_at: DefaultDateTime::now(),
        }
    }

    pub const fn id(&self) -> Id {
        self.id
    }

    pub fn is_terminal(&self) -> bool {
        self.id.kind() == Some(IdKind::Terminal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DefaultId, DefaultTimeId};

    /// 测试辅助：用时间值构造设备 id
    fn dev_id(time: i64) -> DefaultId {
        DefaultTimeId::new(time).to_id(IdKind::Terminal)
    }

    #[test]
    fn test_terminal_kind() {
        let d = SystemTerminal::new(
            dev_id(1000),
            "PC-01".into(),
            DefaultTimeId::new(1).to_id(IdKind::User),
        );
        assert!(d.is_terminal());
        assert_eq!(d.name, "PC-01");
    }
}
