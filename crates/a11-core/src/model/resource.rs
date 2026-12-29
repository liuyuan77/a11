//! 资源体系
//!
//! 遵循旧内核设计：**资源类型是数据，不是枚举**。
//! `ResourceKind` 是一条元数据记录（id 的 kind = 0x0003），新增类型只插记录、不改代码；
//! 类型级权限作用于 ResourceKind，实例级权限作用于 Resource。

use serde::{Deserialize, Serialize};

use crate::id::{Id, IdKind};
use crate::{DefaultId, DefaultTimeId};

// ============================================================
// 固定资源锚点 ID（包级 resource_id，2026-12-15 增量库合并定稿）
// ============================================================
//
// 信息中心 / 资源调度中心 / 人事 / IT / 服务器定制大模型各分配一个固定 ID，
// kind = Resource(0x0002)、time = 1/2/3/4/5。它们是这几份「广义资源」在上层
// 归属 / 分发 / 接收比对中的真源：增量自带 resource_id = 「这是谁的货」，
// 与 resources.owner_id（拥有者，随移交变）是两个维度。
// int 编码 = (0x0002 << 48) | time。
//
// 2026-12-15 编号重排（配合 a11_chain.db 四链合并为单表 deltas、重新开天）：
// info=1、schedule=2、hr=3、it=4。旧编号 1=identity、2=it 已废弃——旧链库
// 归档保留、不迁移，新库空启动按本表写入。
//
// 2026-12-28 新增锚点 5：服务器定制大模型。与客户端按 device_id.time_bits()
// 派生的 service_res_id 来源不同，专用于 A11服务侧按需拉起的大模型会话
// （复用 chat_message 流程单承载问答，记忆归客户端）。

/// 固定资源锚点：高位 = Resource kind(0x0002)，低位 = 序号。
///
/// 这几份系统资源没有建立时间，低位是固定序号（1/2/3/4/5），不按时区解读。
pub const fn fixed_resource_id(time: i64) -> Id {
    Id::from_raw(((IdKind::Resource as i64) << 48) | time)
}

/// 信息中心固定资源 ID（序号 = 1，新增）。
pub const RESOURCE_ID_INFO: Id = fixed_resource_id(1);
/// 资源调度中心固定资源 ID（序号 = 2，原 identity）。
pub const RESOURCE_ID_SCHEDULE: Id = fixed_resource_id(2);
/// 人事资源库固定资源 ID（序号 = 3）。
pub const RESOURCE_ID_HR: Id = fixed_resource_id(3);
/// IT 资源库固定资源 ID（序号 = 4，旧值 2 已废弃）。
pub const RESOURCE_ID_IT: Id = fixed_resource_id(4);
/// 服务器定制大模型固定资源 ID（序号 = 5，2026-12-28 定调）。
///
/// 与客户端 `TimeId::from_id(device_id).to_id(IdKind::Resource)` 派生出的
/// `service_res_id` 分开：服务器侧定制模型专用，前端设备聊天界面用它作
/// 会话目标，问答复用 `chat_message` 流程单，记忆仍归客户端本地库。
pub const RESOURCE_ID_SERVER_LLM: Id = fixed_resource_id(5);
/// 大模型资源类型锚点（time = `RESOURCE_TYPE_LLM = 6`，kind = Resource(0x0002)）。
///
/// 2026-12-29 定调：「大模型是否安装」不是 IT 源库属性，而是用户对软件配置的决定；
/// 中心库 `terminals.llm_option` 存 `0`（无/默认）或本 ID（已配置大模型）。
/// 与锚点 1~5 同域不重复（1=info / 2=schedule / 3=hr / 4=it / 5=server_llm）；
/// 本 ID 亦为 `semantic_model::plugin_resource_dir_name()` 的大模型插件目录名，天然一致。
/// 低位是固定序号，不按时区解读。
pub const RESOURCE_ID_LOCAL_LLM: Id =
    fixed_resource_id(crate::semantic_model::RESOURCE_TYPE_LLM);

/// 兼容别名：资源调度中心锚点（见 [`RESOURCE_ID_SCHEDULE`]）。
/// 保留此名只减小调用面改动；新代码一律用 `RESOURCE_ID_SCHEDULE`。
pub const RESOURCE_ID_IDENTITY: Id = RESOURCE_ID_SCHEDULE;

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
    fn test_resource_id_is_plain_id_with_resource_kind() {
        let raw = ((IdKind::Resource as i64) << 48) | 100;
        let rid = Id::from_raw(raw);
        assert_eq!(rid.as_i64(), raw);
        assert_eq!(rid.kind(), Some(IdKind::Resource));
    }

    #[test]
    fn test_resource_kind_is_data() {
        let k = ResourceKind::new(1, "通讯录", "json");
        assert_eq!(k.id.kind(), Some(IdKind::ResourceKind));
        assert_eq!(k.name, "通讯录");
    }

    /// 2026-12-29 定调：大模型资源类型锚点 = Resource kind + time=6，与 1~5 锚点及插件目录名一致无重号。
    #[test]
    fn local_llm_anchor_uses_free_resource_time_slot() {
        assert_eq!(RESOURCE_ID_LOCAL_LLM.as_i64(), 562949953421318);
        assert_eq!(RESOURCE_ID_LOCAL_LLM.kind(), Some(IdKind::Resource));
        assert_eq!(RESOURCE_ID_LOCAL_LLM.time_bits(), crate::semantic_model::RESOURCE_TYPE_LLM);
        let anchors = [
            RESOURCE_ID_INFO,
            RESOURCE_ID_SCHEDULE,
            RESOURCE_ID_HR,
            RESOURCE_ID_IT,
            RESOURCE_ID_SERVER_LLM,
        ];
        for a in anchors {
            assert_ne!(a, RESOURCE_ID_LOCAL_LLM);
            assert_ne!(a.time_bits(), RESOURCE_ID_LOCAL_LLM.time_bits());
        }
        assert_eq!(crate::semantic_model::plugin_resource_dir_name(), "562949953421318");
    }

    /// Terminal:11（盘古本机设备锚点）与 User:11（PANGU 账号）同号不同 kind，不串身份。
    #[test]
    fn pangu_terminal_anchor_is_distinct_from_pangu_user() {
        let tid = Id::from_raw(crate::terminal::TERMINAL_ID_PANGU);
        assert_eq!(crate::terminal::TERMINAL_ID_PANGU, 281474976710667);
        assert_eq!(tid.kind(), Some(IdKind::Terminal));
        assert_eq!(tid.time_bits(), 11);
        assert!(!tid.is_user());
        assert!(!tid.is_pangu());
        assert_ne!(tid, Id::from_raw(11));
        assert_ne!(tid, Id::from_raw(crate::terminal::TERMINAL_FALLBACK_ID));
    }
}
