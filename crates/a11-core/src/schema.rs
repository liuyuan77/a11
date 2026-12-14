//! 数据库结构唯一真源：身份库 / 人事源库 / IT 源库 / 会话库 / 资源模型的建表 SQL。
//!
//! 所有表结构定义集中在此，任何结构变更只改本文件；建库与开库逻辑见 [`crate::db`]。
//! 历史上 full / slim 双版 schema 与重复索引定义并存于 db.rs，是"结构未定稿"的根因；
//! 本次收敛为单一真源，行为完全不变。
//!
//! - full 版（[`IDENTITY_SCHEMA`]）：terminals 25 列、monitors 在 main，兼容旧建库入口；
//! - slim 版（[`IDENTITY_SCHEMA_SLIM`]）：terminals 11 列、monitors 外迁 res，生产在用；
//! - 定稿结构以 slim 为准（见生产库实测）。

use crate::model::DEPARTMENT_ROOT_ID;

/// 身份库表结构（仅盘古建库时执行）。所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
pub const IDENTITY_SCHEMA: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT ''
         );
         -- 部门独立表：parent_id 自含层级（根节点 = Department kind 高位 + time 0），成员走 department_members。
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS department_members (
             user_id INTEGER NOT NULL,
             dept_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, dept_id)
         );
         CREATE TABLE IF NOT EXISTS terminals (
             -- 认定锚点（id 为第一锚点，其余验证 id 匹配性；机器产生、无人工干预）
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Terminal + 建档时间低 48 位）
             machine_guid BLOB NOT NULL DEFAULT x'',  -- 128 位 UUID 压 BLOB(16)
             system_uuid BLOB NOT NULL DEFAULT x'',   -- 128 位 UUID 压 BLOB(16)
             cpu INTEGER NOT NULL DEFAULT 0,          -- cpu_id = ProcessorId 的 i64 位模式
             -- 资产参数（机器采集 + 部分人工改确认，标记位见 edit_mask；不做指纹）
             cpu_model TEXT NOT NULL DEFAULT '',      -- 近似短名，人工改后定稿（edit_mask bit2），不留完整串
             brand_model TEXT NOT NULL DEFAULT '',    -- 品牌及型号（edit_mask bit5）
             terminal_kind INTEGER NOT NULL DEFAULT 0, -- SMBIOS ChassisTypes 数字，展示换算笔记本/台式机
             memory TEXT NOT NULL DEFAULT '',         -- 容量 x 条数 类型
             gpu TEXT NOT NULL DEFAULT '',            -- 简写，无独显留空
             os_version TEXT NOT NULL DEFAULT '',     -- 非 win10/11 人工填（edit_mask bit3）
             os_install_time INTEGER NOT NULL DEFAULT 0, -- 内部 i64 毫秒；主流软件抽、非主流人工（bit4）
             no INTEGER NOT NULL DEFAULT 0,           -- 序号：表格流水号，人工确认（edit_mask bit0）
             asset_no TEXT NOT NULL DEFAULT '',       -- 固定资产编号，字符（edit_mask bit1）
             department INTEGER NOT NULL DEFAULT 0,   -- 部门 id（领域 Id 原始 i64），实时当前归属
             owner INTEGER NOT NULL DEFAULT 0,        -- 用户 id（领域 Id 原始 i64），标签印「责任人」
             owner_suffix TEXT NOT NULL DEFAULT '',   -- 责任人后缀：（公用）/投标专用等
             security_level TEXT NOT NULL DEFAULT '', -- 密级：互联网/内部
             usage TEXT NOT NULL DEFAULT '',          -- 用途：办公等
             location TEXT NOT NULL DEFAULT '',       -- 放置地点
             usage_state TEXT NOT NULL DEFAULT '在用',-- 使用情况：在用/报废（资产状态，非设备身份状态）
             purchase_date INTEGER NOT NULL DEFAULT 0, -- 购机日期：内部 i64 毫秒（DateTime 内部类型）
             -- 状态与审计
             state INTEGER NOT NULL DEFAULT 0,        -- 状态位（bit0 核实异常/bit1 软件ID变化/bit2 无终端ID拦截）
             edit_mask INTEGER NOT NULL DEFAULT 0,    -- 资产字段人工「改+确认」进度位；0=全部未确认
             last_hello INTEGER NOT NULL DEFAULT 0,   -- 最近握手时间，内部 i64 毫秒
             audit TEXT NOT NULL DEFAULT '[]'         -- 事件流水 JSON（append-only，IT 核实依据）
         );
         -- 显示器：独立资产项，与主机多对 1；id 为领域 Id（kind=Monitor），asset_no 唯一。
         CREATE TABLE IF NOT EXISTS monitors (
             id INTEGER PRIMARY KEY,
             asset_no TEXT NOT NULL DEFAULT '',       -- 固定资产编号（含 /N），唯一
             brand_model TEXT NOT NULL DEFAULT '',    -- 品牌及型号
             department INTEGER NOT NULL DEFAULT 0,   -- 部门 id（领域 Id 原始 i64）
             owner INTEGER NOT NULL DEFAULT 0,        -- 用户 id（领域 Id 原始 i64）
             owner_suffix TEXT NOT NULL DEFAULT '',   -- 后缀：（公用）/投标专用
             location TEXT NOT NULL DEFAULT '',       -- 管理字段，不上标签
             usage INTEGER NOT NULL DEFAULT 1,        -- 使用情况枚举：0=未填 1=在用 2=报废
             purchase_date INTEGER NOT NULL DEFAULT 0  -- 购机日期：内部 i64 毫秒
         );
         -- MAC 地址：与主机多对 1；id 为领域 Id（kind=Mac）。
         CREATE TABLE IF NOT EXISTS terminal_macs (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,            -- 外键 → terminals.id
            mac INTEGER NOT NULL DEFAULT 0,          -- 48 位 i64 压缩值（0xAABBCCDDEEFF），显示还原 AA-BB-CC-DD-EE-FF
           net_type INTEGER NOT NULL DEFAULT 0      -- 枚举：0=有线（默认），1=无线；蓝牙不采
         );
         -- 硬盘序列号：与主机多对 1；id 为领域 Id（kind=Disk）。
         CREATE TABLE IF NOT EXISTS terminal_disks (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,            -- 外键 → terminals.id
             serial TEXT NOT NULL DEFAULT '',         -- 硬盘序列号，横杠式/下划线式存原文
            capacity TEXT NOT NULL DEFAULT '',       -- 单盘容量显示值（数值规正，如 1TB / 256GB SSD）
            disk_type INTEGER NOT NULL DEFAULT 0     -- 枚举：0=机械（默认），1=固态
         );
         -- 运行日志：盘古建库时写第一条建库审计，服务端后续日志接着写同一张表。
         -- id 为领域 Id（高 14 位日志类型 kind + 低 48 位内部时间毫秒，无独立 ts 列）。
         CREATE TABLE IF NOT EXISTS app_log (
             id INTEGER PRIMARY KEY,
             level TEXT NOT NULL,
             source TEXT NOT NULL,
             event TEXT NOT NULL DEFAULT '',
             subject TEXT NOT NULL DEFAULT '',
             detail TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX IF NOT EXISTS idx_app_log_id ON app_log(id);
         CREATE INDEX IF NOT EXISTS idx_terminals_guid ON terminals(machine_guid) WHERE length(machine_guid)=16;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_monitors_asset_no ON monitors(asset_no) WHERE asset_no<>'';
         CREATE INDEX IF NOT EXISTS idx_terminal_macs_tid ON terminal_macs(terminal_id);
         CREATE INDEX IF NOT EXISTS idx_terminal_disks_tid ON terminal_disks(terminal_id);";

/// 人事库表结构（独立 db：`a11_hr.db`，盘古先建；身份库的人/部门从中提取）。
///
/// - `users` / `departments` / `department_members`：源库自有的人员与组织表（与身份库
///   副本同构、同名），花名册直接写源库，再由盘古投影到身份库——
///   这样 `roster::write_users` / `hr_xlsx::import_hr` 的既有 SQL 无需改写；
/// - `hr_staff`：员工档案主表，一人一行，以 `user_id` 为锚（→ users.id），不另发领域 id；
/// - `hr_leave`：往年离职归档，列与 `hr_staff` 完全一致（user_id 主键）；
///   花名册主表只留当年离职者，跨年整行从 hr_staff 移到 hr_leave。
/// - `hr_contract` / `hr_position` / `hr_change` / `hr_certificate`：人事子表，id 为领域 Id
///   （kind = Contract/Position/Change/Certificate，0x000C～0x000F）。
/// - 所有日期列均为内部 i64 毫秒（const-time 的 SystemDateTime）；文本日期在导入时归一。
/// - 性别、序号、离职名单、籍贯/户籍地、身份证原文均由派生视图现场生成，不落列。
pub const HR_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS department_members (
             user_id INTEGER NOT NULL,
             dept_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, dept_id)
         );
         CREATE TABLE IF NOT EXISTS hr_staff (
             user_id INTEGER PRIMARY KEY,             -- → users.id，员工与用户一一对应
             dept_id INTEGER NOT NULL DEFAULT 0,      -- → departments.id（花名册 B/C/D 取末端）
             id_card_i64 INTEGER NOT NULL DEFAULT 0,  -- 身份证 62 位压缩值；0=未填
             ethnicity TEXT NOT NULL DEFAULT '',      -- 民族
             native_code INTEGER NOT NULL DEFAULT 0,  -- 籍贯国标 6 位码；0=未填，选择式录入
             political_status TEXT NOT NULL DEFAULT '',-- 政治面貌
             position TEXT NOT NULL DEFAULT '',       -- 职务
             major TEXT NOT NULL DEFAULT '',          -- 业务专业
             education TEXT NOT NULL DEFAULT '',      -- 最终学历
             degree TEXT NOT NULL DEFAULT '',         -- 学位
             major_studied TEXT NOT NULL DEFAULT '',  -- 所学专业
             school TEXT NOT NULL DEFAULT '',         -- 毕业学校
             schooling_years INTEGER NOT NULL DEFAULT 0, -- 学制（年）
             graduation_date INTEGER NOT NULL DEFAULT 0,  -- 毕业时间 i64 毫秒
             work_start_date INTEGER NOT NULL DEFAULT 0,  -- 参加工作时间 i64 毫秒
             hire_date INTEGER NOT NULL DEFAULT 0,        -- 进院时间 i64 毫秒
             title TEXT NOT NULL DEFAULT '',          -- 职称
             title_review_org TEXT NOT NULL DEFAULT '',-- 评审机构
             title_major TEXT NOT NULL DEFAULT '',    -- 职称专业
             title_appoint_date INTEGER NOT NULL DEFAULT 0, -- 聘任时间 i64 毫秒
             title_review_date INTEGER NOT NULL DEFAULT 0,  -- 院评时间 i64 毫秒
             title_doc TEXT NOT NULL DEFAULT '',      -- 职称聘任文件
             professional_qual TEXT NOT NULL DEFAULT '', -- 职业资格
             reg_major TEXT NOT NULL DEFAULT '',      -- 注册专业
             reg_no TEXT NOT NULL DEFAULT '',         -- 注册编号
             reg_date INTEGER NOT NULL DEFAULT 0,     -- 注册时间 i64 毫秒
             cert_destination TEXT NOT NULL DEFAULT '',-- 证书去向
             cert_use_expiry INTEGER NOT NULL DEFAULT 0, -- 使用有效期 i64 毫秒
             cert_expiry INTEGER NOT NULL DEFAULT 0,  -- 证书有效期 i64 毫秒
             job_cert TEXT NOT NULL DEFAULT '',       -- 岗位资格证书
             cert_no TEXT NOT NULL DEFAULT '',        -- 证件号
             cert_issue_date INTEGER NOT NULL DEFAULT 0, -- 发证日期 i64 毫秒
             cert_expiry_date INTEGER NOT NULL DEFAULT 0,-- 证件到期日期 i64 毫秒
             leave_time INTEGER NOT NULL DEFAULT 0,   -- 离职时间 i64 毫秒；0=在职，非0=离职
             audit TEXT NOT NULL DEFAULT '[]'         -- 变更流水 JSON（append-only）
         );
         CREATE TABLE IF NOT EXISTS hr_leave (
             user_id INTEGER PRIMARY KEY,             -- 同 hr_staff.user_id，归档不改 id
             dept_id INTEGER NOT NULL DEFAULT 0,
             id_card_i64 INTEGER NOT NULL DEFAULT 0,
             ethnicity TEXT NOT NULL DEFAULT '',
             native_code INTEGER NOT NULL DEFAULT 0,
             political_status TEXT NOT NULL DEFAULT '',
             position TEXT NOT NULL DEFAULT '',
             major TEXT NOT NULL DEFAULT '',
             education TEXT NOT NULL DEFAULT '',
             degree TEXT NOT NULL DEFAULT '',
             major_studied TEXT NOT NULL DEFAULT '',
             school TEXT NOT NULL DEFAULT '',
             schooling_years INTEGER NOT NULL DEFAULT 0,
             graduation_date INTEGER NOT NULL DEFAULT 0,
             work_start_date INTEGER NOT NULL DEFAULT 0,
             hire_date INTEGER NOT NULL DEFAULT 0,
             title TEXT NOT NULL DEFAULT '',
             title_review_org TEXT NOT NULL DEFAULT '',
             title_major TEXT NOT NULL DEFAULT '',
             title_appoint_date INTEGER NOT NULL DEFAULT 0,
             title_review_date INTEGER NOT NULL DEFAULT 0,
             title_doc TEXT NOT NULL DEFAULT '',
             professional_qual TEXT NOT NULL DEFAULT '',
             reg_major TEXT NOT NULL DEFAULT '',
             reg_no TEXT NOT NULL DEFAULT '',
             reg_date INTEGER NOT NULL DEFAULT 0,
             cert_destination TEXT NOT NULL DEFAULT '',
             cert_use_expiry INTEGER NOT NULL DEFAULT 0,
             cert_expiry INTEGER NOT NULL DEFAULT 0,
             job_cert TEXT NOT NULL DEFAULT '',
             cert_no TEXT NOT NULL DEFAULT '',
             cert_issue_date INTEGER NOT NULL DEFAULT 0,
             cert_expiry_date INTEGER NOT NULL DEFAULT 0,
             leave_time INTEGER NOT NULL DEFAULT 0,
             audit TEXT NOT NULL DEFAULT '[]'
         );
         CREATE TABLE IF NOT EXISTS hr_contract (
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Contract）
             user_id INTEGER NOT NULL,                -- → hr_staff.user_id
             staff_type INTEGER NOT NULL DEFAULT 0,   -- 0=正式，1=协议
             seq INTEGER NOT NULL DEFAULT 0,          -- 签订次序 1～6
             sign_date INTEGER NOT NULL DEFAULT 0,    -- 签订日期 i64 毫秒
             sign_date_raw TEXT NOT NULL DEFAULT '',  -- 非日期原文（无固定期限合同等）
             term_years INTEGER NOT NULL DEFAULT 0,   -- 期限（年）
             remark TEXT NOT NULL DEFAULT '',
             project TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS hr_position (
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Position）
             user_id INTEGER NOT NULL,                -- → hr_staff.user_id
             seq INTEGER NOT NULL DEFAULT 0,          -- 职位次序 1/2/3
             position TEXT NOT NULL DEFAULT '',
             start_date INTEGER NOT NULL DEFAULT 0,   -- 起任时间 i64 毫秒
             pub_doc TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS hr_change (
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Change）
             user_id INTEGER NOT NULL,                -- → hr_staff.user_id
             change_type INTEGER NOT NULL DEFAULT 0,  -- 0=入职，1=离职，2=转正
             major TEXT NOT NULL DEFAULT '',
             tech_title TEXT NOT NULL DEFAULT '',
             in_date INTEGER NOT NULL DEFAULT 0,      -- 进院时间 i64 毫秒
             change_date INTEGER NOT NULL DEFAULT 0,   -- 离院/转正时间 i64 毫秒
             id_card TEXT NOT NULL DEFAULT '',        -- 身份证号（减少人员表含此列）
             remark TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS hr_certificate (
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Certificate）
             user_id INTEGER NOT NULL,                -- → hr_staff.user_id
             title TEXT NOT NULL DEFAULT '',
             reg_cert TEXT NOT NULL DEFAULT ''        -- 注册证书，多个用 / 、 分隔存原文
         );
         CREATE INDEX IF NOT EXISTS idx_hr_staff_dept ON hr_staff(dept_id);
         CREATE INDEX IF NOT EXISTS idx_hr_staff_leave ON hr_staff(leave_time) WHERE leave_time<>0;
         CREATE INDEX IF NOT EXISTS idx_hr_contract_uid ON hr_contract(user_id);
         CREATE INDEX IF NOT EXISTS idx_hr_position_uid ON hr_position(user_id);
         CREATE INDEX IF NOT EXISTS idx_hr_change_uid ON hr_change(user_id);
         CREATE INDEX IF NOT EXISTS idx_hr_certificate_uid ON hr_certificate(user_id);";

/// 会话库表结构：groups/relations（会话与成员）+ messages（消息本体）+ msg_cursors（已读游标）。
///
/// **投递只有一个真相：`msg_cursors.last_id`**（2026-12-06 统一，删 `offline_queue`）。
/// 旧表把「推过一次」当送达（推完即删、无 ack），与游标的「拉到过」是两个定义，
/// 导致撤回判干净、下次登录却又推一遍。现在只在发送时向在线会话做实时推送，
/// 离线者登录时按游标差集补发——队列语义自动由游标表达。
///
/// 建在 ATTACH 的 `msg` 库；索引名带 `msg.` 限定，表名用未限定名由 SQLite 路由。
pub const MESSAGE_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS msg.groups (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS msg.relations (
             id INTEGER NOT NULL,
             parent INTEGER NOT NULL,
             PRIMARY KEY (id, parent)
         );
         CREATE TABLE IF NOT EXISTS msg.messages (
             id INTEGER PRIMARY KEY,
             conv_id INTEGER NOT NULL,
             sender_id INTEGER NOT NULL,
             sender_name TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at TEXT NOT NULL,
             state INTEGER NOT NULL DEFAULT 0   -- 0 正常 / 1 已编辑 / 2 已撤回（块不可变，只记作废事实）
         );
         CREATE TABLE IF NOT EXISTS msg.msg_cursors (
             user_id INTEGER NOT NULL,
             conv_id INTEGER NOT NULL,
             last_id INTEGER NOT NULL,
             updated_at INTEGER NOT NULL,
             PRIMARY KEY (user_id, conv_id)
         );
         CREATE INDEX IF NOT EXISTS msg.idx_msg_conv ON messages(conv_id, created_at);";

/// 架构定调（2026-12-14）：原独立资源管理源已并入资源调度中心（a11_center.db），
/// 资源模型表（流程/授权/资源）建在中心 main；运行日志 app_log 的运行副本亦在 main，
/// 真源迁往信息中心 a11_info.db（下一批切 SQL 前缀）。建表权始终在盘古。

/// 唯一性索引（盘古建库时创建；服务端不建索引）。
pub const INDEX_SCHEMA: &str = "
         CREATE INDEX IF NOT EXISTS idx_users_name ON users(name);
         CREATE INDEX IF NOT EXISTS idx_departments_parent ON departments(parent_id);
         CREATE INDEX IF NOT EXISTS idx_dept_members_dept ON department_members(dept_id);";

/// 瘦身版索引：与 full 版完全一致（monitors 外迁后 main 侧索引不变）。
/// 保留此别名仅为兼容既有调用点，真源只有 [`INDEX_SCHEMA`] 一处。
pub const INDEX_SCHEMA_SLIM: &str = INDEX_SCHEMA;

/// 瘦身版资源库建表（盘古建库时在 `res` schema 执行）：
/// 显示器整表外迁至此（纯资产，无认定锚点；asset_no 唯一口径不变）。
/// `terminal_macs` / `terminal_disks` 是认定锚点表（macs / disk_serials 与
/// machine_guid / system_uuid / cpu 同级），**保留在身份库**，不外迁——
/// 认定状态机须锚点库内自洽，跨库比对会把身份认定耦合到资源库可用性上。
pub const RESOURCE_SCHEMA_SLIM: &str = "
         CREATE TABLE IF NOT EXISTS res.monitors (
             id INTEGER PRIMARY KEY,
             asset_no TEXT NOT NULL DEFAULT '',
             brand_model TEXT NOT NULL DEFAULT '',
             department INTEGER NOT NULL DEFAULT 0,
             owner INTEGER NOT NULL DEFAULT 0,
             owner_suffix TEXT NOT NULL DEFAULT '',
             location TEXT NOT NULL DEFAULT '',
             usage INTEGER NOT NULL DEFAULT 1,
             purchase_date INTEGER NOT NULL DEFAULT 0
         );
         CREATE UNIQUE INDEX IF NOT EXISTS res.idx_monitors_asset_no ON monitors(asset_no) WHERE asset_no<>'';";

/// 资源模型表（建在身份库 `main`，full / slim 两版共用）。
///
/// 2026-12-06 统一：这几张表是**结构**，建表权归盘古（`init_db_at` 统一执行），
/// 服务端只校验存在性、只写数据。此前由 `flow_engine::ensure_tables` 在运行时
/// 建表，等于服务端在身份库里造结构，与「身份库结构只在盘古定义」冲突。
///
/// - `server_info`：服务器实例自身的键值（`server_id` 固化于此，重启不变）；
/// - `resource_types`：资源/流程类型（模板）。是**数据**，新增类型插一行即可，不占 IdKind；
/// - `resources`：资源本体，`owner_id` 是归属**唯一真源**（块只是搬运工，无权限概念）；
/// - `flows`：流程实例（独立 kind `0x0011`），`holder_id` 是当前唯一写权持有者；
/// - `flow_steps`：流程时间轴（每一步谁交给谁、什么动作）。
pub const RESOURCE_MODEL_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS server_info (
             k TEXT PRIMARY KEY,
             v TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS resource_types (
             id INTEGER PRIMARY KEY,
             code TEXT NOT NULL UNIQUE,
             name TEXT NOT NULL DEFAULT '',
             storage_mode INTEGER NOT NULL,      -- 1 增量（过程物）/ 2 全量（结果物，流程一律 2）
             schema_json TEXT NOT NULL DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS resources (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             kind_id INTEGER NOT NULL,           -- → resource_types.id
             parent_id INTEGER NOT NULL DEFAULT 0, -- 组 / 用户（归属层级）
             ref_id INTEGER NOT NULL DEFAULT 0,  -- 业务对象引用（会话资源 = group id）
             owner_id INTEGER NOT NULL,          -- 源头拥有者，唯一真源
             terminal_id INTEGER NOT NULL DEFAULT 0, -- 当前修改终端（0 = 取 owner 名下首个真实终端）
             state INTEGER NOT NULL,             -- 1 活跃 / 2 办结 / 3 归档
             created_at INTEGER NOT NULL,
             archived_at INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_resources_owner ON resources(owner_id);
         CREATE INDEX IF NOT EXISTS idx_resources_kind ON resources(kind_id);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_resources_ref
             ON resources(kind_id, ref_id) WHERE ref_id<>0;
         -- 资源移交单（六步协议的状态机）。id 与 flows.id 同值，一对一；
         -- 流转由 flows.holder_id 承载（老终端 → 服务器 → 新终端），本表只记阶段与载荷。
         CREATE TABLE IF NOT EXISTS resource_migrations (
             id INTEGER PRIMARY KEY,             -- = flows.id（kind = Flow 0x0011）
             resource_id INTEGER NOT NULL,       -- 被移交的资源
             from_owner INTEGER NOT NULL,        -- 移交前的拥有者
             to_owner INTEGER NOT NULL,          -- 移交后的拥有者
             from_terminal INTEGER NOT NULL DEFAULT 0, -- 移交前的修改终端
             to_terminal INTEGER NOT NULL DEFAULT 0,   -- 移交后的修改终端（受理时才定）
             -- 0待接收 1冻结 2排空 3封存 4快照 5确认 6提交完成
             -- 7被拒收 8超时未受理 9取消 10复活
             stage INTEGER NOT NULL,
             last_delta_end TEXT NOT NULL DEFAULT '',  -- 封存时最后一包的 end
             snapshot_end TEXT NOT NULL DEFAULT '',    -- 全量快照包的 end
             proposed_at INTEGER NOT NULL DEFAULT 0,   -- 提出移交（棒交给接收人）
             accepted_at INTEGER,                      -- 接收人受理（转移条件成立）
             rejected_at INTEGER,
             frozen_at INTEGER NOT NULL DEFAULT 0,
             drained_at INTEGER,
             sealed_at INTEGER,
             snapshot_at INTEGER,
             confirmed_at INTEGER,
             committed_at INTEGER,
             -- 封存不销毁：老拥有者与老终端留档，必要时由服务器判定复活
             sealed_owner INTEGER NOT NULL DEFAULT 0,
             sealed_terminal INTEGER NOT NULL DEFAULT 0,
             sealed_until INTEGER NOT NULL DEFAULT 0, -- 保留期截止（到期不再受理复活）
             revived_at INTEGER,
             revive_count INTEGER NOT NULL DEFAULT 0,
             note TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_migrations_res
             ON resource_migrations(resource_id, stage);
         CREATE TABLE IF NOT EXISTS flows (
             id INTEGER PRIMARY KEY,             -- kind = Flow（0x0011）
             type_id INTEGER NOT NULL,           -- → resource_types.id（流程模板）
             initiator_id INTEGER NOT NULL,      -- 发起者（人 / 服务器）
             holder_id INTEGER NOT NULL,         -- 当前持有者：唯一可写者（move 语义）
             resource_id INTEGER NOT NULL DEFAULT 0, -- 关联的完整资源（会话资源等）
             correlation_id INTEGER NOT NULL DEFAULT 0, -- 聚合键（群消息 = message id）
             state INTEGER NOT NULL,             -- 1 流转中 / 2 办结 / 3 打回 / 4 抛弃 / 5 全盘否定
             seq INTEGER NOT NULL DEFAULT 1,
             payload TEXT NOT NULL DEFAULT '',   -- 全量块与时序无关的载荷（流程体量小，全量传输）
             outcome TEXT NOT NULL DEFAULT '',   -- 结局说明
             created_at INTEGER NOT NULL,
             closed_at INTEGER
         );
         CREATE INDEX IF NOT EXISTS idx_flows_corr ON flows(correlation_id);
         CREATE INDEX IF NOT EXISTS idx_flows_holder ON flows(holder_id, state);
         CREATE TABLE IF NOT EXISTS flow_steps (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             flow_id INTEGER NOT NULL,
             seq INTEGER NOT NULL,
             from_holder INTEGER NOT NULL,
             to_holder INTEGER NOT NULL,
             action TEXT NOT NULL,
             note TEXT NOT NULL DEFAULT '',
             at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_flow_steps_flow ON flow_steps(flow_id, seq);
         -- 待确认设备（用户 2026-12-06 定调：IT 不确认，设备不入库）。
         -- 握手只把采集结果写进这张暂存表，id 预分配但不占 terminals；
         -- IT 确认（resolve_flow）时才把行搬进 terminals / res.terminals 并定 owner。
         CREATE TABLE IF NOT EXISTS terminal_requests (
             id INTEGER PRIMARY KEY,              -- 预分配的终端 id（kind=Terminal）
             machine_guid BLOB NOT NULL,
             system_uuid BLOB NOT NULL DEFAULT x'',
             cpu INTEGER NOT NULL DEFAULT 0,
             macs TEXT NOT NULL DEFAULT '',        -- 规范化 MAC，逗号分隔
             disks TEXT NOT NULL DEFAULT '',       -- 规范化磁盘序列号
             disk_capacity TEXT NOT NULL DEFAULT '',
             brand_model TEXT NOT NULL DEFAULT '',
             terminal_kind INTEGER NOT NULL DEFAULT 0,
             memory TEXT NOT NULL DEFAULT '',
             gpu TEXT NOT NULL DEFAULT '',
             os_version TEXT NOT NULL DEFAULT '',
             os_install_time INTEGER NOT NULL DEFAULT 0,
             submitter INTEGER NOT NULL DEFAULT 0, -- 最近一次提交人（登录 uid，0=尚未提交）
             owner_id INTEGER NOT NULL DEFAULT 0,  -- 确认时定下的归属（0=未定）
             state INTEGER NOT NULL DEFAULT 0,     -- 0 待确认 / 1 已入库 / 2 已否决
             created_at INTEGER NOT NULL,
             last_seen INTEGER NOT NULL DEFAULT 0,
             decided_at INTEGER NOT NULL DEFAULT 0,
             decided_by INTEGER NOT NULL DEFAULT 0,
             audit TEXT NOT NULL DEFAULT '[]'
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_term_req_guid
             ON terminal_requests(machine_guid);
         -- 设备使用授权（用户 2026-12-07 定调：非拥有人经拥有人授权可登录使用，
         -- 但只读——写权唯一属设备拥有人、不随授权转移）。故本表只表达「可读」。
         -- 与 resources.terminal_id（资源绑哪台机器）是两件事：这里授权的是「机器给谁用」。
         CREATE TABLE IF NOT EXISTS device_users (
             terminal_id INTEGER NOT NULL,   -- 台账终端 id（机器）
             user_id INTEGER NOT NULL,       -- 被授权人工号
             granted_by INTEGER NOT NULL,    -- 授权人（本机拥有人）
             granted_at INTEGER NOT NULL,
             state INTEGER NOT NULL DEFAULT 0 -- 0 有效 / 2 撤销
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_device_users_pk
             ON device_users(terminal_id, user_id);
         CREATE INDEX IF NOT EXISTS idx_device_users_user
             ON device_users(user_id, state);";

/// 瘦身版身份库主 schema（阶段二，须盘古重建库，不做在线迁移）。
///
/// 相对现行 `IDENTITY_SCHEMA` 的差异：
/// - `terminals` 25 列 → 11 列：保留 4 认定锚点（id/machine_guid/system_uuid/cpu）
///   + 归属（department/owner/owner_suffix）+ 状态审计（state/edit_mask/last_hello/audit）；
/// - 14 个资产参数列外迁到资源库 `res.it_assets`（列集与现行一致，由服务端
///   `api_resource` 幂等建表、IT 块投影写入；见定稿 4.3/7.2）；
/// - `monitors` 整表外迁到 `res.monitors`（见 [`RESOURCE_SCHEMA_SLIM`]）；
/// - `terminal_macs` / `terminal_disks` 保留（认定锚点表，不外迁）。
pub const IDENTITY_SCHEMA_SLIM: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT ''
         );
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS department_members (
             user_id INTEGER NOT NULL,
             dept_id INTEGER NOT NULL,
             PRIMARY KEY (user_id, dept_id)
         );
         CREATE TABLE IF NOT EXISTS terminals (
             -- 认定锚点（id 为第一锚点，其余验证 id 匹配性；机器产生、无人工干预）
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Terminal + 建档时间低 48 位）
             machine_guid BLOB NOT NULL DEFAULT x'',  -- 128 位 UUID 压 BLOB(16)
             system_uuid BLOB NOT NULL DEFAULT x'',   -- 128 位 UUID 压 BLOB(16)
             cpu INTEGER NOT NULL DEFAULT 0,          -- cpu_id = ProcessorId 的 i64 位模式
             -- 归属（不随资产外迁：owner 决定设备写权与权限归属，2026-12-05 定调）
             department INTEGER NOT NULL DEFAULT 0,   -- 部门 id（领域 Id 原始 i64），实时当前归属
             owner INTEGER NOT NULL DEFAULT 0,        -- 用户 id（领域 Id 原始 i64），标签印「责任人」
             owner_suffix TEXT NOT NULL DEFAULT '',   -- 责任人后缀：（公用）/投标专用等
             -- 状态与审计
             state INTEGER NOT NULL DEFAULT 0,        -- 状态位（bit0 核实异常/bit1 软件ID变化/bit2 无终端ID拦截）
             edit_mask INTEGER NOT NULL DEFAULT 0,    -- 资产字段人工「改+确认」进度位；0=全部未确认
             last_hello INTEGER NOT NULL DEFAULT 0,   -- 最近握手时间，内部 i64 毫秒
             audit TEXT NOT NULL DEFAULT '[]'         -- 事件流水 JSON（append-only，IT 核实依据）
         );
         -- MAC 地址：认定锚点表（与主机多对 1）；id 为领域 Id（kind=Mac）。
         CREATE TABLE IF NOT EXISTS terminal_macs (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,            -- 外键 → terminals.id
            mac INTEGER NOT NULL DEFAULT 0,          -- 48 位 i64 压缩值（0xAABBCCDDEEFF），显示还原 AA-BB-CC-DD-EE-FF
           net_type INTEGER NOT NULL DEFAULT 0      -- 枚举：0=有线（默认），1=无线；蓝牙不采
         );
         -- 硬盘序列号：认定锚点表（与主机多对 1）；id 为领域 Id（kind=Disk）。
         CREATE TABLE IF NOT EXISTS terminal_disks (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,            -- 外键 → terminals.id
             serial TEXT NOT NULL DEFAULT '',         -- 硬盘序列号，横杠式/下划线式存原文
            capacity TEXT NOT NULL DEFAULT '',       -- 单盘容量显示值（数值规正，如 1TB / 256GB SSD）
            disk_type INTEGER NOT NULL DEFAULT 0     -- 枚举：0=机械（默认），1=固态
         );
         CREATE TABLE IF NOT EXISTS app_log (
             id INTEGER PRIMARY KEY,
             level TEXT NOT NULL,
             source TEXT NOT NULL,
             event TEXT NOT NULL DEFAULT '',
             subject TEXT NOT NULL DEFAULT '',
             detail TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX IF NOT EXISTS idx_app_log_id ON app_log(id);
         CREATE INDEX IF NOT EXISTS idx_terminals_guid ON terminals(machine_guid) WHERE length(machine_guid)=16;
         CREATE INDEX IF NOT EXISTS idx_terminal_macs_tid ON terminal_macs(terminal_id);
         CREATE INDEX IF NOT EXISTS idx_terminal_disks_tid ON terminal_disks(terminal_id);";

/// IT 源库表结构（`a11_it.db`，盘古先建）：**身份库压缩前的全部字段**。
/// `terminals` 25 列（认定锚点 + 全部资产参数），`monitors` / macs / disks 为资产附表；
/// 身份库只从这些表提取 11 列锚点+归属形成瘦身副本。资源侧表（it_assets / 链 /
/// block_readers）由服务端 `api_resource` 幂等追加；`resources` / `flows` 等结构归盘古
/// （见 [`RESOURCE_MODEL_SCHEMA`]），服务端只校验与写数据。
pub const IT_SOURCE_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS terminals (
             id INTEGER PRIMARY KEY,
             machine_guid BLOB NOT NULL DEFAULT x'',
             system_uuid BLOB NOT NULL DEFAULT x'',
             cpu INTEGER NOT NULL DEFAULT 0,
             cpu_model TEXT NOT NULL DEFAULT '',
             brand_model TEXT NOT NULL DEFAULT '',
             terminal_kind INTEGER NOT NULL DEFAULT 0,
             memory TEXT NOT NULL DEFAULT '',
             gpu TEXT NOT NULL DEFAULT '',
             os_version TEXT NOT NULL DEFAULT '',
             os_install_time INTEGER NOT NULL DEFAULT 0,
             no INTEGER NOT NULL DEFAULT 0,
             asset_no TEXT NOT NULL DEFAULT '',
             department INTEGER NOT NULL DEFAULT 0,
             owner INTEGER NOT NULL DEFAULT 0,
             owner_suffix TEXT NOT NULL DEFAULT '',
             security_level TEXT NOT NULL DEFAULT '',
             usage TEXT NOT NULL DEFAULT '',
             location TEXT NOT NULL DEFAULT '',
             usage_state TEXT NOT NULL DEFAULT '在用',
             purchase_date INTEGER NOT NULL DEFAULT 0,
             state INTEGER NOT NULL DEFAULT 0,
             edit_mask INTEGER NOT NULL DEFAULT 0,
             last_hello INTEGER NOT NULL DEFAULT 0,
             audit TEXT NOT NULL DEFAULT '[]'
         );
         CREATE TABLE IF NOT EXISTS monitors (
             id INTEGER PRIMARY KEY,
             asset_no TEXT NOT NULL DEFAULT '',
             brand_model TEXT NOT NULL DEFAULT '',
             department INTEGER NOT NULL DEFAULT 0,
             owner INTEGER NOT NULL DEFAULT 0,
             owner_suffix TEXT NOT NULL DEFAULT '',
             location TEXT NOT NULL DEFAULT '',
             usage INTEGER NOT NULL DEFAULT 1,
             purchase_date INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS terminal_macs (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,
             mac INTEGER NOT NULL DEFAULT 0,
             net_type INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS terminal_disks (
             id INTEGER PRIMARY KEY,
             terminal_id INTEGER NOT NULL,
             serial TEXT NOT NULL DEFAULT '',
             capacity TEXT NOT NULL DEFAULT '',
             disk_type INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx_terminals_guid ON terminals(machine_guid) WHERE length(machine_guid)=16;
         CREATE INDEX IF NOT EXISTS idx_monitors_asset_no ON monitors(asset_no) WHERE asset_no<>'';
         CREATE INDEX IF NOT EXISTS idx_terminal_macs_tid ON terminal_macs(terminal_id);
         CREATE INDEX IF NOT EXISTS idx_terminal_disks_tid ON terminal_disks(terminal_id);";

/// 把根节点常量展开到建库 SQL（避免 schema 里出现裸 0）。
pub fn identity_schema() -> String {
    // 身份库 = 派生副本（users/departments/terminals 瘦身）；人事表已外迁人事源库。
    IDENTITY_SCHEMA.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string())
}

/// 现行建库 SQL：瘦身身份副本（terminals 11 列、无 monitors、无 hr_*）。
pub fn identity_schema_slim() -> String {
    IDENTITY_SCHEMA_SLIM.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string())
}

/// 把 CREATE 语句限定到指定 schema（附加库用）；只匹配本模块固定的 SQL 字面。
pub fn qualify_create(sql: &str, schema: &str) -> String {
    // 先处理 UNIQUE INDEX（它含 "CREATE INDEX" 之外的修饰词，须独立匹配），
    // 再处理普通 INDEX / TABLE / VIEW，避免重复替换。
    sql.replace(
        "CREATE UNIQUE INDEX IF NOT EXISTS ",
        &format!("CREATE UNIQUE INDEX IF NOT EXISTS {schema}."),
    )
    .replace(
        "CREATE INDEX IF NOT EXISTS ",
        &format!("CREATE INDEX IF NOT EXISTS {schema}."),
    )
    .replace(
        "CREATE TABLE IF NOT EXISTS ",
        &format!("CREATE TABLE IF NOT EXISTS {schema}."),
    )
    .replace(
        "CREATE VIEW IF NOT EXISTS ",
        &format!("CREATE VIEW IF NOT EXISTS {schema}."),
    )
}

/// 人事源库建库 SQL（展开根常量，限定到 `hr` schema）。
pub fn hr_schema() -> String {
    let raw = HR_SCHEMA.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string());
    qualify_create(&raw, "hr")
}

/// IT 源库建库 SQL（限定到 `res` schema，服务端以 res 别名访问）。
pub fn it_source_schema() -> String {
    qualify_create(IT_SOURCE_SCHEMA, "res")
}

// ============================================================
// 架构定调（2026-12-14）：三源 + 一中心 + 一链 + 一会话。
// - 三源：人事 a11_hr.db / IT a11_it.db / 信息中心 a11_info.db，拥有者本地保存；
// - 一中心：资源调度中心 a11_center.db（原身份库/权限中心），拥有者=服务器，
//   投影三源副本 + 资源模型（流程/授权）+ 资源—用户读取授权表；
// - 一链：a11_chain.db，三条增量链从 0 id 至今全量保存，既是同步通道也是备份数据；
// - 一会话：a11_message.db 独立。
// 第一批先建库定稿结构，中心库内 app_log 运行副本继续服务、SQL 仍读写 main，
// 行为零变化；下一批把 SQL 前缀迁到 info.、并把保存链路改为产增量包上传。
// ============================================================

/// 信息中心源库表结构（独立 db：`a11_info.db`，别名 `info`）。
///
/// `app_log` 的真源：盘古建库写第一条建库审计，服务端续写，管理口/盘古预览读。
/// id 为领域 Id（高 14 位日志类型 kind + 低 48 位时间毫秒）。
/// 与中心库内同名表结构一致（第一批为兼容运行副本，字段逐字对齐）。
pub const INFO_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS app_log (
             id INTEGER PRIMARY KEY,
             level TEXT NOT NULL,
             source TEXT NOT NULL,
             event TEXT NOT NULL DEFAULT '',
             subject TEXT NOT NULL DEFAULT '',
             detail TEXT NOT NULL DEFAULT ''
         );
         CREATE INDEX IF NOT EXISTS idx_app_log_id ON app_log(id);";

/// 兼容旧名（源码内引用），值已改为信息中心源库结构。
pub const LOG_SCHEMA: &str = INFO_SCHEMA;

/// 信息中心源库建库 SQL（限定到 `info` schema）。
pub fn info_schema() -> String {
    qualify_create(INFO_SCHEMA, "info")
}

/// 兼容旧名（源码内引用），实际限定到 `info` schema。
pub fn log_schema() -> String {
    info_schema()
}

/// 增量链库表结构（独立 db：`a11_chain.db`，别名 `chain`）。
///
/// 三条链各保存从 0 id 到现在的全部增量包：拥有者本地"保存"时产出增量包上传，
/// 服务器按到达顺序追加（id 递增即链序），读者按链 + 游标读取。
/// payload 为不透明文本（增量包序列化），与 WebDelta 的 serde 口径一致。
/// 三链结构一致，故用一份模板经 [`chain_schema`] 生成三条建表 SQL。
const CHAIN_TABLE_TEMPLATE: &str = "
         CREATE TABLE IF NOT EXISTS __CHAIN__ (
             id INTEGER PRIMARY KEY,
             kind TEXT NOT NULL DEFAULT '',
             payload TEXT NOT NULL,
             source TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS idx___CHAIN___id ON __CHAIN__(id);";

/// 增量链库建库 SQL（限定到 `chain` schema，展开三条链）。
pub fn chain_schema() -> String {
    let mut out = String::new();
    for name in ["hr_chain", "it_chain", "info_chain"] {
        out.push_str(&CHAIN_TABLE_TEMPLATE.replace("__CHAIN__", name));
        out.push('\n');
    }
    qualify_create(&out, "chain")
}
