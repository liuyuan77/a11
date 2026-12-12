//! 数据库层：身份库/消息库/资源库结构、建库（仅盘古）、开库校验（服务端）、工号登录查找。
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - **建库能力只在盘古工具**（[`create_db_at`]：建表 + 注入 PANGU + 兜底终端）；
//!   服务端只调 [`open_db`]（打开既有库并校验结构，不新建、不迁移、不注入），
//!   避免任何"服务端自动生成身份"的逻辑形成后门（2026-11-29 定调）。
//! - 单连接 ATTACH 三库：`main` = 身份库（人/部门/设备/身份证 + 运行日志 app_log），
//!   `msg` = 会话库（groups/relations/messages/msg_cursors），`res` = 资源库（当前无表，
//!   保留文件供后续资源模型落表）。盘古建库时写第一条审计，服务端日志是它的延续，
//!   两者共用 main.app_log。所有 app_log SQL 显式写 `main.` 限定，避免 SQLite 按
//!   temp→main→attached 顺序误路由到资源库。
//! - 开发初期无历史包袱：不做旧库迁移/补列，结构不符直接报错，由盘古重建。

use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OpenFlags};

use crate::model::{SystemTimeId, DEPARTMENT_ROOT_ID};

use crate::util::{hash_password, to_wire};

/// 身份库默认路径；可用环境变量 A11_DB 覆盖（便于独立测试实例）。
/// 身份库是**派生副本**：users/departments/terminals(瘦身) 从人事库与 IT 库提取生成，
/// 由盘古工具创建；服务端拥有它、可读可写副本，但源在人事库 / IT 库。
pub const DB_PATH: &str = "a11_identity.db";
/// 人事库（独立源库）：花名册人员/组织 + hr_* 档案表 + 派生视图，盘古先建。
pub const HR_DB_FILE: &str = "a11_hr.db";
/// IT 库（独立源库）：完整 terminals（压缩前全部字段）+ 资产附表 + 块链/读者表，盘古先建。
/// 服务端 `res` 别名指向本文件，资源侧既有 SQL（`res.*`）无需改写。
pub const IT_DB_FILE: &str = "a11_it.db";
/// 兼容旧常量名（源码内多处引用）；文件名已改为 IT 库。
pub const RESOURCE_DB_FILE: &str = IT_DB_FILE;
/// 会话库固定为身份库同目录 `a11_message.db`，含 groups/relations/messages/msg_cursors。
/// 会话数据与身份数据分文件：身份库不再承载任何聊天/群成员关系。
pub const MESSAGE_DB_FILE: &str = "a11_message.db";
/// 运行日志表名（建在身份库 main：盘古建表并写建库审计，服务端续写，管理口/盘古预览读）。
pub const APP_LOG_TABLE: &str = "app_log";
/// 创世种子（见 PANGU 设计文档）：只以 id 识别，只在盘古建库时注入
pub const PANGU_ID: i64 = 0;
/// 资产工具匿名用户（id=1）：资产工具上传数据的专用账号，密码固定 "1"。
/// 这是"匿名用户"的具象化——不需要真人员工身份，仅用于把本机采集数据交给 IT 确认；
/// 与 0 号（盘古，万物起源）的创世/救世写权分开（见定稿说明决定项 14）。
pub const ASSET_ANON_ID: i64 = 1;
/// 资产工具匿名用户初始密码（固定弱口令，专用于匿名上传，非个人账号）。
pub const ASSET_ANON_PASSWORD: &str = "1";

/// 身份库表结构（仅盘古建库时执行）。所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
const IDENTITY_SCHEMA: &str = "PRAGMA journal_mode=WAL;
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
const HR_SCHEMA: &str = "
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
const MESSAGE_SCHEMA: &str = "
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

/// 资源库当前无表：运行日志 `app_log` 已归位身份库 main（v3.7）。
/// 保留 `a11_resource.db` 文件与 ATTACH，供后续资源模型落表；建表权始终在盘古。

/// 唯一性索引（盘古建库时创建；服务端不建索引）。
const INDEX_SCHEMA: &str = "
         CREATE INDEX IF NOT EXISTS idx_users_name ON users(name);
         CREATE INDEX IF NOT EXISTS idx_departments_parent ON departments(parent_id);
         CREATE INDEX IF NOT EXISTS idx_dept_members_dept ON department_members(dept_id);";

/// 瘦身版索引：monitors 外迁资源库，无 main.monitors 索引。
const INDEX_SCHEMA_SLIM: &str = "
         CREATE INDEX IF NOT EXISTS idx_users_name ON users(name);
         CREATE INDEX IF NOT EXISTS idx_departments_parent ON departments(parent_id);
         CREATE INDEX IF NOT EXISTS idx_dept_members_dept ON department_members(dept_id);";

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
const IDENTITY_SCHEMA_SLIM: &str = "PRAGMA journal_mode=WAL;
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
fn identity_schema() -> String {
    // 身份库 = 派生副本（users/departments/terminals 瘦身）；人事表已外迁人事源库。
    IDENTITY_SCHEMA.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string())
}

/// 现行建库 SQL：瘦身身份副本（terminals 11 列、无 monitors、无 hr_*）。
fn identity_schema_slim() -> String {
    IDENTITY_SCHEMA_SLIM.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string())
}

/// 把 CREATE 语句限定到指定 schema（附加库用）；只匹配本模块固定的 SQL 字面。
fn qualify_create(sql: &str, schema: &str) -> String {
    sql.replace(
        "CREATE TABLE IF NOT EXISTS ",
        &format!("CREATE TABLE IF NOT EXISTS {schema}."),
    )
    .replace(
        "CREATE INDEX IF NOT EXISTS ",
        &format!("CREATE INDEX IF NOT EXISTS {schema}."),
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

/// 身份库实际路径：环境变量 `A11_DB` 优先，否则当前目录默认文件。
///
/// 管理口「身份库阅读」与 [`open_db`] 共用同一解析入口，确保页面展示的路径
/// 就是服务端真正打开的那个文件（避免两处各写一遍逻辑导致展示与实际不一致）。
pub fn identity_db_path() -> String {
    std::env::var("A11_DB").unwrap_or_else(|_| DB_PATH.to_string())
}

/// 由身份库路径推导同目录分库文件（固定文件名，不另设环境变量）。
/// 公开给管理口展示实际路径；推导规则仍只此一份。
fn sibling_db_path(identity_path: &str, file: &str) -> std::path::PathBuf {
    let p = std::path::Path::new(identity_path);
    match p.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file),
        _ => std::path::PathBuf::from(file),
    }
}

/// 会话库路径 = 身份库同目录 `a11_message.db`。
pub fn message_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, MESSAGE_DB_FILE)
}

/// IT 源库路径 = 身份库同目录 `a11_it.db`（服务端 `res` 别名指向它）。
pub fn resource_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, IT_DB_FILE)
}

