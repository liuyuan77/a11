//! 通讯包与线上视图（ClientMsg / ServerMsg）——消息协议层
//!
//! 严格保持既有 JSON 行协议：请求带 `cmd`，响应带 `evt`，字段名 snake_case。
//! 身份字段（id / user_id / member_ids / conv_id）在线上用十进制字符串承载，
//! 在A11服务收发边界转换为领域 `Id`（见 entities::parse_id）。

use serde::{Deserialize, Serialize};

pub use a11_plugin::{PluginPackageView, PluginVersion, ResourceTypeView};

use crate::{I128, I64};

use super::entities::{Message, ServerConversation};
use super::sync::Delta;

/// 线上用户视图：登录只用工号 id，界面一律用 `name` 展示。
///
/// `name` / `phone` / `email` 是通讯录字段（人事库同步 / 项目录入）。
/// 部门不再作为 users 的文本列下发，改由 `DepartmentView` 独立下发。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserView {
    pub id: String,
    pub name: String,
    pub phone: String,
    /// 企业邮箱完整地址（可选，不查重）
    pub email: String,
    pub online: bool,
}

/// 服务器 md 文件条目（文档工具列表用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MdFileView {
    pub name: String,
    pub size: u64,
    /// 修改时间（Unix 毫秒）
    pub modified: i64,
}

/// 线上部门视图：id 与 parent_id 都是领域 id 的十进制串，走 Department kind(0x0004)。
/// 根节点 parent_id = 0x0004<<48（高位 Department、低位 time=0），不是裸 "0"。
/// members 为主部门成员工号列表（users.primary_dept），extra_members 为兼任成员（relations）；
/// kind=0 组织部门、1 会话（通讯录树只展示组织部门）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DepartmentView {
    pub id: String,
    pub name: String,
    pub parent_id: String,
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub extra_members: Vec<String>,
    #[serde(default)]
    pub kind: i64,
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
    /// 花名册 K 列：企业邮箱完整地址（A11服务按规则规范化后入库）
    #[serde(default)]
    pub email: String,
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

