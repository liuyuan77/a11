//! 数据库结构唯一真源：资源调度中心 / 人事源库 / IT 源库 / 会话库 / 资源模型的建表 SQL。
//!
//! 所有表结构定义集中在此，任何结构变更只改本文件；建库与开库逻辑见 [`crate::db`]。
//! 历史上 full / slim 双版 schema 与重复索引定义并存于 db.rs，是"结构未定稿"的根因；
//! 本次收敛为单一真源，行为完全不变。
//!
//! - full 版（[`IDENTITY_SCHEMA`]）：terminals 24 列，兼容旧建库入口；
//! - slim 版（[`IDENTITY_SCHEMA_SLIM`]）：terminals 11 列（10 列认定锚点/归属/审计 + `llm_option`），生产在用；
//! - 设备部门归属不再冗余存列：责任人 `owner` → 组织关系反查（2026-12-20 删除 terminals.department）。
//! - 组织关系定稿（2026-12-25）：0 部门仅为 `DEPARTMENT_ROOT_ID` 根符号、不进库；
//!   主部门进实体列（`users.primary_dept`、`departments.parent_id`），其余兼任/兼父进
//!   无类型 `relations(from_id,to_id)`；`department_members` 降级为主+次合并只读视图，
//!   `v_relations` 由 id 高位解出 rel_kind（1=兼父部门，2=人员兼任）。
//! - 定稿结构以 slim 为准（见生产库实测）。显示器 monitors 与 IT 资产副本
//!   （it_terminals / it_assets）已废除——服务器 IT 资源副本只有增量链 chain.deltas（resource_id=IT 锚点）；
//!   认定锚点 macs / disks 留 main（见 [`IT_SOURCE_SCHEMA`]）。

use crate::model::DEPARTMENT_ROOT_ID;