/// 人事源库路径 = 身份库同目录 `a11_hr.db`。
pub fn hr_db_path(identity_path: &str) -> std::path::PathBuf {
    sibling_db_path(identity_path, HR_DB_FILE)
}

/// 统计指定 schema（main / msg / res）里的表数量。schema 只传内部常量，无注入风险。
fn count_table(conn: &Connection, schema: &str, table: &str) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM {schema}.sqlite_master WHERE type='table' AND name=?1"
    );
    Ok(conn.query_row(&sql, params![table], |r| r.get(0))?)
}

// ============================================================
// 独立表读写：MAC / 硬盘序列号（终端辅助指纹，多对 1）
// 主表已不含 mac_set / disk_serial_set 列，认定时的集合由这两个函数拼回。
// MAC 与硬盘均已取消 seq：按 id 先后即录入顺序，保证读写往返一致；
// MAC 先有线后无线、同类按 48 位值升序；硬盘先固态后机械、同类按容量降序。
// MAC 库内存 48 位 i64；指纹比对在 i64 层进行（load 与 Anchors 同为 i64 规范串，不还原文本）。
// ============================================================

/// 读某终端的 MAC 列表，返回 i64 指纹规范串（供 `Anchors` 比对）。
/// 库内存的就是 48 位 i64，读出后按数值升序去重、十进制逗号连接，
/// 与上报侧 `normalize_macs_i64` 完全同口径——比对在 i64 层面进行。
pub fn load_terminal_macs(conn: &Connection, tid: i64) -> Result<String> {
    let mut stmt = conn.prepare("SELECT mac FROM terminal_macs WHERE terminal_id=?1")?;
    let rows = stmt
        .query_map(params![tid], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<i64>, _>>()?;
    Ok(crate::terminal::normalize_i64_values(&rows))
}

/// 读某终端的硬盘序列号列表，拼成规范化逗号串。
pub fn load_terminal_disks(conn: &Connection, tid: i64) -> Result<String> {
    let mut stmt = conn.prepare(
        "SELECT serial FROM terminal_disks WHERE terminal_id=?1 ORDER BY id",
    )?;
    let rows = stmt
        .query_map(params![tid], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    Ok(rows.join(","))
}

/// 覆盖写某终端的 MAC 列表：先删旧行，按「先有线后无线、同类按 MAC 值升序」排序后分配 id。
/// 上报串里无线项可带 `无线` 前缀；入库剥前缀只存 48 位 i64 值，并以 `net_type=1` 标记。
/// 排序键 = (net_type, mac_i64, 原上报顺序)，确保 id 先后即录入先后且可复现。
/// `next_id` 为领域 id 分配器（调用方用 `ids.next_id(IdKind::Mac)`，返回已编码的 raw i64）。
pub fn replace_terminal_macs<F>(
    conn: &Connection,
    tid: i64,
    mac_csv: &str,
    mut next_id: F,
) -> Result<()>
where
    F: FnMut() -> i64,
{
    conn.execute("DELETE FROM terminal_macs WHERE terminal_id=?1", params![tid])?;
    let mut rows: Vec<(i64, i64, usize)> = mac_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
        .filter_map(|(order, text)| {
            let (net_type, clean) = crate::terminal::mac_net_type_and_text(text);
            let mac_text = crate::terminal::normalize_macs(&[clean.to_string()]);
            if mac_text.is_empty() {
                None
            } else {
                let value = crate::util::mac_text_to_i64(&mac_text);
                if value == 0 {
                    None
                } else {
                    Some((value, net_type, order))
                }
            }
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.2.cmp(&b.2))
    });
    let mut stmt = conn.prepare(
        "INSERT INTO terminal_macs (id, terminal_id, mac, net_type) \
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (mac, net_type, _) in rows {
        stmt.execute(params![next_id(), tid, mac, net_type])?;
    }
    Ok(())
}

/// 从容量显示值判定硬盘类型：`SSD`/`固态` 为固态(1)，其余默认机械(0)。
fn disk_type_from_capacity(capacity: &str) -> i64 {
    let upper = capacity.to_ascii_uppercase();
    if upper.contains("SSD") || capacity.contains("固态") {
        1
    } else {
        0
    }
}

/// 容量显示值转成用于排序的 GB 数值；无法识别时按 0。
fn capacity_sort_gb(capacity: &str) -> f64 {
    let upper = capacity.to_ascii_uppercase();
    let mut num = String::new();
    let mut chars = upper.trim_start().chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_whitespace() {
            chars.next();
        } else if c.is_ascii_digit() || c == '.' {
            num.push(c);
            chars.next();
        } else {
            break;
        }
    }
    let v = num.parse::<f64>().unwrap_or(0.0);
    if upper.contains("TB") {
        v * 1024.0
    } else if upper.contains("GB") {
        v
    } else if upper.contains("MB") {
        v / 1024.0
    } else {
        v
    }
}

/// 覆盖写某终端的硬盘列表（先删后插，无 seq）。
/// `disk_csv` 为序列号逗号串；`capacity_text` 为按盘输出的容量串（如 `512GB SSD + 1TB`），
/// 按位置与序列号对齐。录入顺序 = id 顺序：先固态后机械，同类容量从大到小。
/// `next_id` 为领域 id 分配器（调用方用 `ids.next_id(IdKind::Disk)`）。
pub fn replace_terminal_disks<F>(
    conn: &Connection,
    tid: i64,
    disk_csv: &str,
    capacity_text: &str,
    mut next_id: F,
) -> Result<()>
where
    F: FnMut() -> i64,
{
    conn.execute("DELETE FROM terminal_disks WHERE terminal_id=?1", params![tid])?;
    let serials: Vec<&str> = disk_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if serials.is_empty() {
        return Ok(());
    }
    let capacities: Vec<String> = capacity_text
        .split('+')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut rows: Vec<(String, String, i64, f64, usize)> = serials
        .into_iter()
        .enumerate()
        .map(|(order, serial)| {
            let capacity = capacities.get(order).cloned().unwrap_or_default();
            let disk_type = disk_type_from_capacity(&capacity);
            let gb = capacity_sort_gb(&capacity);
            (serial.to_string(), capacity, disk_type, gb, order)
        })
        .collect();
    rows.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.4.cmp(&b.4))
    });
    let mut stmt = conn.prepare(
        "INSERT INTO terminal_disks (id, terminal_id, serial, capacity, disk_type) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (serial, capacity, disk_type, _, _) in rows {
        stmt.execute(params![next_id(), tid, serial, capacity, disk_type])?;
    }
    Ok(())
}