/// 客户端 -> A11服务
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum ClientMsg {
    /// 工号登录：id 为工号十进制串。
    ///
    /// `machine_guid`（机器 MachineGuid）是**登录的必要条件**（用户 2026-12-07 定调）：
    /// 设备身份决定「这台机器给谁用」——拥有人完整权限、被授权人只读、
    /// 未确认设备仅限提交确认。为空只允许 1 号匿名通道（collector 资产报送）。
    Login {
        id: String,
        password: String,
        #[serde(default)]
        machine_guid: I128,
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
    /// 拉取聊天增量：**一个群一份会话资源**，故游标按资源分开记。
    /// `cursors` 的 key = 会话资源 id（wire 串），value = 该资源的下一条增量起点；
    /// 空 map = 拉取当前用户所有可见会话资源从头开始。
    PullDeltas {
        #[serde(default)]
        cursors: std::collections::HashMap<String, String>,
        limit: usize,
    },
    /// 身份证查询：敏感数据独立资源，不在全员快照里
    IdCardQuery {},
    /// 单人录入：一个人一个人新建，走 enroll 严格校验 + 库内查重。
    /// 花名册批量导入只属于 pangu 本地工具，网页端没有 Excel 导入入口。
    CreateUser {
        name: String,
        phone: String,
        email: String,
        #[serde(default)]
        id_card: String,
    },
    /// 人事增量上传（拥有者 HR 用A11桌面，内部页面）：上传一个压缩后的增量。
    /// `start=0` 是全量包（A11服务清当前链转历史、以此为新起点）；
    /// 日常增量只传变化行，A11服务以链表逐包保存、不合并（§0A）。
    /// `machine_guid` 为写权凭据（写权绑唯一设备 id），A11服务校验其为拥有者设备。
    PushHrDelta {
        #[serde(default)]
        machine_guid: I128,
        delta: Delta,
    },
    /// 拉取人事增量链（读者逐项拉取 + 客户端拼接）。`since` 为空从链头开始。
    PullHrDeltas {
        since: String,
        limit: usize,
    },
    /// IT 资源增量上传（IT管理员设备）：上传一个压缩后的增量；`start=0` 为全量包。
    /// `machine_guid` 为写权凭据，与人事共用同一写权校验函数（拥有人设备）。
    PushItDelta {
        #[serde(default)]
        machine_guid: I128,
        delta: Delta,
    },
    /// 拉取 IT 资源增量链（读者逐项拉取）。`since` 为空从链头开始。
    PullItDeltas {
        since: String,
        limit: usize,
    },
    /// 拉取资源调度中心全量副本增量（服务器投影产物，全体可读）。
    PullIdentityDelta {},
    /// ===== 流程（Git 式 PR）：1 号资产工具匿名账号发"终端确认流程" =====
    /// collector / nvwa 共用本接口，只是 GUI 不同。1 号不是资源 owner——只发流程，
    /// 服务器只缓存转发、不解读不合并；IT 拥有者拉取后在其设备做三方合并。
    /// `machine_guid` 为设备线凭据（hello 登记）；`block` 为采集变更增量（原文）。
    SubmitFlow {
        #[serde(default)]
        machine_guid: I128,
        delta: Delta,
    },
    /// IT 拥有者拉取发给自己的待确认流程（只缓存、不做合并）。
    PullFlows { since: String, limit: usize },
    /// 拥有者在其设备完成三方合并后回写结果：服务器把合并增量写回 it 链、设备入库并关单。
    /// `machine_guid` 须为拥有者设备（与 push_it_block 同一写权）。
    /// `owner` 为确认时定下的设备拥有者（线上 id）；留空 = 沿用提交人（流程发起者）。
    /// 这是「IT 确认时可改拥有者」的入口——不填即默认归提交人。
    ResolveFlow {
        flow_id: String,
        #[serde(default)]
        machine_guid: I128,
        delta: Delta,
        #[serde(default)]
        owner: String,
    },
    /// ===== 资源绑定（拥有人登录后把资源绑到当前修改终端）=====
    /// 列出「我有 own 权限、尚未绑定修改终端」的资源，供登录后勾选。
    ListUnboundResources {},
    /// 把某个资源绑到当前设备（成为它的修改终端）。只能绑自己的资源、自己的设备。
    BindResource {
        resource_id: String,
        #[serde(default)]
        machine_guid: I128,
    },
    /// ===== 聊天撤回（第二轮流程：拥有人开单 → 服务器处理 → 判定 → 回起点）=====
    /// 撤回自己发的消息。服务器作为持有者按送达事实判定三种结局：
    /// 认可（无人拉到，干净撤回）/ 部分接收（已有人拉到，只能语义撤回）/
    /// 全盘否定（超时窗口已过，拒绝）。不改第一轮已发生的历史，只追加作废事实。
    RecallMessage {
        conv_id: String,
        message_id: String,
    },
    /// ===== 资源移交（双边六步，用户 2026-12-07 定调）=====
    /// 第一步「提出」：盘古选中接收人，**棒交给接收人**，资源不动、不冻结。
    /// 只有接收人受理（`AcceptMigration`）后转移条件才成立并开始冻结。
    /// 发起人必须是资源拥有者本人：盘古通道（PANGU 11 号 + 空设备）或其修改终端。
    /// `to_terminal` 留空表示由接收人受理时用其当前设备。
    ProposeMigration {
        resource_id: String,
        /// 接收人工号（线上十进制串；必须是真实用户，不能是 0/1）
        to_owner: String,
        #[serde(default)]
        to_terminal: String,
        /// 盘古通道传空；拥有者自己发起时传当前设备
        #[serde(default)]
        machine_guid: I128,
        #[serde(default)]
        note: String,
    },
    /// 接收人受理：确认接收这批资料，转移条件成立 → 冻结开始（棒交给服务器）。
    /// 判权：登录者 == 接收人，且设备属于该人名下**已确认**的终端。
    AcceptMigration {
        migration_id: String,
        #[serde(default)]
        machine_guid: I128,
    },
    /// 接收人拒收：资源一点不动，单子作废（老拥有者继续持有）。
    RejectMigration {
        migration_id: String,
        #[serde(default)]
        reason: String,
    },
    /// 第三步「封存」：老终端交最后增量。服务器先校验「已排空」（该资源无
    /// active 流程），收下后立刻第四步「快照」——把全量包交给新终端。
    SealMigration {
        migration_id: String,
        #[serde(default)]
        machine_guid: I128,
        delta: Delta,
    },
    /// 第五步「确认」：新终端报告已收到的链尾（必须达到快照终点才算收全），
    /// 收全之后才允许提交、才开通上传能力。
    ConfirmMigration {
        migration_id: String,
        #[serde(default)]
        machine_guid: I128,
        /// 该终端内容库已达的链尾 seq（线上十进制串）
        #[serde(default)]
        cursor: String,
    },
    /// 第六步「提交」：服务器改 `owner_id` / `terminal_id` 并关单放行。
    CommitMigration {
        migration_id: String,
        #[serde(default)]
        machine_guid: I128,
    },
    /// 取消移交：归属不变，回到移交前状态（移交双方或服务器可取消）。
    CancelMigration {
        migration_id: String,
        #[serde(default)]
        reason: String,
    },
    /// 复活授权：老拥有者把已封存的资源要回来（**服务器判定**，盘古通道申请）。
    /// 仅在保留期内、且新拥有者已无可用终端时才通过。
    ReviveMigration {
        resource_id: String,
        #[serde(default)]
        reason: String,
    },
    /// 列出与我相关的移交单：我提出的、我被指定接收的；盘古通道看全量。
    ListMigrations {},
    /// ===== 设备使用授权（拥有人把本机开放给他人只读使用）=====
    /// 授权某人可在**本机**登录使用：只给读，写权唯一属于拥有人、不随授权转移
    /// （用户 2026-12-07 定调）。人的读范围仍按本人权限执行，客户端不另算交集。
    /// 只允许本机拥有人发起（当前会话设备已确认且 owner == 登录人）。
    GrantDeviceUser { user_id: String },
    /// 撤销本机的使用授权（拥有人可撤；被授权人也可自行退出）。
    RevokeDeviceUser { user_id: String },
    /// 列出本机的拥有人与被授权人（本机任意登录用户可读）。
    ListDeviceUsers {},
    /// ===== 盘古定向分发（PANGU 通道）=====
    /// 盘古在本地选好一批人事/IT 内容，**指定给某个人**，打成增量上传。
    /// 服务器把增量存进对应链（只投给该人）并建一条 `content_dispatch` 流程，
    /// `holder` = 目标人——目标设备一直不出现，流程就一直挂着；出现后才下发。
    /// 仅 `PANGU（11 号）+ 无设备会话`（盘古通道）可调用，不参与设备写权校验。
    DispatchContent {
        /// 目标资源锚点 i64（hr / it 对应锚点，去 scope 后统一按 resource_id 路由）
        resource_id: i64,
        /// 目标人工号（线上十进制串；必须是真实用户，不能是 0/1/11）
        target: String,
        /// 人话摘要（流程标题 / 客户端提示用）
        #[serde(default)]
        summary: String,
        /// 增量（内容本体，客户端拿到后落本地）
        delta: Delta,
    },
    /// 目标设备上线后查自己的待接收分发（holder=我）。
    ListDispatches {},
    /// 目标设备把内容落到本地后回执：流程办结，holder 回发起人（0 号）。
    AckDispatch { flow_id: String },
    /// ===== 部门公告（一张流程单 + 同层级并行签收）=====
    /// 拥有者（实际流程发起人）向部门发公告：`dept_id` 为组织部门 id，
    /// 服务器把本层 `department_members` 解出写入 `flow_targets`（一人一行，过一个少一个），
    /// 对组成员统一下发同一份消息；`logic` 为汇聚逻辑（`any` 回 1 就过 / `all` 都过才过，缺省 `all`）。
    SendNotice {
        dept_id: String,
        content: String,
        #[serde(default)]
        logic: String,
    },
    /// 名单内成员签收：`message_id` 为完整流程 id（`owner_id:id`），从本层集合删掉自己这一行。
    AckNotice { message_id: String },
    /// 拥有者提前终结公告（离线挂单出口）：清正文并把未签名单回给拥有者。
    CloseNotice { message_id: String },
    /// 登录后拉取在途公告（离线成员上线也能看到并签收）。
    PullNotices {},
    /// 发起人上线拉取回程快照（`flow_returns`：返发起人的消息独立成表，参考 Delta 全量包）。
    PullReturns {},
    /// ===== 服务器文档（md）：网页版查看/编辑，PC 以A11桌面本地编辑器为主 =====
    /// 列出服务器 md 文件（登录可用）。
    MdList {},
    /// 读取一个 md 文件：path 为文件名（仅根目录，防穿越）。
    MdRead { path: String },
    /// 即时预览：把当前编辑内容交A11服务渲染，不落盘。
    MdRender { text: String },
    /// 保存 md 文件：path 为空表示新建；返回最终文件名。
    MdWrite { path: String, content: String },
    /// 删除 md 文件（登录可用）。
    MdDelete { path: String },
    /// ===== 资源类型清单（A11桌面按 resource_types.id 装载插件）=====
    /// 拉取A11服务全部资源类型。资源类型是数据（id 即插件号），不是内置 IdKind；
    /// 内置类型完全集成在代码里、不在此清单。登录可用。
    ListResourceTypes {},
    /// 拉取需更新的插件全量修改包（按拥有者 / 读者权限过滤）。
    /// `local` 是客户端各插件号当前版本；A11服务只回版本更高的包，供两阶段同步启用。
    PullPluginPackages { local: Vec<PluginVersion> },
    /// 设备握手（nvwa Rust 直连，设备线①）：上报资产指纹，A11服务跑认定状态机。
    /// 免登录、免 Cookie；machine_guid 为空或 nil 时回落兜底设备 Terminal:0。
    /// 锚点：machine_guid / system_uuid / cpu / macs / disk_serials；设备 SN 已取消。
    /// 核对字段与显示器（monitors）只记审计与统计，不参与认定（用户 2026-11-28 定调）。
    TerminalHello {
        /// MachineGuid：I128 位模式（线上 base64 / 缺席空串，与 Id 类型严格隔离）。
        #[serde(default)]
        machine_guid: I128,
        /// System UUID：I128 位模式（同 MachineGuid 口径）。
        #[serde(default)]
        system_uuid: I128,
        /// CPU 指纹锚点：I64 线上统一 base64（参考 Id，与 Id 类型严格隔离）。
        #[serde(default)]
        cpu: I64,
        /// CPU 完整型号（展示用，不参与认定）；旧客户端可能不上报，故 default。
        #[serde(default)]
        cpu_model: String,
        #[serde(default)]
        macs: Vec<String>,
        #[serde(default)]
        disk_serials: Vec<String>,
        #[serde(default)]
        brand_model: String,
        /// SMBIOS ChassisTypes 原始数字（库内 i64）；展示时换算笔记本/台式机。
        #[serde(default)]
        terminal_kind: i64,
        #[serde(default)]
        memory: String,
        #[serde(default)]
        gpu: String,
        /// 按盘容量用 `+` 拼接，仅用于写 `terminal_disks`，主表不保存聚合列。
        #[serde(default)]
        disk_capacity: String,
        #[serde(default)]
        os_version: String,
        #[serde(default)]
        os_install_time: String,
        #[serde(default)]
        monitors: String,
    },
    /// 客户端保存/清除语义模型插件后上报中心库 `terminals.llm_option`。
    /// `option` = "0"（无）或大模型资源类型 ID 的十进制串（`RESOURCE_ID_LOCAL_LLM`）；
    /// 服务端已启用且与客户端同机时，服务端按「一设备仅一模型」改写为 `RESOURCE_ID_SERVER_LLM`。
    ReportLlmOption { option: String },
    /// 查询中心库中已配置大模型的设备清单（大模型按钮下「设备」组的数据源）。
    ListLlmDevices,
    /// 「大模型」界面与服务端大模型对话（人↔终端，不进通讯录人对人记录）。
    ServerLlmChat { content: String },
    /// 读取「大模型」界面中当前人与服务端大模型的对话历史。
    ServerLlmHistory,
    /// 在线设备应答「同工号其它设备登录」：同意退出登录（让位）。
    AcceptTakeover { request_id: String },
    /// 在线设备应答「同工号其它设备登录」：选择「不退出」（坚持使用）。
    RejectTakeover { request_id: String },
    /// 第二台取消等待：恢复在线设备当前登录，不再倒计时踢人。
    CancelLoginWait { request_id: String },
}

/// A11服务 -> 客户端
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "evt", rename_all = "snake_case")]
pub enum ServerMsg {
    /// 登录成功，携带初始快照
    Ready {
        me: UserView,
        users: Vec<UserView>,
        departments: Vec<DepartmentView>,
        conversations: Vec<ServerConversation>,
        /// 本次登录绑定的设备上下文（1 号匿名通道为 None）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceInfo>,
        /// 服务器权威内部时间（北京毫秒，开天校时基准）；客户端据此对齐本机时钟。
        #[serde(default)]
        server_now_ms: i64,
        /// **登录人自己的可读 scope 清单**。权限分工（2026-12-07）：只管**展示 / 编辑入口**
        /// 这一段；「装载」那一段按 `device.resource_ids`（副本只 1 份、以设备为蓝本）。
        #[serde(default)]
        read_resources: Vec<i64>,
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
    /// 变更增量批次（按区间单调递增）
    Deltas {
        deltas: Vec<Delta>,
        has_more: bool,
    },
    /// 人事增量链批次（读者逐项拉取）
    HrDeltas {
        deltas: Vec<Delta>,
        has_more: bool,
        /// 本次最后一条增量的链序号（客户端落库后用它当游标）。
        /// 定向分发会跳过别人的增量，序号不连续——必须由A11服务回传，不能自己数。
        #[serde(default)]
        cursor: String,
    },
    /// 人事增量上传回执：A11服务已追加到链、未合并。
    HrDeltaPushed {
        start: String,
        next_id: String,
        count: usize,
        /// start=0 的全量包已把旧链转入历史
        archived: bool,
    },
    /// 单人录入完成：回传新建用户（含工号 id）与初始密码，供录入人线下转交。
    /// 身份证不进此结构（独立敏感资源，经 id_card_query 查阅）。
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
    /// 身份证查询结果（card 为解压后的 18 位号码）
    IdCards {
        items: Vec<IdCardRecord>,
    },
    /// 服务器 md 文件列表
    MdFiles {
        files: Vec<MdFileView>,
    },
    /// 一个 md 文件的内容：content 原文，html 为A11服务渲染并清洗后的预览。
    MdDoc {
        path: String,
        content: String,
        html: String,
    },
    /// 即时预览的渲染结果（不落盘）
    MdHtml { html: String },
    /// 设备握手确认（设备线①）：terminal_id 为设备记录 id（兜底 = Terminal:0）。
    /// status：builtin / pending（新设备，兜底权限）/ confirmed（已认定，可离线）；
    /// review = true 表示同机待核实（MachineGuid 变了但硬件锚点吻合，重装系统），
    /// 权限不衰减（用户定调：异常不自动断权，处理权在 IT）。
    TerminalAck {
        terminal_id: String,
        status: String,
        #[serde(default)]
        review: bool,
        #[serde(default)]
        offline_allowed: bool,
    },
    /// 消息上行流程闭环回执：服务器已收到 = **安全发出**（与对方是否已读无关）。
    /// `flow_id` 是该条上行的流程实例 id，供时间轴追溯。
    MessageAck {
        message_id: String,
        flow_id: String,
    },
    /// 撤回判定结果（第二轮流回到发起人）。
    /// `state`：recalled（认可，干净撤回）/ partial（部分接收）/
    /// rejected（全盘否定，超时窗口已过或无权撤回）。
    MessageRecalled {
        conv_id: String,
        message_id: String,
        state: String,
        detail: String,
    },
    /// 终端确认流程提交回执（服务器已缓存，未合并）。
    FlowSubmitted {
        flow_id: String,
        state: String,
    },
    /// 待确认流程列表（IT 拥有者拉取；每条含采集增量原文）。
    Flows {
        flows: Vec<FlowView>,
        has_more: bool,
    },
    /// 流程已由拥有者合并回写、关单。
    FlowResolved { flow_id: String },
    /// 资源类型清单（响应 ListResourceTypes）。id 即插件号，A11桌面据此装载对应插件。
    ResourceTypes { items: Vec<ResourceTypeView> },
    /// 需更新的插件包（响应 PullPluginPackages）。只含本地版本落后的包。
    PluginPackages { items: Vec<PluginPackageView> },
    /// 待绑定资源列表（拥有人登录后勾选，绑到当前设备的「资源修改终端」）。
    UnboundResources { resources: Vec<ResourceView> },
    /// 资源绑定结果：resource_id 已绑到 machine_guid。
    ResourceBound {
        resource_id: String,
        machine_guid: I128,
    },
    /// 与当前登录人相关的移交单列表（我提出 / 我被指定接收；盘古看全量）。
    Migrations { items: Vec<MigrationView> },
    /// 资源移交单的当前状态（每一步都回执，前端据此显示进度）。
    MigrationState {
        migration_id: String,
        resource_id: String,
        /// 0 proposed / 1 frozen / 2 drained / 3 sealed / 4 snapshot / 5 confirmed
        /// / 6 committed / 7 rejected / 8 expired / 9 cancelled / 10 revived
        stage: String,
        from_owner: String,
        to_owner: String,
        from_terminal: String,
        to_terminal: String,
        /// 封存保留截止（复活窗口），按系统时区格式化为 `YYYY-MM-DD HH:MM:SS`，空 = 未提交
        #[serde(default)]
        sealed_until: String,
        detail: String,
    },
    /// 本机设备使用名单（拥有人 + 被授权只读使用的人）。
    DeviceUsers {
        /// MachineGuid：I128 线上串
        machine_guid: I128,
        terminal_id: String,
        owner_id: String,
        owner_name: String,
        /// 当前登录人与本机的关系：owner / granted / pending / stranger
        my_role: String,
        users: Vec<DeviceUserView>,
    },
    /// 一条定向分发（盘古指定的内容，等着目标设备来收）。
    DispatchState { items: Vec<DispatchView> },
    /// 目标设备已落本地，流程办结。
    DispatchAcked { flow_id: String },
    /// 部门公告签收进度：每次 ack 递减后推给在线成员。`message_id` 为完整流程 id。
    NoticeAck {
        message_id: String,
        ack_pending: usize,
        ack_done: bool,
    },
    /// 回程快照批次（响应 `PullReturns`）：返发起人的消息，每个流程一条当前结果快照。
    /// 取代逐份 `NoticeReply` / `NoticeResult` 推送——发起人上线拉一份当前快照即回程。
    Returns {
        items: Vec<FlowReturnView>,
    },
    /// 中心库中已配置大模型的设备清单（大模型按钮下「设备」组）。
    LlmDevices {
        devices: Vec<LlmDeviceView>,
    },
    /// 「大模型」界面（人↔终端）的历史或本轮问答消息；不进通讯录人对人记录。
    ServerLlmMessages {
        messages: Vec<LlmChatMessageView>,
    },
    /// 在线设备收到「同工号其它设备正在登录」提示：20 秒倒计时，退出或不退出。
    /// 倒计时由服务器裁定（服务端到点自动下线），前端倒计时只作展示。
    OtherDeviceLogin {
        request_id: String,
        /// 登录发起方的设备描述（主设备 / 自有设备 / 借用设备 / 网页或未认证设备）
        from_label: String,
        /// 双方优先级（1..4，越大越高），便于界面说明裁决结果
        from_priority: u8,
        my_priority: u8,
        countdown_secs: u32,
    },
    /// 第二台登录发起方：等待在线设备下线的提示。
    LoginWaiting {
        request_id: String,
        /// 当前在线设备的描述
        target_label: String,
        countdown_secs: u32,
    },
    /// 第二台登录发起方：对方拒绝退出且优先级不低于本设备，本次登录未成功。
    /// 前端展示提示与「重新登录」按钮。
    LoginRefused {
        request_id: String,
        reason: String,
    },
    /// 在线设备会话结束（主动让位 / 倒计时到点 / 对方优先级更高强制接管）。
    /// 收到后前端退回登录页并显示原因。
    SessionEnded {
        reason: String,
    },
    /// 第二台已取消登录等待：在线设备关闭提示，维持当前登录。
    TakeoverCancelled {},
}

/// 「大模型」界面的一条消息视图（与客户端 `nvwa::llm::LlmMessage` 同形）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmChatMessageView {
    pub seq: i64,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub time_text: String,
}

