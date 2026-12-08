//! 资源体系
//!
//! 遵循旧内核设计：**资源类型是数据，不是枚举**。
//! `ResourceKind` 是一条元数据记录（id 的 kind = 0x0003），新增类型只插记录、不改代码；
//! 类型级权限作用于 ResourceKind，实例级权限作用于 Resource。

use serde::{Deserialize, Serialize};

use crate::id::IdKind;
use crate::{DefaultId, DefaultTimeId};

/// 资源统一标识：包装 TimeId，供 sync::RawChange 使用。
///
/// - 正数：正常资源（新增 / 修改，由与 Changes.id 比较决定）
/// - 负数：删除标记（`-ID`，绝对值为资源时间）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId {
    pub time_id: DefaultTimeId,
}

impl ResourceId {
    pub const fn new(time_id: DefaultTimeId) -> Self {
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

impl From<DefaultTimeId> for ResourceId {
    fn from(t: DefaultTimeId) -> Self {
        Self::new(t)
    }
}

// ============================================================
// 三库固定资源锚点 ID（块级 resource_id，2026-12-08 定稿）
// ============================================================
//
// 身份库 / IT 资源 / 人事资源各分配一个固定 ID，kind = Resource(0x0002)、
// time = 1/2/3。它们是这三份「广义资源」在上层归属/分发/接收比对中的真源：
// 块自带 resource_id = 「这是谁的货」，与 resources.owner_id（拥有者，随移交变）
// 是两个维度。int 编码 = (0x0002 << 48) | time。

/// 固定资源锚点：高位 = Resource kind(0x0002)，低位 = time。
pub const fn fixed_resource_id(time: i64) -> ResourceId {
    ResourceId::new(DefaultTimeId::new(((IdKind::Resource as i64) << 48) | time))
}

/// 身份库固定资源 ID（time = 1）。
pub const RESOURCE_ID_IDENTITY: ResourceId = fixed_resource_id(1);
/// IT 资源库固定资源 ID（time = 2）。
pub const RESOURCE_ID_IT: ResourceId = fixed_resource_id(2);
/// 人事资源库固定资源 ID（time = 3）。
pub const RESOURCE_ID_HR: ResourceId = fixed_resource_id(3);

/// 资源类型定义（元数据记录，非枚举）。
///
/// 新增一种资源类型 = 插入一条 ResourceKind 记录，不改代码、不重新编译。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceKind {
    /// 主键（kind = ResourceKind）
    pub id: DefaultId,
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
            id: DefaultTimeId::new(time).to_id(IdKind::ResourceKind),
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
    pub id: DefaultId,
    /// 资源类型定义的 id
    pub kind_id: DefaultId,
    /// 归属（组或用户），缺省表示顶层
    pub parent_id: Option<DefaultId>,
    /// 数据载荷（格式由 ResourceKind.decoder 决定）
    pub payload: Vec<u8>,
}

impl Resource {
    pub fn new(
        id: DefaultId,
        kind_id: DefaultId,
        payload: Vec<u8>,
    ) -> Self {
        Self {
            id,
            kind_id,
            parent_id: None,
            payload,
        }
    }

    pub fn owned_by(mut self, parent: DefaultId) -> Self {
        self.parent_id = Some(parent);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resource_id_delete() {
        let rid = ResourceId::new(DefaultTimeId::new(100));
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