/// 服务端开库前的结构校验：身份库必须恰好是盘古建出的当前形态。
/// 不做任何 ALTER/DROP；发现旧结构直接报错，让用户用盘古重建。
fn verify_identity(conn: &Connection, slim: bool) -> Result<()> {
    // app_log 也在身份库（v3.7 从资源库归位），与其余身份表一同校验。
    // slim 版 monitors 外迁资源库（res.monitors），不在 main 清单里。
    let main_tables: &[&str] = if slim {
        &[
            "users", "terminals", "departments", "department_members", APP_LOG_TABLE,
            "terminal_macs", "terminal_disks",
            // 资源模型（owner / 流程）与 server_info：结构由盘古建，服务端只校验。
            "server_info", "resource_types", "resources", "flows", "flow_steps",
            "terminal_requests", "device_users",
        ]
    } else {
        &[
            "users", "terminals", "departments", "department_members", APP_LOG_TABLE,
            "monitors", "terminal_macs", "terminal_disks",
            "server_info", "resource_types", "resources", "flows", "flow_steps",
            "terminal_requests", "device_users",
        ]
    };
    for table in main_tables {
        if count_table(conn, "main", table)? == 0 {
            bail!("身份库缺少必需表 {table}；请先用盘古工具建库");
        }
    }
    // 人事源库（独立 hr schema）：六张人事表必须在，服务端只读不用但结构必须齐全。
    for table in ["hr_staff", "hr_leave", "hr_contract", "hr_position", "hr_change", "hr_certificate"] {
        if count_table(conn, "hr", table)? == 0 {
            bail!("人事库缺少必需表 hr.{table}；请先用盘古工具建库");
        }
    }
    // IT 源库（res schema）：完整 terminals + 资产附表；身份副本从这里投影。
    for table in ["terminals", "monitors", "terminal_macs", "terminal_disks"] {
        if count_table(conn, "res", table)? == 0 {
            bail!("IT 源库缺少必需表 res.{table}；请先用盘古工具建库");
        }
    }
    // 旧库把会话表留在身份库：明确拒绝，要求先迁移到 a11_message.db。
    for table in ["groups", "relations"] {
        if count_table(conn, "main", table)? > 0 {
            bail!("身份库残留会话表 {table}，请先迁移到 {MESSAGE_DB_FILE}");
        }
    }
    let cols: Vec<String> = conn
        .prepare("PRAGMA main.table_info(users)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    for col in ["id", "password", "name", "phone", "email"] {
        if !cols.iter().any(|c| c == col) {
            bail!("身份库 users 缺少列 {col}；请先用盘古工具重建库");
        }
    }
    for col in ["username", "role", "created_at", "must_change_pwd", "id_card_i64", "password_hash", "dept"] {
        if cols.iter().any(|c| c == col) {
            bail!("身份库 users 含已废弃列 {col}；开发初期不做迁移，请用盘古工具重建库");
        }
    }
    // (表, 必需列, 是否在 res schema)：slim 版 monitors 在资源库，其余恒在 main。
    let terminal_need: Vec<&str> = if slim {
        vec![
            "id", "machine_guid", "system_uuid", "cpu", "department", "owner",
            "owner_suffix", "state", "edit_mask", "last_hello", "audit",
        ]
    } else {
        vec![
            "id", "machine_guid", "system_uuid", "cpu", "cpu_model",
            "brand_model", "terminal_kind", "memory", "gpu", "os_version",
            "os_install_time", "no", "asset_no", "department", "owner", "owner_suffix",
            "security_level", "usage", "location", "usage_state", "purchase_date",
            "state", "edit_mask", "last_hello", "audit",
        ]
    };
    for (table, need, in_res) in [
        ("terminals", terminal_need, false),
        ("departments", vec!["id", "name", "parent_id"], false),
        ("department_members", vec!["user_id", "dept_id"], false),
        (
            "monitors",
            vec![
                "id", "asset_no", "brand_model", "department", "owner", "owner_suffix",
                "location", "usage", "purchase_date",
            ],
            slim, // slim 版 monitors 外迁 res；full 版在 main
        ),
        ("terminal_macs", vec!["id", "terminal_id", "mac", "net_type"], false),
        (
            "terminal_disks",
            vec!["id", "terminal_id", "serial", "capacity", "disk_type"],
            false,
        ),
    ] {
        let pragma = if in_res {
            format!("PRAGMA res.table_info({table})")
        } else {
            format!("PRAGMA main.table_info({table})")
        };
        let cols: Vec<String> = conn
            .prepare(&pragma)?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for col in need {
            if !cols.iter().any(|c| c == col) {
                bail!("身份库 {table} 缺少列 {col}；请先用盘古工具重建库");
            }
        }
    }
    // 设备 SN 已彻底取消：不采集、不上报、不是固定资产项也不是指纹；旧库必须重建。
    {
        let cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if cols.iter().any(|c| c == "terminal_sn") {
            bail!("身份库含已废弃列 terminals.terminal_sn；请用盘古工具重建库");
        }
    }
    // 归属与枚举列必须是 i64：旧库把 terminals.department/owner 存成 TEXT，显示口径不同，拒绝打开。
    // slim 版 monitors 的整数列在 res schema 校验；terminals 的资产枚举列
    // （terminal_kind/purchase_date）已外迁 it_assets，不再在 main 校验。
    let terminals_int: Vec<&str> = if slim {
        vec!["department", "owner"]
    } else {
        vec!["terminal_kind", "department", "owner", "purchase_date"]
    };
    let int_checks: Vec<(&str, Vec<&str>, bool)> = vec![
        ("terminals", terminals_int, false),
        ("monitors", vec!["department", "owner", "usage", "purchase_date"], slim),
        ("terminal_macs", vec!["mac", "net_type"], false),
        ("terminal_disks", vec!["disk_type"], false),
    ];
    for (table, int_cols, in_res) in int_checks {
        let pragma = if in_res {
            format!("PRAGMA res.table_info({table})")
        } else {
            format!("PRAGMA main.table_info({table})")
        };
        let cols: Vec<(String, String)> = conn
            .prepare(&pragma)?
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        for col in int_cols {
            match cols.iter().find(|(name, _)| name == col) {
                Some((_, ty)) if ty == "INTEGER" => {}
                _ => bail!("身份库 {table}.{col} 应为 INTEGER(i64)；请先用盘古工具重建库"),
            }
        }
    }
    for table in ["messages", "msg_cursors"] {
        if count_table(conn, "main", table)? > 0 {
            bail!("身份库不应含会话表 {table}；请用盘古工具重建库");
        }
    }
    Ok(())
}

/// 盘古工具专用：在指定路径创建身份库 + 同目录资源库。
/// - 已存在库：打开复用（不删数据），仅补建缺失的表/索引；
/// - 注入 PANGU 创世账号与兜底终端 Terminal:0（仅此路径有写身份数据能力）。
/// `ids` 保留在签名里供调用方在返回的连接上继续分配领域 id（批量导入）。
pub fn create_db_at(db_path: &str, _ids: &mut SystemTimeId) -> Result<Connection> {
    init_db_at(db_path, &identity_schema(), INDEX_SCHEMA, "", false)
}

