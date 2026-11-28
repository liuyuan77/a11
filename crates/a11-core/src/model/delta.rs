//! 通讯包（ClientMsg / ServerMsg）
//!
//! 严格保持既有 JSON 行协议：请求带 `cmd`，响应带 `evt`，字段名 snake_case。
//! 身份字段（id / user_id / member_ids / conv_id）在线上用十进制字符串承载，
//! 在服务端收发边界转换为领域 `Id<i64>`（见 entities::parse_id）。

use serde::{Deserialize, Serialize};

use super::entities::{Message, ServerConversation, WireBlock};

/// 线上用户视图（保留 username / role / online 以兼容前端登录与权限展示）。
///
/// `name` / `dept` / `phone` 是企业通讯录字段（花名册导入时写入）：
/// - `username` 是登录名（手机号优先），**不是展示名**；界面一律用 `name` 展示。
/// - `dept` 是多级部门路径，用 " / " 分隔，如「设计部 / 设计一所 / 结构组」。
/// 企业通讯录字段带 serde default，兼容旧库 / 旧客户端的空缺。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserView {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub dept: String,
    #[serde(default)]
    pub phone: String,
    /// 企业邮箱完整地址（花名册 K 列，如 wanglei2@edri.cn），也是四类登录标识之一
    #[serde(default)]
    pub email: String,
    pub role: String,
    pub online: bool,
}

/// 身份证查询结果行（工号关联，仅人事资源接口返回）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdCardRecord {
    pub id: String,
    pub name: String,
    pub card: String,
}

/// 花名册导入行（仅 pangu 本地初始化工具使用；与网页版无关）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportUser {
    pub name: String,
    pub phone: String,
    pub id_card: String,
    pub dept: String,
    /// 花名册 K 列：企业邮箱完整地址（服务端按规则规范化后入库）
    #[serde(default)]
    pub email: String,
    /// 推导出的登录名（仅作兼容展示，真正标识用户的是工号 id）
    pub username: String,
    /// 推导出的初始密码
    pub password: String,
    /// 解析警告（为空表示可正常导入）
    #[serde(default)]
    pub warning: String,
}

/// 未导入行（pangu 批量导入宁少勿错落选，供人工单人录入对照）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSkipped {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub phone: String,
    #[serde(default)]
    pub dept: String,
    pub reason: String,
}

/// 客户端 -> 服务端
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ClientMsg {
    Register {
        username: String,
        password: String,
    },
    Login {
        username: String,
        password: String,
    },
    Logout,
    /// 页面刷新后凭现有会话恢复登录态：已登录则重发 Ready，否则静默拒绝。
    /// 不影响会话绑定，也不产生新的登录审计。
    Resume,
    /// 修改自己的密码（须提供当前密码；改完清除首登强制改密标志）
    ChangePassword {
        old_password: String,
        new_password: String,
    },
    ListUsers,
    ListConversations,
    /// 创建会话：member_ids 为除自己外的成员。2 人总成员即私聊（若已存在则复用）。
    CreateConversation {
        name: String,
        member_ids: Vec<String>,
    },
    SendMessage {
        conv_id: String,
        content: String,
    },
    /// 分页拉取会话历史：before 为游标（消息 id 十进制串，空表示从最新开始）。
    ListMessages {
        conv_id: String,
        before: String,
        limit: usize,
    },
    /// 增量拉取变更块：since 为上次块终点（空表示从 0 开始）。
    PullBlocks {
        since: String,
        limit: usize,
    },
    /// admin 修改用户角色（user / admin / hr，2026-11-28 起新增人事角色）
    SetRole {
        user_id: String,
        role: String,
    },
    /// 身份证查询（仅 admin / hr）：敏感数据独立资源，不在全员快照里
    IdCardQuery {},
    /// 单人录入（仅 admin）：一个人一个人新建，走 enroll 严格校验 + 库内查重。
    /// 花名册批量导入只属于 pangu 本地工具，网页端没有 Excel 导入入口。
    CreateUser {
        name: String,
        #[serde(default)]
        dept: String,
        phone: String,
        email: String,
        #[serde(default)]
        id_card: String,
    },
    /// 设备握手（nvwa Rust 直连，设备线①）：上报资产指纹，服务端跑认定状态机。
    /// 免登录、免 Cookie；machine_guid 为空或 nil 时回落兜底设备 Terminal:0。
    /// 锚点：machine_guid / system_uuid / device_sn / cpu / macs / disk_serials；
    /// 核对字段与显示器（monitors）只记审计与统计，不参与认定（用户 2026-11-28 定调）。
    DeviceHello {
        machine_guid: String,
        system_uuid: String,
        device_sn: String,
        cpu: String,
        #[serde(default)]
        macs: Vec<String>,
        #[serde(default)]
        disk_serials: Vec<String>,
        #[serde(default)]
        brand_model: String,
        #[serde(default)]
        device_kind: String,
        #[serde(default)]
        memory: String,
        #[serde(default)]
        gpu: String,
        #[serde(default)]
        disk_capacity: String,
        #[serde(default)]
        os_version: String,
        #[serde(default)]
        os_install_time: String,
        #[serde(default)]
        monitors: String,
    },
}

/// 服务端 -> 客户端
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "evt", rename_all = "snake_case")]
pub enum ServerMsg {
    /// 登录/注册成功，携带初始快照
    Ready {
        me: UserView,
        users: Vec<UserView>,
        conversations: Vec<ServerConversation>,
        /// PANGU 登录且服务端仅 PANGU 一个用户时为 true：网页跳转单人信息录入界面
        #[serde(default)]
        needs_enroll: bool,
        /// 首次登录必须改密（创世账号初始密码公开）：前端应弹出不可跳过的改密框
        #[serde(default)]
        must_change_password: bool,
    },
    Ok {
        message: String,
    },
    Error {
        message: String,
    },
    Users {
        users: Vec<UserView>,
    },
    Conversations {
        conversations: Vec<ServerConversation>,
    },
    ConversationCreated {
        conversation: ServerConversation,
    },
    Message {
        message: Message,
    },
    /// 会话历史的一页（按 id 倒序）
    Messages {
        conv_id: String,
        messages: Vec<Message>,
        has_more: bool,
    },
    /// 变更块批次（按区间单调递增）
    Blocks {
        blocks: Vec<WireBlock>,
        has_more: bool,
    },
    /// 单人录入完成：回传新建用户（含工号 id）与初始密码，供录入人线下转交。
    /// 身份证不进此结构（独立敏感资源，仅 admin/hr 经 id_card_query 查阅）。
    UserCreated {
        user: UserView,
        initial_password: String,
        #[serde(default)]
        warning: String,
    },
    /// 登录时补发的离线消息批次结束标记
    OfflineDelivered {
        count: usize,
    },
    /// 身份证查询结果（仅 admin / hr 可获取；card 为解压后的 18 位号码）
    IdCards {
        items: Vec<IdCardRecord>,
    },
    /// 设备握手确认（设备线①）：terminal_id 为设备记录 id（兜底 = Terminal:0）。
    /// status：builtin / pending（新设备，兜底权限）/ confirmed（已认定，可离线）；
    /// review = true 表示同机待核实（MachineGuid 变了但硬件锚点吻合，重装系统），
    /// 权限不衰减（用户定调：异常不自动断权，处理权在 IT）。
    DeviceAck {
        terminal_id: String,
        status: String,
        #[serde(default)]
        review: bool,
        #[serde(default)]
        offline_allowed: bool,
    },
}

pub use UserView as UserInfo;