/// 已安装大模型的设备视图（数据源 = 中心库 `main.terminals.llm_option`，非 IT 源库）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmDeviceView {
    /// 终端完整领域 id 的十进制串（盘古开天本机 = Terminal:11）
    pub id: String,
    /// 拥有人 id 的十进制串（盘古开天 = 11）
    pub owner: String,
    /// 拥有人显示名（join main.users）
    pub owner_name: String,
    /// 已配置的大模型资源类型 ID 十进制串（= RESOURCE_ID_LOCAL_LLM）
    pub llm_option: String,
}

/// 流程回程快照（`flow.flow_returns` 一行，参考 Delta 全量包）：
/// 全量包 `id='0'`、`next_id`=变化时刻 wire、`payload`=当前结果快照整包（业务 JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowReturnView {
    /// 链序（十进制，每次变化新全量包递增）
    pub seq: i64,
    /// 完整流程 id（`owner_id:flow_id`）
    pub flow_id: String,
    /// Delta 区间起点（全量包恒 `"0"`）
    pub id: String,
    /// Delta 区间终点（变化时刻 wire）
    pub next_id: String,
    /// 当前结果快照整包（业务 JSON，服务器不解析）
    pub payload: String,
    /// 生成时间（Unix 毫秒）
    pub created_at: i64,
}

