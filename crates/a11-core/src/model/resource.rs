//! 资源体系
//!
//! 遵循旧内核设计：**资源类型是数据，不是枚举**。
//! `ResourceKind` 是一条元数据记录（id 的 kind = 0x0003），新增类型只插记录、不改代码；
//! 类型级权限作用于 ResourceKind，实例级权限作用于 Resource。

use serde::{Deserialize, Serialize};

use crate::id::{Id, IdKind};
use crate::{DefaultId, DefaultTimeId};

/// 资源统一标识：包装完整 [`Id`]，供 sync::RawChange 使用。
///
/// 恒为正、只作资源标识；增删语义由 [`ChangeOp`](crate::model::ChangeOp) 表达，
/// 不再用负数编码删除标记。时区固定为默认：一般资源的低位是建立时间；
/// 固定锚点（见下）低位是序号，不占时间语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ResourceId {
    pub id: Id,
}

impl ResourceId {
    pub const fn new(id: Id) -> Self {
        Self { id }
    }

    pub const fn as_i64(&self) -> i64 {
        self.id.as_i64()
    }
}

impl From<Id> for ResourceId {
    fn from(id: Id) -> Self {
        Self::new(id)
    }
}

/// 默认时区下的资源标识（`Default*` 家族成员）。
pub type DefaultResourceId = ResourceId;

// ============================================================
// 固定资源锚点 ID（包级 resource_id，2026-12-15 增量库合并定稿）
// ============================================================
//
// 信息中心 / 资源调度中心（原身份库）/ 人事 / IT 各分配一个固定 ID，
// kind = Resource(0x0002)、time = 1/2/3/4。它们是这几份「广义资源」在上层
// 归属 / 分发 / 接收比对中的真源：增量自带 resource_id = 「这是谁的货」，
// 与 resources.owner_id（拥有者，随移交变）是两个维度。
// int 编码 = (0x0002 << 48) | time。
//
// 2026-12-15 编号重排（配合 a11_chain.db 四链合并为单表 deltas、重新开天）：
// info=1、schedule=2、hr=3、it=4。旧编号 1=identity、2=it 已废弃——旧链库
// 归档保留、不迁移，新库空启动按本表写入。

/// 固定资源锚点：高位 = Resource kind(0x0002)，低位 = 序号。
///
/// 这几份系统资源没有建立时间，低位是固定序号（1/2/3/4），不按时区解读。
pub const fn fixed_resource_id(time: i64) -> DefaultResourceId {
    DefaultResourceId::new(DefaultId::from_raw(((IdKind::Resource as i64) << 48) | time))
}

/// 信息中心固定资源 ID（序号 = 1，新增）。
pub const RESOURCE_ID_INFO: DefaultResourceId = fixed_resource_id(1);
/// 资源调度中心固定资源 ID（序号 = 2，原身份库 identity）。
pub const RESOURCE_ID_SCHEDULE: DefaultResourceId = fixed_resource_id(2);
/// 人事资源库固定资源 ID（序号 = 3）。
pub const RESOURCE_ID_HR: DefaultResourceId = fixed_resource_id(3);
/// IT 资源库固定资源 ID（序号 = 4，旧值 2 已废弃）。
pub const RESOURCE_ID_IT: DefaultResourceId = fixed_resource_id(4);

/// 兼容别名：原「身份库」锚点即现资源调度中心（见 [`RESOURCE_ID_SCHEDULE`]）。
/// 保留此名只减小调用面改动；新代码一律用 `RESOURCE_ID_SCHEDULE`。
pub const RESOURCE_ID_IDENTITY: DefaultResourceId = RESOURCE_ID_SCHEDULE;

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
    /// 数据负载（格式由 ResourceKind.decoder 决定）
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
    fn test_resource_id_wraps_full_id() {
        let raw = ((IdKind::Resource as i64) << 48) | 100;
        let rid = DefaultResourceId::new(DefaultId::from_raw(raw));
        assert_eq!(rid.as_i64(), raw);
        assert_eq!(rid.id.kind(), Some(IdKind::Resource));
    }

    #[test]
    fn test_resource_kind_is_data() {
        let k = ResourceKind::new(1, "通讯录", "json");
        assert_eq!(k.id.kind(), Some(IdKind::ResourceKind));
        assert_eq!(k.name, "通讯录");
    }
}
