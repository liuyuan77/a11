//! a11 领域模型（移植自 bridge 内核）。
//!
//! 分层：
//! - `primitives`：自有基元 Rgba8 / SignalStatus / Marked
//! - `id`       ：IdKind + i64 位编码 Id + TimeId 生成器的重导出层（真源 crates.io `a11-id`）
//! - 时间类型直接来自 const-time，由 crate 根重导出（`crate::DateTime` 等）
//! - `principal`：User / Group / Terminal / Relation / RelationSet
//! - `resource` ：Resource / ResourceKind（资源类型是数据）
//! - `sync`     ：Delta / RawChange（区间增量同步）/ Flow（可循环的流转单，仿 Delta）
//! - `messages`：通讯包 ClientMsg / ServerMsg 与线上视图 DTO
//! - `identity` ：登录标识（IdCard 62 位压缩 / 手机号压缩 / 四类判别）
//! - `entities` ：Message + 实体聚合别名

pub mod primitives;
pub mod change_op;
pub mod id;
pub mod principal;
pub mod resource;
pub mod sync;
pub mod messages;
pub mod identity;
pub mod entities;

pub use primitives::{Marked, MarkedStr, Rgba8, SignalStatus};

// 内容层的操作语义（增/改/删/标记），不属于同步机制
pub use change_op::ChangeOp;

pub use id::{
    SystemId, SystemTimeId, DEPARTMENT_ROOT_ID, Id, IdKind, TimeId, is_department_root,
};

// 时间类型直连 const-time：由 crate 根重导出（白名单），这里转发旧路径 a11::model::*。
// SystemDateTime / SystemTimeRange 是 const-time Default* 的兼容别名。
pub use crate::{
    DateTime, DefaultDateTime as SystemDateTime, DefaultTimeRange as SystemTimeRange, Duration,
    Period, TimeRange, Timezone, UtcDateTime,
};

pub use principal::{
    SystemGroup, SystemRelation, SystemRelationSet, SystemUser, Terminal, Group, Relation,
    RelationKind, RelationSet, User,
};

pub use resource::{
    fixed_resource_id, Resource, ResourceKind, RESOURCE_ID_HR, RESOURCE_ID_IDENTITY,
    RESOURCE_ID_INFO, RESOURCE_ID_IT, RESOURCE_ID_LOCAL_LLM, RESOURCE_ID_SCHEDULE,
    RESOURCE_ID_SERVER_LLM,
};

pub use sync::{normalize_changes, Delta, Flow, RawChange};

pub use messages::{
    ClientMsg, DepartmentView, DeviceInfo, DeviceUserView, DispatchView, FlowReturnView, FlowView,
    IdCardRecord, ImportSkipped, ImportUser, LlmChatMessageView, LlmDeviceView, MdFileView,
    MigrationView, PluginPackageView,
    PluginVersion, ResourceTypeView, ResourceView, ServerMsg, UserView,
};
// 身份内核：身份证 i64 压缩 + 企业邮箱完整地址规范化
pub use identity::{normalize_enterprise_email, valid_card, IdCard, HUMAN_THRESHOLD};
// 兼容别名：既有 server/client 仍以 UserInfo 指代线上用户视图
pub use messages::UserView as UserInfo;
pub use entities::{
    block_id_from_wire, block_id_to_wire, id_string, parse_id, payload_to_wire, Message,
    NoticeMeta, ServerConversation,
};