/// 设备使用授权的一行（被授权人视角：我能只读用这台机器）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceUserView {
    /// 被授权人工号（线上十进制串）
    pub user_id: String,
    pub name: String,
    /// 固定 "read"：授权只保留读取权（写权唯一属拥有人）
    pub access: String,
    /// 授权时间（十进制串）
    pub granted_at: String,
    /// 授权人（拥有人工号）
    pub granted_by: String,
}

/// 一条定向分发（盘古指定给某人、等着目标设备来收的内容）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchView {
    /// 流程 id（十进制串）
    pub flow_id: String,
    /// 资源大类：hr / it
    pub resource_id: i64,
    /// 人话摘要
    pub summary: String,
    /// 发起人（恒为 PANGU 11 号）
    pub sender_id: String,
    /// active = 还没被目标设备收走；closed = 已落地
    pub state: String,
    /// 创建时间（十进制串）
    pub created_at: String,
}

/// 登录后绑定的设备上下文：这台机器给谁用、我用什么权限。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceInfo {
    /// MachineGuid：I128 线上串
    pub machine_guid: I128,
    /// 台账终端 id；未确认（暂存）时为预分配的 id，`role=pending`
    pub terminal_id: String,
    /// 设备归属（拥有人工号）；pending 时为提交人自荐值，可能为空
    pub owner_id: String,
    pub owner_name: String,
    /// owner（完整写权）/ granted（只读）/ pending（待 IT 确认，仅可提交确认）
    pub role: String,
    /// 是否只读（granted 与 pending 均为 true；owner 为 false）
    pub read_only: bool,
    /// **设备可读的 scope 清单**（设备拥有人可读哪些资源）——本机副本的**装载蓝本**。
    /// 权限分工（2026-12-07）：副本只 1 份、不以人为中心，装载按这份清单，
    /// 登录人自己的 `Ready.read_resources` 只管展示；两段各管一段，不合成交集。
    #[serde(default)]
    pub resource_ids: Vec<i64>,
}

