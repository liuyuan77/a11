//! 资源体系
//!
//! 遵循旧内核设计：**资源类型是数据，不是枚举**。
//! `ResourceKind` 是一条元数据记录（id 的 kind = 0x0003），新增类型只插记录、不改代码；
//! 类型级权限作用于 ResourceKind，实例级权限作用于 Resource。

use serde::{Deserialize, Serialize};

use crate::id::{Id, IdKind, TimeId};

/// 资源统一标识：包装 TimeId，供 sync::RawChange 使用。
///
/// - 正数：正常资源（新增 / 修改，由与 Block.id 比较决定）
/// - 负数：删除标记（`-ID`，绝对值为资源时间）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId {
    pub time_id: TimeId<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
}

impl ResourceId {
    pub const fn new(time_id: TimeId<{ crate::system::SYSTEM_TZ_OFFSET_MS }>) -> Self {
        Self { time_id }
    }

    pub const fn as_i64(&self) -> i64 {
        self.time_id.as_i64()
    }

    pub const fn is_delete(&self) -> bool {
        self.time_id.is_delete()
    }

    pub const fn abs(&self) -> i64 {
        self.time_id.abs()
    }
}

impl From<TimeId<{ crate::system::SYSTEM_TZ_OFFSET_MS }>> for ResourceId {
    fn from(t: TimeId<{ crate::system::SYSTEM_TZ_OFFSET_MS }>) -> Self {
        Self::new(t)
    }
}

/// 资源类型定义（元数据记录，非枚举）。
///
/// 新增一种资源类型 = 插入一条 ResourceKind 记录，不改代码、不重新编译。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceKind {
    /// 主键（kind = ResourceKind）
    pub id: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
    /// 类型名（如「通讯录」「请假流程」「文档」）
    pub name: String,
    /// 解码器标识（决定 payload 如何解释）
    pub decoder: String,
}

impl ResourceKind {
    pub fn new(
        time: i64,
        name: impl Into<String>,
        decoder: impl Into<String>,
    ) -> Self {
        Self {
            id: TimeId::<{ crate::system::SYSTEM_TZ_OFFSET_MS }>::new(time).to_id(IdKind::ResourceKind),
            name: name.into(),
            decoder: decoder.into(),
        }
    }
}

/// 资源实例（具体的一份数据）。
///
/// - 类型通过 `kind_id` 指向 ResourceKind
/// - 归属通过 `parent_id`（组或用户）表达
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resource {
    /// 主键（kind = Resource）
    pub id: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
    /// 资源类型定义的 id
    pub kind_id: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
    /// 归属（组或用户），缺省表示顶层
    pub parent_id: Option<Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>>,
    /// 数据载荷（格式由 ResourceKind.decoder 决定）
    pub payload: Vec<u8>,
}

impl Resource {
    pub fn new(
        id: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
        kind_id: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            id,
            kind_id,
            parent_id: None,
            payload,
        }
    }

    pub fn owned_by(mut self, parent: Id<{ crate::system::SYSTEM_TZ_OFFSET_MS }>) -> Self {
        self.parent_id = Some(parent);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resource_id_delete() {
        let rid = ResourceId::new(TimeId::<{ crate::system::SYSTEM_TZ_OFFSET_MS }>::new(100));
        assert!(!rid.is_delete());
        assert_eq!(rid.abs(), 100);
        let del = ResourceId::new(rid.time_id.to_delete());
        assert!(del.is_delete());
        assert_eq!(del.abs(), 100);
    }

    #[test]
    fn test_resource_kind_is_data() {
        let k = ResourceKind::new(1, "通讯录", "json");
        assert_eq!(k.id.kind(), Some(IdKind::ResourceKind));
        assert_eq!(k.name, "通讯录");
    }
}