/// 资源调度中心表结构（仅盘古建库时执行）。所有 id 列均为 INTEGER（领域 Id 的原始 i64）。
pub const IDENTITY_SCHEMA: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT '',
             primary_dept INTEGER NOT NULL DEFAULT __DEPT_ROOT__ -- 主部门；顶层为 0 部门根符号
         );
         -- 部门独立表：parent_id = 主父部门（顶层为 Department kind 高位 + time 0，根符号不进库）；
         -- kind：0=组织部门，1=会话（群=部门，通讯录树过滤会话行）。
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__,
             kind INTEGER NOT NULL DEFAULT 0
         );
         -- 非主关系：只存兼任部门 / 兼父部门，不区分类型（from_id 高位自带 IdKind）。
         -- 铁律：主关系只写 users.primary_dept / departments.parent_id，绝不同时进 relations。
         CREATE TABLE IF NOT EXISTS relations (
             from_id INTEGER NOT NULL, -- 用户 id（兼任）或子部门 id（兼父）
             to_id INTEGER NOT NULL    -- 部门 id 或 0 部门根符号
         );
         CREATE INDEX IF NOT EXISTS idx_relations_to ON relations(to_id);
         CREATE INDEX IF NOT EXISTS idx_relations_from ON relations(from_id);
         CREATE VIEW IF NOT EXISTS v_relations AS
             SELECT from_id, to_id,
                    CASE WHEN ((from_id >> 48) & 0x3FFF) = 4 THEN 1 ELSE 2 END AS rel_kind
             FROM relations;
         -- 主+次合并只读视图：兼容既有按部门查成员 / 按人查部门的 SQL；禁止写入视图。
         CREATE VIEW IF NOT EXISTS department_members AS
             SELECT u.id AS user_id, u.primary_dept AS dept_id FROM users u
             UNION ALL
             SELECT r.from_id AS user_id, r.to_id AS dept_id FROM v_relations r
              WHERE r.rel_kind = 2;
         CREATE TABLE IF NOT EXISTS terminals (
             -- 认定锚点（id 为第一锚点，其余验证 id 匹配性；机器产生、无人工干预）
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Terminal + 建档时间低 48 位）
             machine_guid BLOB NOT NULL DEFAULT x'',  -- 128 位 UUID 压 BLOB(16)
             system_uuid BLOB NOT NULL DEFAULT x'',   -- 128 位 UUID 压 BLOB(16)
             cpu INTEGER NOT NULL DEFAULT 0,          -- cpu_id = ProcessorId 的 i64 位模式
             -- 资产参数（机器采集 + 部分人工改确认，标记位见 edit_mask；不做指纹）
             cpu_model TEXT NOT NULL DEFAULT '',      -- CPU 完整型号（Win32_Processor.Name 全名保留），人工可改确认（edit_mask bit2）
             brand_model TEXT NOT NULL DEFAULT '',    -- 品牌及型号（edit_mask bit5）
             terminal_kind INTEGER NOT NULL DEFAULT 0, -- SMBIOS ChassisTypes 数字，展示换算笔记本/台式机
             memory TEXT NOT NULL DEFAULT '',         -- 容量 x 条数 类型
             gpu TEXT NOT NULL DEFAULT '',            -- 显卡完整名称（Win32_VideoController.Name 全名保留），无独显留空
             os_version TEXT NOT NULL DEFAULT '',     -- OS 完整版本（Caption + Version 全量保留），人工可改确认（edit_mask bit3）
             os_install_time INTEGER NOT NULL DEFAULT 0, -- 内部 i64 毫秒；主流软件抽、非主流人工（bit4）
             no INTEGER NOT NULL DEFAULT 0,           -- 序号：表格流水号，人工确认（edit_mask bit0）
             asset_no TEXT NOT NULL DEFAULT '',       -- 固定资产编号，字符（edit_mask bit1）
             owner INTEGER NOT NULL DEFAULT 0,        -- 用户 id（领域 Id 原始 i64），标签印「责任人」；部门归属走 department_members 反查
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
         -- 运行日志：盘古建库时写第一条建库审计，A11服务后续日志接着写同一张表。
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
         CREATE INDEX IF NOT EXISTS idx_terminal_macs_tid ON terminal_macs(terminal_id);
         CREATE INDEX IF NOT EXISTS idx_terminal_disks_tid ON terminal_disks(terminal_id);";

/// 人事库表结构（独立 db：`a11_hr.db`，盘古先建；资源调度中心的人/部门从中提取）。
///
/// - `users` / `departments` / `relations`：源库自有的人员与组织表（与资源调度中心
///   副本同构、同名），`department_members` / `v_relations` 为派生视图；
///   花名册直接写源库，再由盘古投影到资源调度中心——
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
             email TEXT DEFAULT '',
             primary_dept INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__,
             kind INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS relations (
             from_id INTEGER NOT NULL,
             to_id INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_relations_to ON relations(to_id);
         CREATE INDEX IF NOT EXISTS idx_relations_from ON relations(from_id);
         CREATE VIEW IF NOT EXISTS v_relations AS
             SELECT from_id, to_id,
                    CASE WHEN ((from_id >> 48) & 0x3FFF) = 4 THEN 1 ELSE 2 END AS rel_kind
             FROM relations;
         CREATE VIEW IF NOT EXISTS department_members AS
             SELECT u.id AS user_id, u.primary_dept AS dept_id FROM users u
             UNION ALL
             SELECT r.from_id AS user_id, r.to_id AS dept_id FROM v_relations r
              WHERE r.rel_kind = 2;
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

/// 架构定调（2026-12-14）：原独立资源管理源已并入资源调度中心（a11_center.db），
/// 资源模型表（流程/授权/资源）建在中心 main；运行日志 app_log 的运行副本亦在 main，
/// 真源迁往信息中心 a11_info.db（下一批切 SQL 前缀）。建表权始终在盘古。

/// 唯一性索引（盘古建库时创建；A11服务不建索引）。
pub const INDEX_SCHEMA: &str = "
         CREATE INDEX IF NOT EXISTS idx_users_name ON users(name);
         CREATE INDEX IF NOT EXISTS idx_departments_parent ON departments(parent_id);
         CREATE INDEX IF NOT EXISTS idx_users_primary_dept ON users(primary_dept);";

/// 瘦身版索引：与 full 版完全一致（monitors 外迁后 main 侧索引不变）。
/// 保留此别名仅为兼容既有调用点，真源只有 [`INDEX_SCHEMA`] 一处。
pub const INDEX_SCHEMA_SLIM: &str = INDEX_SCHEMA;

/// 瘦身版历史空常量：`init_db_at` 的 `res_extra` 已改为传 [`it_source_schema`]
/// （IT 源库 full 结构），本常量仅为兼容保留，不再作为建库参数。
pub const RESOURCE_SCHEMA_SLIM: &str = "";

/// 资源模型表（建在资源调度中心 `main`，full / slim 两版共用）。
///
/// 2026-12-06 统一：这几张表是**结构**，建表权归盘古（`init_db_at` 统一执行），
/// A11服务只校验存在性、只写数据。此前由 `flow_engine::ensure_tables` 在运行时
/// 建表，等于A11服务在资源调度中心里造结构，与「资源调度中心结构只在盘古定义」冲突。
///
/// - `server_info`：服务器实例自身的键值（`server_id` 固化于此，重启不变）；
/// - `resource_types`：资源/流程类型（模板）。是**数据**，新增类型插一行即可，不占 IdKind；
/// - `resources`：资源本体，`owner_id` 是归属**唯一真源**（增量只是搬运工，无权限概念）；
/// - 流程单独立在 `a11_flow.db`（见 [`FLOW_SCHEMA`]），中心库只保留 `resource_migrations`
///   六步移交状态机；流程单本层名单由 `flow_targets`（`(owner_id,id,to_id)`）表达。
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
         -- 资源移交单（六步协议的状态机）。id 与流程单 id 同值，一对一；
         -- 单子本层目标由流程库 flow_targets 表达（老终端 → 服务器 → 新终端），本表只记阶段与负载。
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
        -- 流程单已独立到流程库 flow.flows（§九·补二，5 列单表）；旧 12 列
        -- main.flows / flow_steps 于批次3 移除，A11服务与盘古均不再建。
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

/// 瘦身版资源调度中心主 schema（阶段二，须盘古重建库，不做在线迁移）。
///
/// 相对现行 `IDENTITY_SCHEMA` 的差异：
/// - `terminals` 24 列 → 11 列：保留 4 认定锚点（id/machine_guid/system_uuid/cpu）
///   + 归属（owner/owner_suffix；部门走 department_members 反查）+ 状态审计（state/edit_mask/last_hello/audit）
///   + `llm_option`（大模型资源类型 ID / 0=无，用户对软件配置的决定，2026-12-29）；
/// - 14 个资产参数列外迁到资源库 `res.it_assets`（列集与现行一致，由A11服务
///   `api_resource` 幂等建表、IT 增量投影写入；见定稿 4.3/7.2）；
/// - `monitors` 整表外迁到 `res.monitors`（见 [`RESOURCE_SCHEMA_SLIM`]）；
/// - `terminal_macs` / `terminal_disks` 保留（认定锚点表，不外迁）。
pub const IDENTITY_SCHEMA_SLIM: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS users (
             id INTEGER PRIMARY KEY,
             password TEXT NOT NULL,
             name TEXT NOT NULL DEFAULT '',
             phone TEXT NOT NULL DEFAULT '',
             email TEXT DEFAULT '',
             primary_dept INTEGER NOT NULL DEFAULT __DEPT_ROOT__
         );
         CREATE TABLE IF NOT EXISTS departments (
             id INTEGER PRIMARY KEY,
             name TEXT NOT NULL DEFAULT '',
             parent_id INTEGER NOT NULL DEFAULT __DEPT_ROOT__,
             kind INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS relations (
             from_id INTEGER NOT NULL,
             to_id INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_relations_to ON relations(to_id);
         CREATE INDEX IF NOT EXISTS idx_relations_from ON relations(from_id);
         CREATE VIEW IF NOT EXISTS v_relations AS
             SELECT from_id, to_id,
                    CASE WHEN ((from_id >> 48) & 0x3FFF) = 4 THEN 1 ELSE 2 END AS rel_kind
             FROM relations;
         CREATE VIEW IF NOT EXISTS department_members AS
             SELECT u.id AS user_id, u.primary_dept AS dept_id FROM users u
             UNION ALL
             SELECT r.from_id AS user_id, r.to_id AS dept_id FROM v_relations r
              WHERE r.rel_kind = 2;
         CREATE TABLE IF NOT EXISTS terminals (
             -- 认定锚点（id 为第一锚点，其余验证 id 匹配性；机器产生、无人工干预）
             id INTEGER PRIMARY KEY,                  -- 领域 Id（kind=Terminal + 建档时间低 48 位）
             machine_guid BLOB NOT NULL DEFAULT x'',  -- 128 位 UUID 压 BLOB(16)
             system_uuid BLOB NOT NULL DEFAULT x'',   -- 128 位 UUID 压 BLOB(16)
             cpu INTEGER NOT NULL DEFAULT 0,          -- cpu_id = ProcessorId 的 i64 位模式
             -- 归属（不随资产外迁：owner 决定设备写权与权限归属，2026-12-05 定调）
             owner INTEGER NOT NULL DEFAULT 0,        -- 用户 id（领域 Id 原始 i64），标签印「责任人」；部门走 department_members 反查
             owner_suffix TEXT NOT NULL DEFAULT '',   -- 责任人后缀：（公用）/投标专用等
             -- 状态与审计
             state INTEGER NOT NULL DEFAULT 0,        -- 状态位（bit0 核实异常/bit1 软件ID变化/bit2 无终端ID拦截）
             edit_mask INTEGER NOT NULL DEFAULT 0,    -- 资产字段人工「改+确认」进度位；0=全部未确认
             last_hello INTEGER NOT NULL DEFAULT 0,   -- 最近握手时间，内部 i64 毫秒
             audit TEXT NOT NULL DEFAULT '[]',        -- 事件流水 JSON（append-only，IT 核实依据）
             -- 大模型选项（2026-12-29 定调）：用户对软件配置的决定，非 IT 源库属性。
             -- 0=无（默认，IT 增量投影新设备时自动填 0）；否则为大模型资源类型 ID
             -- RESOURCE_ID_LOCAL_LLM（Resource kind 0x0002 + time=6 = 562949953421318）。
             -- project_sources 设备锚点 UPSERT 不触及本列，服务器上报改值不被全量包冲掉。
             llm_option INTEGER NOT NULL DEFAULT 0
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

/// IT 源库表结构（`a11_it.db`，盘古先建）：**资源调度中心压缩前的全部字段**。
/// IT 资产附表（认定锚点）：macs / disks。
///
/// 2026-12-14 收口：IT 资源副本在服务器上只有增量链 `chain.deltas`（resource_id=IT 锚点，0 包含全部资产信息），
/// `it_terminals` / `monitors` / `it_assets` 三张关系副本表已废除。macs / disks 不是
/// 资产副本，而是设备重装/克隆识别的实时锚点（握手直接读写），留在中心 main。
pub const IT_SOURCE_SCHEMA: &str = "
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
         CREATE INDEX IF NOT EXISTS idx_terminal_macs_tid ON terminal_macs(terminal_id);
         CREATE INDEX IF NOT EXISTS idx_terminal_disks_tid ON terminal_disks(terminal_id);";

/// 认定锚点建库 SQL（并入调度中心 main，取代旧 res 别名）。
///
/// 仅建 terminal_macs / terminal_disks 两张认定锚点表；资产副本（it_terminals /
/// monitors / it_assets）已废除，资产信息随 0 包进 chain.deltas。建库与 ensure_tables 共用。
pub fn it_ledger_schema() -> String {
    IT_SOURCE_SCHEMA.to_string()
}

/// 把根节点常量展开到建库 SQL（避免 schema 里出现裸 0）。
/// 视图体内表名有意不限定 schema：SQLite 视图在自身所属库中解析表，跨库引用会报 malformed schema。
pub fn identity_schema() -> String {
    // 资源调度中心 = 派生副本（users/departments/terminals 瘦身）；人事表已外迁人事源库。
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

/// IT 源库建库 SQL（限定到 `res` schema）。
///
/// `a11_it.db` 是**盘古本地 IT 源库**：开天抓本机设备写这里的完整 terminals；
/// 它不移交给服务器（服务器侧 IT 资源只有 chain 增量链，故 `open_db_at` 不挂 res）。
/// 结构 = 完整 24 列 terminals + 认定锚点 macs/disks，必须用 full 版——
/// `a11_terminal::seed_local_terminal` 写的是 cpu_model/brand_model/memory 等全部资产列，
/// slim 10 列副本装不下（slim 版只用于中心库，不影响本源库）。
pub fn it_source_schema() -> String {
    // 复用 full 版身份结构（压缩前），把建表/索引/视图 CREATE 限定到 res schema；
    // 视图体内表名不限定，由 SQLite 在 res 库内解析。
    let raw = IDENTITY_SCHEMA.replace("__DEPT_ROOT__", &DEPARTMENT_ROOT_ID.to_string());
    qualify_create(&raw, "res")
}

// ============================================================
// 架构定调（2026-12-14）：三源 + 一中心 + 一链 + 一会话。
// - 三源：人事 a11_hr.db / IT a11_it.db / 信息中心 a11_info.db，拥有者本地保存；
// - 一中心：资源调度中心 a11_center.db（原权限中心），拥有者=服务器，
//   投影三源副本 + 资源模型（流程/授权）+ 资源—用户读取授权表；
// - 一链：a11_chain.db，三条增量链从 0 id 至今全量保存，既是同步通道也是备份数据；
// - 一会话：a11_message.db 独立。
// 第一批先建库定稿结构，中心库内 app_log 运行副本继续服务、SQL 仍读写 main，
// 行为零变化；下一批把 SQL 前缀迁到 info.、并把保存链路改为产增量上传。
// ============================================================

/// 信息中心源库表结构（独立 db：`a11_info.db`，别名 `info`）。
///
/// `app_log` 的真源：盘古建库写第一条建库审计，A11服务续写，管理口/盘古预览读。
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
/// 2026-12-15 定稿：原四张 `{scope}_chain` 合并为单表 `deltas`，彻底去 scope，
/// 按 `resource_id`（包级锚点的 wire 串，见 [`crate::model::block_id_to_wire`]）做
/// 逻辑分区——scope 只是锚点的显示别名，同一件事不留两套标识。Delta 的四个协议
/// 字段 `resource_id / id / next_id / payload` 摊成列——读出一行即可拼回增量；
/// 列名 `id`（区间起点，原 `start`）、`payload`（整包 JSON，原 `block`）。
/// `seq` 递增即链序，`target_user` 支持盘古定向分发。
/// - `deltas_history`：全量包（`id` 起点为 0）到达时当前链整表归档；
/// - `cursors`：按 (resource_id, principal_id) 记录读者游标，供跳号场景续读。
/// 结构与A11服务的增量读写（`api_resource` / `api_sync` / `api_dispatch`）共用同一份。
pub const CHAIN_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS deltas (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             resource_id TEXT NOT NULL,
             id TEXT NOT NULL,
             next_id TEXT NOT NULL,
             payload TEXT NOT NULL,
             device_id TEXT NOT NULL DEFAULT '',
             uploader TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL,
             target_user INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS deltas_history (
             seq INTEGER NOT NULL,
             resource_id TEXT NOT NULL,
             id TEXT NOT NULL,
             next_id TEXT NOT NULL,
             payload TEXT NOT NULL,
             device_id TEXT NOT NULL DEFAULT '',
             uploader TEXT NOT NULL DEFAULT '',
             created_at INTEGER NOT NULL,
             target_user INTEGER NOT NULL DEFAULT 0,
             archived_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS cursors (
             resource_id TEXT NOT NULL,
             principal_id INTEGER NOT NULL DEFAULT 0,
             last_seq INTEGER NOT NULL DEFAULT 0,
             PRIMARY KEY (resource_id, principal_id)
         );
         CREATE INDEX IF NOT EXISTS idx_deltas_resource_seq ON deltas(resource_id, seq);";

/// 增量链库建库 SQL（限定到 `chain` schema，单表 `deltas`）。
pub fn chain_schema() -> String {
    qualify_create(CHAIN_SCHEMA, "chain")
}

/// 流程库建库 SQL：流程独立成库，流程单表 `flows` + 本层目标表 `flow_targets`
/// + 回程表 `flow_returns`（返发起人的消息）。
///
/// - `flows`：`owner_id + id` 才是完整流程 id（`id` 仅在 owner 域内编号，自带创建时间）；
///   `type_id` 插件 id；`logic` 汇聚逻辑（`any` = 回 1 就过 / `all` = 都过才过）；
///   `payload` 业务正文（服务器不解析）。
/// - `flow_targets`：本层名单集合（一个目标一行，1 对 1 / 1 对多同表），过一个少一个；
///   集合空即本层完。行随流程单一起删，不建时间轴、不留副本。
/// - `flow_returns`：回程表（返发起人的消息独立成表），参考 `chain.deltas` 的全量包语义——
///   每次变化写一份 0 全量包（`id='0'`、`next_id`=变化时刻 wire、`payload`=当前结果快照整包），
///   同一流程只保留最新一份（`UNIQUE(owner_id, flow_id)`，旧稿直接替换，不留历史）。
///   回程表不随流程单删除：流程闭环后终局快照仍留待发起人上线拉取，拉取后即消费清除。
pub const FLOW_SCHEMA: &str = "
         CREATE TABLE IF NOT EXISTS flows (
             owner_id INTEGER NOT NULL,         -- 拥有人（开单人，完整流程 id 的组成部分）
             id INTEGER NOT NULL,               -- 建单生成（kind=Flow 0x0011），owner 域内编号
             type_id INTEGER NOT NULL,          -- 插件 id（同资源类型作用）
             logic TEXT NOT NULL DEFAULT 'all', -- 汇聚逻辑：any=回1就过，all=都过才过
             payload TEXT NOT NULL DEFAULT '',  -- 业务正文（服务器不解析）
             PRIMARY KEY (owner_id, id)
         );
         CREATE TABLE IF NOT EXISTS flow_targets (
             owner_id INTEGER NOT NULL,         -- 所属流程单 owner_id
             id INTEGER NOT NULL,               -- 所属流程单 id
             to_id INTEGER NOT NULL,            -- 本层目标对象（一人一行；1 对 1 / 1 对多）
             PRIMARY KEY (owner_id, id, to_id)
         );
         CREATE TABLE IF NOT EXISTS flow_returns (
             seq INTEGER PRIMARY KEY AUTOINCREMENT, -- 链序（每次变化一份全量包）
             owner_id INTEGER NOT NULL,         -- 回程收件人：发起人（流程 owner_id）
             flow_id INTEGER NOT NULL,          -- 流程单 id（owner_id+flow_id = 完整流程 id）
             id TEXT NOT NULL DEFAULT '0',      -- Delta 区间起点：全量包恒 '0'
             next_id TEXT NOT NULL,             -- Delta 区间终点：变化时刻 wire
             payload TEXT NOT NULL,             -- 当前结果快照整包（服务器不解析）
             created_at INTEGER NOT NULL,
             UNIQUE (owner_id, flow_id)
         );
         CREATE INDEX IF NOT EXISTS idx_flows_owner ON flows(owner_id);
         CREATE INDEX IF NOT EXISTS idx_flows_type ON flows(type_id);
         CREATE INDEX IF NOT EXISTS idx_flow_targets_to ON flow_targets(to_id);
         CREATE INDEX IF NOT EXISTS idx_flow_returns_owner ON flow_returns(owner_id, seq);";

/// 流程库建库 SQL（限定到 `flow` schema，`flows` + `flow_targets` + `flow_returns`）。
pub fn flow_schema() -> String {
    qualify_create(FLOW_SCHEMA, "flow")
}