/// 流程视图：一条待确认的终端采集变更（服务器缓存，原文下发）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowView {
    /// 流程 id（十进制串，TimeId 生成）
    pub id: String,
    /// 发起者工号（线上十进制串，恒为 1 号资产匿名用户）
    pub sender_id: String,
    /// 设备 machine_guid（I128 线上串）
    pub machine_guid: I128,
    /// 采集变更增量（Delta 原文，客户端自己做三方合并）
    pub delta: Delta,
    /// 基线游标：发起时的 it 链终点（拥有者据此取 ours）
    pub base: String,
    /// 创建时间（十进制串）
    pub created_at: String,
}

pub use UserView as UserInfo;

/// 待绑定资源视图：登录后勾选「哪些资源用这台设备改」。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceView {
    /// 资源 id（十进制串，kind=Resource）
    pub id: String,
    /// 资源名（如 人事资源 / IT资源 / 某个流程实例）
    pub name: String,
    /// 类型代号（res_hr / res_it / res_identity / 流程类型 code）
    pub kind: String,
    /// 当前修改终端（0 = 尚未绑定）
    pub terminal_id: String,
}

/// 一条移交单视图（发起人、接收人与当前登录人的关系一目了然）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationView {
    pub migration_id: String,
    pub resource_id: String,
    /// 资源名（如 IT资源 / 人事资源）
    pub resource_name: String,
    /// 资源类型代号（res_hr / res_it）
    pub resource_kind: String,
    pub from_owner: String,
    pub from_name: String,
    pub to_owner: String,
    pub to_name: String,
    pub from_terminal: String,
    pub to_terminal: String,
    /// proposed / frozen / drained / sealed / snapshot / confirmed / committed
    /// / rejected / expired / cancelled / revived
    pub stage: String,
    /// 封存保留截止，按系统时区格式化（`YYYY-MM-DD HH:MM:SS`），空 = 未提交
    pub sealed_until: String,
    /// 我在这一单里的身份：pangu / from / to / other
    pub my_role: String,
    pub updated_at: String,
}