/// 盘古工具专用（阶段二瘦身版）：建瘦身份库（terminals 11 列、monitors 外迁资源库）。
///
/// 结构见 [`IDENTITY_SCHEMA_SLIM`] / [`RESOURCE_SCHEMA_SLIM`]。**须盘古重建库、
/// 不做在线迁移**（定稿 4.3）——现行库仍走 [`create_db_at`]，两版并存、互不影响；
/// 重建前须先停服并由用户确认（涉及生产库替换）。
pub fn create_db_at_slim(db_path: &str, _ids: &mut SystemTimeId) -> Result<Connection> {
    init_db_at(
        db_path,
        &identity_schema_slim(),
        INDEX_SCHEMA_SLIM,
        RESOURCE_SCHEMA_SLIM,
        true,
    )
}

/// 建库公共主体（full / slim 两版共用，杜绝两份流程漂移）。
/// `schema` = 身份库主 SQL；`index` = main 库索引；`res_extra` = 资源库附加建表（可空）；
/// `slim` 决定结构校验口径（monitors 位置 / terminals 列集）。
fn init_db_at(
    db_path: &str,
    schema: &str,
    index: &str,
    res_extra: &str,
    slim: bool,
) -> Result<Connection> {
    let db_existed = std::path::Path::new(db_path).exists();
    if db_existed {
        println!("[盘古] 打开已有身份库（不删除数据）：{db_path}");
    } else {
        println!("[盘古] 新建身份库：{db_path}");
    }
    let conn = Connection::open(db_path).context("打开/创建身份库失败")?;
    // 根节点高位必须是 Department kind（0x0004），不是裸 0（裸 0 的 kind 是 User/PANGU）。
    conn.execute_batch(schema).context("创建身份表失败")?;
    // 资源模型表（owner / 流程登记 / 服务器实例）：结构归盘古，服务端只校验。
    conn.execute_batch(RESOURCE_MODEL_SCHEMA)
        .context("创建资源模型表失败")?;

    // 身份库不得残留会话/资源表：有则拒绝，避免静默丢数据（开发初期无历史库需迁移）。
    for table in ["groups", "relations", "messages", "msg_cursors"] {
        if count_table(&conn, "main", table)? > 0 {
            bail!("身份库内发现会话表 {table}，请先迁移到 {MESSAGE_DB_FILE} 再重建库");
        }
    }

    let msg_path = message_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS msg",
        params![msg_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 会话库失败")?;
    conn.execute_batch("PRAGMA msg.journal_mode=WAL;")
        .context("会话库开启 WAL 失败")?;
    conn.execute_batch(MESSAGE_SCHEMA)
        .context("创建会话库表失败")?;

    // 人事源库（独立文件）：先 ATTACH 再建表；花名册写这里，身份库的人/部门从它投影。
    let hr_path = hr_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS hr",
        params![hr_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 人事库失败")?;
    conn.execute_batch("PRAGMA hr.journal_mode=WAL;")
        .context("人事库开启 WAL 失败")?;
    conn.execute_batch(&hr_schema())
        .context("创建人事源库表失败")?;
    // 人事派生视图（序号/性别/身份证原文/籍贯/离职名单）建在 hr 源库。
    crate::hr_views::register_hr_functions(&conn)?;
    crate::hr_views::create_hr_views_in(&conn, "hr")
        .context("创建人事派生视图失败")?;

    // IT 源库（独立文件 a11_it.db，服务端仍以 res 别名访问）：完整 25 列 terminals 等。
    let res_path = resource_db_path(db_path);
    conn.execute(
        "ATTACH DATABASE ?1 AS res",
        params![res_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH IT 源库失败")?;
    conn.execute_batch("PRAGMA res.journal_mode=WAL;")
        .context("IT 源库开启 WAL 失败")?;
    conn.execute_batch(&it_source_schema())
        .context("创建 IT 源库表失败")?;
    if !res_extra.is_empty() {
        conn.execute_batch(res_extra)
            .context("创建资源库附加表失败")?;
    }
    conn.execute_batch(index).context("创建索引失败")?;

    // 创世种子 PANGU：id=0（写身份库副本，即服务器拥有的派生库）。
    let has_pangu: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![PANGU_ID],
        |r| r.get(0),
    )?;
    if has_pangu == 0 {
        let hash = hash_password("admin123")?;
        conn.execute(
            "INSERT INTO main.users (id,password,name) VALUES (?1,?2,'PANGU')",
            params![PANGU_ID, hash],
        )?;
        println!("[盘古] 已注入创世账号 PANGU（id=0）");
    }

    // 资产工具匿名用户：id=1，初始密码 "1"，只在身份副本（非人员档案）。
    let has_asset_anon: i64 = conn.query_row(
        "SELECT COUNT(*) FROM main.users WHERE id=?1",
        params![ASSET_ANON_ID],
        |r| r.get(0),
    )?;
    if has_asset_anon == 0 {
        let hash = hash_password(ASSET_ANON_PASSWORD)?;
        conn.execute(
            "INSERT INTO main.users (id,password,name) VALUES (?1,?2,'资产工具匿名用户')",
            params![ASSET_ANON_ID, hash],
        )?;
        println!("[盘古] 已注入资产工具匿名用户（id=1，初始密码 1）");
    }

    // 资源类型开天播种（2026-12-11）：resource_types 是数据、id 即插件号。
    // 只插标准清单，幂等；不覆盖已有记录（与服务端 type_id 的 INSERT OR IGNORE 同口径）。
    let seeded = crate::resource_types::seed_resource_types(&conn)?;
    if seeded > 0 {
        println!("[盘古] 已播种 {seeded} 条标准资源类型（资源类型是数据，id 即插件号）");
    }

    // 兜底设备 Terminal:0：写 IT 源库，再投影进身份副本。
    conn.execute(
        "INSERT OR IGNORE INTO res.terminals (id, machine_guid) VALUES (?1, x'')",
        params![crate::terminal::TERMINAL_FALLBACK_ID],
    )?;
    project_sources(&conn)?;

    verify_identity(&conn, slim)?;
    // 建库/更新库留审计：写进身份库 main.app_log（v3.7 归位），服务端日志随后接着写。
    // 这是盘古作为唯一建库入口的第一条记录；结构由本函数建，服务端永不建表。
    write_pangu_audit(&conn, if db_existed { "pangu_db_update" } else { "pangu_db_create" })?;
    Ok(conn)
}

/// 从人事源库（hr）+ IT 源库（res）投影出身份库派生副本（main）。
///
/// 规则（用户 2026-12-06 定调）：身份库是服务器拥有的派生副本，自身不保留源结构；
/// - users / departments / department_members ← hr 源库（人员与组织）；
/// - terminals（11 列锚点+归属+审计）← res.terminals 的对应列；
/// - terminal_macs / terminal_disks ← res 源表（认定锚点副本）。
/// 投影为幂等全量覆盖（`INSERT OR REPLACE`），种子账号 0/1 不在 hr 源库、不会被覆盖。
pub fn project_sources(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "INSERT OR IGNORE INTO main.users (id,password,name,phone,email)
             SELECT id,password,name,phone,email FROM hr.users;
         INSERT OR IGNORE INTO main.departments (id,name,parent_id)
             SELECT id,name,parent_id FROM hr.departments;
         DELETE FROM main.department_members;
         INSERT OR IGNORE INTO main.department_members (user_id,dept_id)
             SELECT user_id,dept_id FROM hr.department_members;
         -- 设备锚点+归属从 IT 源库覆盖；state/edit_mask/last_hello/audit 是服务器
         -- 在副本上自行维护的认定/审计状态，不用源库值覆盖（源库相应列可能为默认）。
         INSERT INTO main.terminals
             (id,machine_guid,system_uuid,cpu,department,owner,owner_suffix,
              state,edit_mask,last_hello,audit)
             SELECT id,machine_guid,system_uuid,cpu,department,owner,owner_suffix,
                    state,edit_mask,last_hello,audit FROM res.terminals WHERE true
             ON CONFLICT(id) DO UPDATE SET
                 machine_guid=excluded.machine_guid, system_uuid=excluded.system_uuid,
                 cpu=excluded.cpu, department=excluded.department,
                 owner=excluded.owner, owner_suffix=excluded.owner_suffix;
         -- 不删除副本中源库没有的设备：设备 hello 直接登记在副本（服务器拥有），
         -- 源库只保存 IT 拥有者合并的完整资产记录，两者并非全量一致。
         DELETE FROM main.terminal_macs;
         INSERT INTO main.terminal_macs (id,terminal_id,mac,net_type)
             SELECT id,terminal_id,mac,net_type FROM res.terminal_macs;
         DELETE FROM main.terminal_disks;
         INSERT INTO main.terminal_disks (id,terminal_id,serial,capacity,disk_type)
             SELECT id,terminal_id,serial,capacity,disk_type FROM res.terminal_disks;",
    )
    .context("投影人事/IT 源库到身份副本失败")?;
    Ok(())
}

/// 盘古建库/更新库审计：向 `main.app_log` 写一条 `LogAudit` 记录。
/// id 用领域 Id（高 14 位 kind=LogAudit，低 48 位时间毫秒），与服务端口径一致。
fn write_pangu_audit(conn: &Connection, event: &str) -> Result<()> {
    use crate::model::IdKind;
    let mut ids = SystemTimeId::new(0);
    let id = ids.next_id(IdKind::LogAudit).as_i64();
    let detail = format!("盘古建库工具：{event}");
    conn.execute(
        "INSERT INTO main.app_log(id,level,source,event,subject,detail) \
         VALUES (?1,'AUDIT','pangu',?2,'pangu',?3)",
        params![id, event, detail],
    )
    .context("写盘古建库审计失败")?;
    Ok(())
}

/// 服务端按指定路径打开既有身份库：只校验，不新建、不迁移、不注入种子、不建表。
/// 会话库必须已存在且结构完整（由盘古建）；app_log 已在身份库，服务端只往 main.app_log 填内容。
pub fn open_db_at(db_path: &str) -> Result<Connection> {
    if !std::path::Path::new(db_path).exists() {
        bail!(
            "身份库不存在：{db_path}\n请先用盘古工具建库：pangu.exe --init \"{db_path}\""
        );
    }
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .context("打开身份库失败（请用盘古工具建库）")?;

    let msg_path = message_db_path(db_path);
    if !msg_path.exists() {
        bail!(
            "会话库不存在：{}\n请迁移旧库的 groups/relations/messages 或用盘古重建",
            msg_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS msg",
        params![msg_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 会话库失败")?;
    conn.execute_batch("PRAGMA msg.journal_mode=WAL;")?;
    for table in ["groups", "relations", "messages", "msg_cursors"] {
        if count_table(&conn, "msg", table)? == 0 {
            bail!("会话库缺少必需表 {table}；请迁移旧数据或用盘古重建库");
        }
    }

    // 人事源库必须已存在（由盘古建），服务端只读。
    let hr_path = hr_db_path(db_path);
    if !hr_path.exists() {
        bail!(
            "人事库不存在：{}\n请用盘古工具重新建库（先建人事库与 IT 库再投影身份库）",
            hr_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS hr",
        params![hr_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH 人事库失败")?;
    conn.execute_batch("PRAGMA hr.journal_mode=WAL;")?;

    let res_path = resource_db_path(db_path);
    if !res_path.exists() {
        bail!(
            "IT 源库不存在：{}\n请用盘古工具重新建库（先建人事库与 IT 库再投影身份库）",
            res_path.display()
        );
    }
    conn.execute(
        "ATTACH DATABASE ?1 AS res",
        params![res_path.to_string_lossy().as_ref()],
    )
    .context("ATTACH IT 源库失败")?;
    conn.execute_batch("PRAGMA res.journal_mode=WAL;")?;
    // 身份库校验在 ATTACH 之后：人事表在 hr、资产源表在 res，校验需要两库已挂载。
    verify_identity(&conn, is_slim_db(&conn))?;
    Ok(conn)
}

/// 探测身份库结构版本：main 库有 monitors 表 = full 版（现行）；否则按 slim 版校验。
fn is_slim_db(conn: &Connection) -> bool {
    count_table(conn, "main", "monitors").unwrap_or(0) == 0
}

/// 服务端入口：按环境变量 `A11_DB`（缺省 `a11_identity.db`）打开既有身份库。
/// 与旧 `init_db()` 的区别：库不存在时报错退出，绝不自建身份库。
pub fn open_db() -> Result<Connection> {
    let db_path = identity_db_path();
    open_db_at(&db_path)
}

/// 登录行：id / password / name / phone / email
pub type LoginRow = (i64, String, String, String, String);

/// email 可 NULL，读取时归一为空串，避免调用方处理 Option。
const LOGIN_COLS: &str =
    "SELECT id, password, name, phone, COALESCE(email,'') FROM users";

fn query_login_rows(
    db: &Connection,
    where_clause: &str,
    value: rusqlite::types::Value,
) -> Result<Vec<LoginRow>> {
    let sql = format!("{LOGIN_COLS} WHERE {where_clause}");
    let mut stmt = db.prepare(&sql)?;
    let rows = stmt.query_map(params![value], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// 号码直登（2026-11-28 定稿）：号码 = 用户 id 本身（kind=0x0000 + 48 位毫秒）。
///
/// 合法号码范围 `0 ≤ n < [`NUMBER_LIMIT`]`；越界（非数字 / 负数 / 超界）直接判
/// 「号码不存在」，不进入 argon2 校验（`api_auth::login` 对未命中统一处理）。
/// PANGU = 0 也走号码登录，无特殊登录分支。
pub const NUMBER_LIMIT: u64 = 1u64 << 48;

/// 把登录输入解析为号码：纯十进制数字（可含前导零）→ u64；其余 → None。
///
/// 位数上限取 20 位：超过 NUMBER_LIMIT 的都会被调用方判越界，同时防解析溢出。
pub fn parse_login_number(input: &str) -> Option<u64> {
    let t = input.trim();
    if t.is_empty() || t.len() > 20 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse::<u64>().ok()
}

/// 号码显示格式：4 位一组、空格分隔（借鉴手机号的分段记忆规则）。
///
/// 当前号码为 12 位 → `8501 2345 6789`；0 号（PANGU）与 ≤4 位号码原样显示。
pub fn group_digits(s: &str) -> String {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.len() <= 4 {
        return d;
    }
    d.as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 按工号定位用户（2026-11-28 定稿：登录标识彻底单一化，仅认工号）。
///
/// 工号 = 用户 `id` 本身（TimeId 生成），纯数字且 < 2^48 直查主键 `id=?1`；
/// 越界 / 非数字 / 未命中统一返回错误（不进 argon2，`api_auth::login` 对外
/// 统一口径「工号或密码错误」防枚举）。
pub fn find_login(db: &Connection, input: &str) -> Result<LoginRow> {
    let n = parse_login_number(input).ok_or_else(|| anyhow!("工号或密码错误"))?;
    if n >= NUMBER_LIMIT {
        return Err(anyhow!("工号不存在"));
    }
    let rows = query_login_rows(db, "id=?1", rusqlite::types::Value::Integer(n as i64))?;
    rows.into_iter()
        .next()
        .ok_or_else(|| anyhow!("工号或密码错误"))
}

/// 该用户 ID 是否为创世种子 PANGU（线上 id 形态比较）。
pub fn is_pangu(uid: &str) -> bool {
    uid == to_wire(PANGU_ID)
}

// ============================================================
// 测试：建库归属、号码直登
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::IdKind;
    use crate::util::hash_password;

    #[test]
    fn department_schema_default_uses_department_kind() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let default: String = conn
            .query_row(
                "SELECT dflt_value FROM pragma_table_info('departments') WHERE name='parent_id'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(default.parse::<i64>().unwrap(), DEPARTMENT_ROOT_ID);
        assert_ne!(default, "0", "根的高位必须是 Department=0x0004");
    }

    /// 建库播种的账号：0 号盘古 + 1 号资产工具匿名用户（密码 1 可校验）。
    #[test]
    fn db_create_seeds_pangu_and_asset_anonymous_user() {
        use crate::util::verify_password;
        let dir = std::env::temp_dir().join(format!(
            "a11_anon_seed_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);
        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        let rows: Vec<(i64, String, String)> = conn
            .prepare("SELECT id,password,name FROM users ORDER BY id")
            .unwrap()
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(rows.len(), 2, "创世账号 + 资产匿名账号");
        assert_eq!(rows[0].0, PANGU_ID);
        assert_eq!(rows[1].0, ASSET_ANON_ID);
        assert_eq!(rows[1].2, "资产工具匿名用户");
        assert!(
            verify_password(ASSET_ANON_PASSWORD, &rows[1].1),
            "1 号初始密码应为 1（argon2 校验）"
        );
        assert!(!verify_password("wrong", &rows[1].1));

        // 幂等：重开库不覆盖已改密码
        conn.execute(
            "UPDATE users SET password='changed' WHERE id=?1",
            params![ASSET_ANON_ID],
        )
        .unwrap();
        drop(conn);
        let mut ids2 = crate::model::SystemTimeId::new(0);
        let conn2 = create_db_at_slim(db_path.to_str().unwrap(), &mut ids2).unwrap();
        let stored: String = conn2
            .query_row("SELECT password FROM users WHERE id=?1", params![ASSET_ANON_ID], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, "changed", "已有 1 号时不得重置密码");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slim_db_create_passes_verify_and_seeds_readers() {
        // 回归：verify_identity 的 terminals i64 检查曾未按 slim 参数化，
        // 导致瘦身建库报"terminal_kind 应为 INTEGER"（该列已外迁 it_assets）。
        let dir = std::env::temp_dir().join(format!("a11_slim_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join(DB_PATH);

        let mut ids = crate::model::SystemTimeId::new(0);
        let conn = create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        // terminals 瘦身 11 列；monitors 不在 main、在 res。
        let t_cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(t_cols.len(), 11, "terminals 瘦身应为 11 列：{t_cols:?}");
        assert!(!t_cols.iter().any(|c| c == "terminal_kind"));
        let monitors_in_main: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='monitors'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(monitors_in_main, 0, "瘦身后 main 库不应再有 monitors");
        let m_cols: Vec<String> = conn
            .prepare("PRAGMA res.table_info(monitors)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(m_cols.contains(&"asset_no".to_string()));

        // 重开库：open_db_at 自动探测 slim 版并通过校验。
        drop(conn);
        let conn = open_db_at(db_path.to_str().unwrap()).unwrap();
        // 读者表播种：三类 own=0，幂等可重入。
        crate::transfer::ensure_block_readers(&conn).unwrap();
        crate::transfer::ensure_block_readers(&conn).unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM res.block_readers WHERE resource_id=0 AND role=1 AND principal_id=0",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3, "三类 scope 各一条 own=0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sibling_db_paths_are_next_to_identity_db() {
        let dir = std::env::temp_dir().join("a11_path_helper_test");
        let id = dir.join(DB_PATH);
        assert_eq!(message_db_path(id.to_str().unwrap()), dir.join(MESSAGE_DB_FILE));
        assert_eq!(resource_db_path(id.to_str().unwrap()), dir.join(RESOURCE_DB_FILE));
        // 相对路径（无父目录）时回落为当前目录的文件名。
        assert_eq!(
            message_db_path(DB_PATH),
            std::path::PathBuf::from(MESSAGE_DB_FILE)
        );
        assert_eq!(
            resource_db_path(DB_PATH),
            std::path::PathBuf::from(RESOURCE_DB_FILE)
        );
    }

    #[test]
    fn parse_login_number_basic() {
        assert_eq!(parse_login_number("850123456789"), Some(850_123_456_789));
        assert_eq!(parse_login_number(" 0 "), Some(0));
        assert_eq!(parse_login_number("000000000000"), Some(0)); // 前导零
        assert_eq!(parse_login_number(""), None);
        assert_eq!(parse_login_number("-1"), None);
        assert_eq!(parse_login_number("8501 2345 6789"), None); // 含空格不算纯数字
        assert_eq!(parse_login_number("abc"), None);
        // 超长数字串不解析（防溢出），交由调用方按"不存在"处理
        assert_eq!(parse_login_number(&"9".repeat(21)), None);
    }

    #[test]
    fn group_digits_format() {
        assert_eq!(group_digits("850123456789"), "8501 2345 6789");
        assert_eq!(group_digits("12345678"), "1234 5678");
        assert_eq!(group_digits("1234"), "1234");
        assert_eq!(group_digits("0"), "0");
    }

    #[test]
    fn terminal_macs_wired_first_then_value_asc_and_prefix_stripped() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let tid = 41i64;

        // 上报顺序：无线、有线、WiFi；录入应按有线 → 无线按值升序（11… < 66…）。
        let mut next = 2000;
        replace_terminal_macs(
            &conn,
            tid,
            "无线66-77-88-99-AA-BB,AA-BB-CC-DD-EE-FF,wifi 11-22-33-44-55-66",
            || {
                let id = next;
                next += 1;
                id
            },
        )
        .unwrap();

        let rows: Vec<(i64, i64)> = conn
            .prepare(
                "SELECT mac, net_type FROM terminal_macs \
                 WHERE terminal_id=?1 ORDER BY id",
            )
            .unwrap()
            .query_map(params![tid], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (0xAABBCCDDEEFFi64, 0),
                (0x112233445566i64, 1),
                (0x66778899AABBi64, 1),
            ]
        );
        // 读出即 i64 规范串（数值升序），与上报侧 Anchors 同口径，直接比 i64。
        assert_eq!(
            load_terminal_macs(&conn, tid).unwrap(),
            crate::terminal::normalize_i64_values(&[0xAABBCCDDEEFF, 0x112233445566, 0x66778899AABB])
        );
        // Anchors 上报规范化（带无线前缀）与读库 i64 串完全一致。
        let fp = crate::terminal::Anchors::new(
            "", "", "",
            "无线66-77-88-99-AA-BB,AA-BB-CC-DD-EE-FF,wifi 11-22-33-44-55-66",
            "",
        );
        assert_eq!(load_terminal_macs(&conn, tid).unwrap(), fp.mac_set);

        let cols: Vec<(String, String)> = conn
            .prepare("PRAGMA table_info(terminal_macs)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert!(cols.iter().any(|(n, t)| n == "mac" && t == "INTEGER"));
        assert!(cols.iter().any(|(n, _)| n == "net_type"));
        assert!(!cols.iter().any(|(n, _)| n == "seq"));
    }

    #[test]
    fn terminal_disks_sorted_ssd_first_capacity_desc() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let tid = 42i64;

        // 上报顺序：机械512G、机械2T、固态256G、固态1T；录入应按固态1T、固态256G、机械2T、机械512G。
        let mut next = 1000;
        replace_terminal_disks(
            &conn,
            tid,
            "H1,H2,H3,H4",
            "512GB + 2TB + 256GB SSD + 1TB SSD",
            || {
                let id = next;
                next += 1;
                id
            },
        )
        .unwrap();

        let rows: Vec<(String, String, i64)> = conn
            .prepare(
                "SELECT serial, capacity, disk_type FROM terminal_disks \
                 WHERE terminal_id=?1 ORDER BY id",
            )
            .unwrap()
            .query_map(params![tid], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)?))
            })
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
            ["H4", "H3", "H2", "H1"]
        );
        assert_eq!(
            rows.iter().map(|r| r.2).collect::<Vec<_>>(),
            [1, 1, 0, 0]
        );
        assert_eq!(rows[0].1, "1TB SSD");
        assert_eq!(load_terminal_disks(&conn, tid).unwrap(), "H4,H3,H2,H1");

        let cols: Vec<String> = conn
            .prepare("PRAGMA table_info(terminal_disks)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        assert!(cols.contains(&"disk_type".to_string()));
        assert!(!cols.contains(&"seq".to_string()));
    }

    #[test]
    fn monitors_store_ids_enum_and_time_as_i64() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let cols: Vec<(String, String)> = conn
            .prepare("PRAGMA table_info(monitors)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        for name in ["department", "owner", "usage", "purchase_date"] {
            assert!(
                cols.iter().any(|(n, t)| n == name && t == "INTEGER"),
                "monitors.{name} 应为 INTEGER(i64)"
            );
        }
        assert!(
            cols.iter().any(|(n, t)| n == "brand_model" && t == "TEXT"),
            "品牌型号仍为文本"
        );
        // 枚举常量：1=在用 2=报废
        assert_eq!(crate::terminal::MONITOR_USAGE_IN_USE, 1);
        assert_eq!(crate::terminal::MONITOR_USAGE_SCRAPPED, 2);
    }

    #[test]
    fn terminals_store_owner_department_as_i64_ids() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let cols: Vec<(String, String)> = conn
            .prepare("PRAGMA table_info(terminals)")
            .unwrap()
            .query_map([], |r| Ok((r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, rusqlite::Error>>()
            .unwrap();
        for name in ["terminal_kind", "department", "owner", "purchase_date"] {
            assert!(
                cols.iter().any(|(n, t)| n == name && t == "INTEGER"),
                "terminals.{name} 应为 INTEGER(i64)"
            );
        }
        assert!(
            !cols.iter().any(|(n, _)| n == "disk_capacity"),
            "硬盘容量已移入 terminal_disks，主表不应再存 disk_capacity"
        );
        let dept_id = 0x0004i64 << 48;
        let user_id = 850123456789i64;
        conn.execute(
            "INSERT INTO terminals (id, department, owner) VALUES (?1, ?2, ?3)",
            params![1i64, dept_id, user_id],
        )
        .unwrap();
        let got: (i64, i64) = conn
            .query_row(
                "SELECT department, owner FROM terminals WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(got, (dept_id, user_id));
    }

    #[test]
    fn pangu_creates_three_dbs_and_server_only_opens() {
        let dir = std::env::temp_dir().join(format!(
            "a11_pangu_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_identity.db");
        let path_s = id_path.to_string_lossy().to_string();

        // 只有盘古能建库：身份库 5 表（无会话表）+ 会话库 4 表，PANGU 与兜底终端已注入。
        let mut ids = SystemTimeId::new(1);
        {
            let conn = create_db_at(&path_s, &mut ids).unwrap();
            let pangu: i64 = conn
                .query_row("SELECT COUNT(*) FROM users WHERE id=0", [], |r| r.get(0))
                .unwrap();
            assert_eq!(pangu, 1, "PANGU 应由盘古注入");
            let fallback: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM terminals WHERE id=?1",
                    params![crate::terminal::TERMINAL_FALLBACK_ID],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fallback, 1, "兜底终端应由盘古注入");
            for table in ["groups", "relations"] {
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0);
                assert_eq!(count_table(&conn, "msg", table).unwrap(), 1);
            }
            for table in ["messages", "msg_cursors"] {
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0);
                assert_eq!(count_table(&conn, "msg", table).unwrap(), 1);
            }
            // v3.7：app_log 归位身份库 main；资源库留空文件供后续资源模型用。
            assert_eq!(count_table(&conn, "main", APP_LOG_TABLE).unwrap(), 1);
            assert_eq!(count_table(&conn, "res", APP_LOG_TABLE).unwrap(), 0);
            assert_eq!(count_table(&conn, "msg", APP_LOG_TABLE).unwrap(), 0);
            // app_log 列：id 自带时间（无独立 ts 列），盘古写建库审计、服务端续写。
            let cols: Vec<String> = conn
                .prepare("PRAGMA main.table_info(app_log)")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            assert_eq!(cols, ["id", "level", "source", "event", "subject", "detail"]);
            // 人事库独立 db（hr schema）：六张人事表由盘古先建；身份副本不保留人事表。
            for table in ["hr_staff", "hr_leave", "hr_contract", "hr_position", "hr_change", "hr_certificate"] {
                assert_eq!(count_table(&conn, "hr", table).unwrap(), 1, "缺少人事表 hr.{table}");
                assert_eq!(count_table(&conn, "main", table).unwrap(), 0, "人事表不应留在身份副本");
            }
            // IT 源库：完整 terminals 25 列（身份副本只投影 11 列）。
            assert_eq!(count_table(&conn, "res", "terminals").unwrap(), 1);
            let it_cols: Vec<String> = conn
                .prepare("PRAGMA res.table_info(terminals)")
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            for col in ["cpu_model", "brand_model", "memory", "asset_no", "purchase_date"] {
                assert!(it_cols.iter().any(|c| c == col), "IT 源库 terminals 缺少列 {col}");
            }
            // hr_staff 与 hr_leave 列必须完全一致（整行归档 + UNION 视图前提）。
            let cols_of = |t: &str| -> Vec<String> {
                conn.prepare(&format!("PRAGMA hr.table_info({t})"))
                    .unwrap()
                    .query_map([], |r| r.get::<_, String>(1))
                    .unwrap()
                    .collect::<std::result::Result<_, _>>()
                    .unwrap()
            };
            assert_eq!(cols_of("hr_staff"), cols_of("hr_leave"), "hr_staff/hr_leave 列须一致");
            // 关键列存在性
            let sc = cols_of("hr_staff");
            for col in ["user_id", "dept_id", "id_card_i64", "native_code", "leave_time", "audit"] {
                assert!(sc.iter().any(|c| c == col), "hr_staff 缺少列 {col}");
            }
            // 已废弃列不得出现
            for col in ["terminal_sn", "disk_capacity", "sex", "seq", "state"] {
                assert!(!sc.iter().any(|c| c == col), "hr_staff 不应含列 {col}");
            }
        }

        // 服务端只打开：文件已存在时可读；再开仍幂等。
        {
            let conn = open_db_at(&path_s).unwrap();
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 2, "盘古 + 资产工具匿名用户");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 架构回归：源库（hr/it）写入 → 投影 → 身份副本（main）得到人员/部门 + 11 列设备锚点。
    #[test]
    fn project_sources_builds_identity_copy_from_hr_and_it() {
        let dir = std::env::temp_dir().join(format!(
            "a11_project_sources_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let id_path = dir.join("a11_identity.db");
        let path_s = id_path.to_string_lossy().to_string();
        let mut ids = SystemTimeId::new(0);
        let conn = create_db_at_slim(&path_s, &mut ids).unwrap();

        // 人事源库写入一名员工 + 一个部门。
        let uid = ids.next_id(IdKind::User).as_i64();
        let did = ids.next_id(IdKind::Department).as_i64();
        conn.execute(
            "INSERT INTO hr.users (id,password,name) VALUES (?1,'x','张三')",
            params![uid],
        ).unwrap();
        conn.execute(
            "INSERT INTO hr.departments (id,name,parent_id) VALUES (?1,'研发部',?2)",
            params![did, DEPARTMENT_ROOT_ID],
        ).unwrap();
        conn.execute(
            "INSERT INTO hr.department_members (user_id,dept_id) VALUES (?1,?2)",
            params![uid, did],
        ).unwrap();
        // IT 源库写入一台设备（完整 25 列，含资产字段）。
        let tid = ids.next_id(IdKind::Terminal).as_i64();
        conn.execute(
            "INSERT INTO res.terminals (id,cpu_model,brand_model,department,owner) \
             VALUES (?1,'i7-12700','Dell 7010',?2,?3)",
            params![tid, did, uid],
        ).unwrap();

        project_sources(&conn).unwrap();

        // 身份副本得到人员/部门/归属，但不保留资产列。
        let (name, dept, owner): (String, i64, i64) = conn.query_row(
            "SELECT u.name, t.department, t.owner FROM main.users u \
             JOIN main.terminals t ON t.owner=u.id WHERE u.id=?1",
            params![uid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap();
        assert_eq!(name, "张三");
        assert_eq!(dept, did);
        assert_eq!(owner, uid);
        let cols: Vec<String> = conn
            .prepare("PRAGMA main.table_info(terminals)")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        assert!(!cols.iter().any(|c| c == "cpu_model"), "身份副本不应保留资产列");
        assert!(cols.iter().any(|c| c == "machine_guid"), "身份副本必须保留认定锚点");
        // 种子 0/1 不被人事投影覆盖。
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM main.users WHERE id IN (0,1)", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 2);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_refuses_missing_identity_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_open_missing_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("no_such_identity.db");
        let err = open_db_at(&path.to_string_lossy()).unwrap_err();
        assert!(
            err.to_string().contains("盘古"),
            "报错应提示用盘古建库：{err}"
        );
        assert!(!path.exists(), "服务端不得创建身份库文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn server_refuses_legacy_identity_db() {
        let dir = std::env::temp_dir().join(format!(
            "a11_open_legacy_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("legacy.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE users (id INTEGER PRIMARY KEY, password_hash TEXT, role TEXT);",
            )
            .unwrap();
        }
        let before: Vec<u8> = std::fs::read(&path).unwrap();
        let err = open_db_at(&path.to_string_lossy()).unwrap_err();
        assert!(err.to_string().contains("盘古"), "应提示重建：{err}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "不得改动旧库结构");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_login_by_number() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&identity_schema()).unwrap();
        let mut ids = SystemTimeId::new(1);
        let hash = hash_password("secret1").unwrap();
        let uid = ids.next_id(IdKind::User).as_i64();
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (?1,?2,?3)",
            rusqlite::params![uid, hash, "张三"],
        )
        .unwrap();

        // 号码 = id 本身
        let row = find_login(&conn, &uid.to_string()).unwrap();
        assert_eq!(row.0, uid);

        // 不存在但未越界：统一「工号或密码错误」口径
        assert!(find_login(&conn, "111111111111").is_err());
        // 非数字（旧标识已关闭）：同样拒绝
        assert!(find_login(&conn, "张三").is_err());
        assert!(find_login(&conn, "13800000001").is_err());
        // 越界：直接判工号不存在（不进 argon2）
        let e = find_login(&conn, &NUMBER_LIMIT.to_string()).unwrap_err();
        assert!(e.to_string().contains("工号不存在"));

        // PANGU 0 号走号码登录（此处手工建表，创世种子由盘古注入）
        let pangu_hash = hash_password("pangu-test").unwrap();
        conn.execute(
            "INSERT INTO users (id,password,name) VALUES (0,?1,'盘古')",
            rusqlite::params![pangu_hash],
        )
        .unwrap();
        let p = find_login(&conn, "0").unwrap();
        assert_eq!(p.0, PANGU_ID);
    }
}
