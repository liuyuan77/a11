//! ID 类型枚举（粗分类）
//!
//! # 值域
//!
//! ```text
//! kind 值（14 位有效，bit 61 ~ 48）：
//!
//! 0x0000  User          PANGU + 用户
//! 0x0001  Terminal      终端（设备）
//! 0x0002  Resource      资源实例
//! 0x0003  ResourceKind  资源类型定义
//! 0x0004  Department    部门（独立 departments 表，自包含 parent_id + 成员表）
//! 0x0005  Log           运行日志·通用（兼容旧数据；app_log 时间编码在低 48 位）
//! 0x0006  LogBoot       运行日志·启动诊断（app_log；source=boot，时间编码在低 48 位）
//! 0x0007  LogAudit      运行日志·业务审计（app_log；source=audit，时间编码在低 48 位）
//! 0x0008  Monitor       显示器（独立资产，monitors 表）
//! 0x0009  Mac           MAC 地址（terminal_macs 表，辅助指纹）
//! 0x000A  Disk          硬盘序列号（terminal_disks 表，辅助指纹）
//! 0x000B  Staff         员工档案（hr_staff；以 user_id 为锚，不另发 id）
//! 0x000C  Contract      合同/协议记录（hr_contract）
//! 0x000D  Position      职务履历（hr_position）
//! 0x000E  Change        人员变动（hr_change）
//! 0x000F  Certificate   职称/注册证书（hr_certificate）
//! 0x0010  Server        服务器实例（time-id 生成，部署时固化；多实例各一个 Server:id）
//! 0x0011  Flow          流程实例（临时资源：体量小、全量包、move 语义流转）
//! 0x0012  Group         组（会话 / 项目；不再承载部门）
//! 0x0013  Delta         增量区间端点（增量链游标 id，不落实体表）
//!
//! 0x3FFF  （保留，不分配）  它同时是提取 kind 的掩码满值 `(id>>48)&0x3FFF`，
//!                        留作"非法 / 通配"哨兵；`from_u16(0x3FFF)` 必须返回 None。
//! ```
//!
//! **分配清单**：知识库 `01-项目/A11-EPC平台/文档/IdKind分配清单.md`。
//! 新增 kind 必须同步三处——枚举值、`from_u16`、本文件测试里的 `ALL_KINDS`，
//! 再加清单文档一行；`test_no_duplicate_values` 会挡住重复与漏登记。
//!
//! # 完整编码布局
//!
//! ```text
//! i64（64 位）：
//!   bit 63      : 0（符号位，恒 0）
//!   bit 62      : 0（时间压缩标记，恒 0；为 1 时启用压缩，暂不实现）
//!   bit 61 ~ 48 : kind（14 位）
//!   bit 47 ~ 0  : time（48 位毫秒）
//! ```
//!
//! # 各类型的语义
//!
//! ## User（0x0000）：PANGU + 用户
//!
//! ```text
//! time == 11 → PANGU（系统内置 11 号用户）
//! time == 0  → 无资源哨兵（非真人用户）
//! time == 1  → 资产匿名号（非真人用户）
//! 其余       → 普通用户
//! ```
//!
//! **PANGU 也可以登录。** 它的身份是双重的：
//!
//! - **硬编码部分**：程序里写死的系统身份（创世、托管、救世者）
//!   - 用户名 / 密码常量
//!   - 应急代码路径
//!   - 不受数据库删除影响
//!
//! - **登录部分**：作为 `users` 表的一条记录（`id = 11`）
//!   - 可以走正常登录流程
//!   - 登录后是普通用户视角
//!   - 数据库记录可被删除（硬编码仍在）
//!
//! PANGU 与普通用户的区别只在 `time == 11`（特殊值），
//! 登录能力、权限校验、审计记录与普通用户一致。
//!
//! ## Terminal（0x0001）：终端
//!
//! 终端是独立实体，`time` 是终端注册时刻。
//!
//! - 终端的归属（终端 → 用户）通过 `terminals.owner_id` 表达
//! - 终端的登录记录（用户 → 终端）通过 `terminal_login` 表表达
//!
//! 终端移交只改 `terminals.owner_id`，ID 不变。
//!
//! ## Resource（0x0002）：资源实例
//!
//! 资源实例是具体的一份数据，如“企业通讯录”、“项目 A 通讯录”、
//! “厂房设计图”、“请假流程”等。
//!
//! - 资源类型通过 `resources.resource_kind_id` 指向 `ResourceKind`
//! - 资源归属通过 `resources.parent_id`（组或用户）表达
//!
//! ## ResourceKind（0x0003）：资源类型定义
//!
//! 资源类型是元数据，描述“这类资源长什么样、怎么存”。
//!
//! 资源类型是数据，不是枚举：
//!
//! - 新增类型只需插入一条记录
//! - 不改代码、不重新编译
//! - 类型定义包含：名称、解码器标识、存储方式、结构 schema
//!
//! ```text
//! 通讯录（ResourceKind）
//!   ├── 企业通讯录（Resource 实例）
//!   ├── 项目 A 通讯录（Resource 实例）
//!   └── 项目 B 通讯录（Resource 实例）
//!
//! 图纸（ResourceKind）
//!   ├── 厂房设计图（Resource 实例）
//!   └── 结构图（Resource 实例）
//! ```
//!
//! ## Department（0x0004）：部门
//!
//! 部门是独立实体，与 Group 分开：部门树走 `departments.parent_id`，
//! 用户归属走 `department_members(user_id, dept_id)`；不写 `relations`，
//! 也不在 `users` 表里放 dept 文本列。
//!
//! 根部门的 `parent_id` 也必须是本 kind：`DEPARTMENT_ROOT_ID = 0x0004 << 48`
//! （高位 Department、低位 time=0），不能用裸 `0`（裸 0 的 kind 是 User/PANGU）。
//!
//! ## Group（0x0012）：组
//!
//! 组用于会话 / 项目 / 资源归属，**不再承载部门**。
//!
//! - 组的事实拥有者通过 `groups.owner_id`（用户）表达
//! - 组的层级（子组 → 父组）通过 `org_edges` 表达
//! - 资源归组通过 `resources.parent_id` 表达
//!
//! # 关系存储对照
//!
//! | 关系 | 存储位置 | 语义 |
//! |------|---------|------|
//! | 终端归属 | `terminals.owner_id` | 终端 → 用户 |
//! | 终端登录 | `terminal_login` | 用户 → 终端（登录记录） |
//! | 资源类型 | `resources.resource_kind_id` | 资源实例 → 资源类型 |
//! | 资源归属 | `resources.parent_id` | 资源 → 组 / 用户 |
//! | 组的 owner | `groups.owner_id` | 组 → 用户 |
//! | 部门层级 | `departments.parent_id` | 子部门 → 父部门 |
//! | 部门成员 | `department_members` | 用户 → 部门 |
//! | 组织结构 | `org_edges` | 用户 → 组、子组 → 父组 |
//!
//! **归属用字段内联（`owner_id` / `parent_id` / `resource_kind_id`），
//! 只有组织层级（`org_edges`）和登录记录（`terminal_login`）用独立表。**
//!
//! # 权限分层
//!
//! ```text
//! 类型级：对 ResourceKind 的权限，决定"能不能创建这类资源"
//! 实例级：对 Resource 的权限，决定"能不能读/写这个实例"
//! ```
//!
//! # 扩展性
//!
//! 资源细分不扩展 kind 枚举，而是新增 `ResourceKind` 记录。
//! `IdKind` 只放长期稳定的粗分类（当前 7 个：含日志 Log）。
//!
//! 未来需要新的大类（如“流程节点”、“归档”等）时，
//! 在 `0x0013 ~ 0x3FFE` 之间按序分配（不得跳号、不得回收复用）；
//! `0x3FFF` 永久保留，不分配给任何实体。

// ============================================================
// IdKind
// ============================================================

/// ID 类型（14 位有效值）
///
/// `IdKind` 是 `Id` 的内部组成部分，只做 14 位分类编码，不单独参与序列化——
/// `Id` 自身序列化为 base64 字符串（内含 i64 位编码，kind 已含在其中）。
/// 因此此处**不派生** `Serialize` / `Deserialize`，避免多出一套独立 wire 表示。
#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdKind {
    /// PANGU + 用户
    ///
    /// - `time == 11`：PANGU（系统内置 11 号用户，可登录）
    /// - `time == 0` / `1`：无资源哨兵 / 资产匿名号（非真人）
    /// - 其余：普通用户
    User = 0x0000,

    /// 终端
    ///
    /// 归属通过 `terminals.owner_id`，登录通过 `terminal_login`。
    Terminal = 0x0001,

    /// 资源实例
    ///
    /// 类型通过 `resources.resource_kind_id` 指向 `ResourceKind`，
    /// 归属通过 `resources.parent_id`。
    Resource = 0x0002,

    /// 资源类型定义
    ///
    /// 描述一种资源类型的元数据。新增类型只需插记录，不改代码。
    ResourceKind = 0x0003,

    /// 部门
    ///
    /// 独立表 `departments`（parent_id 自含层级）+ `department_members`（成员）。
    Department = 0x0004,

    /// 运行日志·通用（兼容旧数据）
    ///
    /// 资源库 `app_log.id`：高 14 位是 kind，低 48 位为记录时间（内部 i64 毫秒），
    /// 时间直接编码进 id，不再单设 ts 列。同一毫秒多条由 TimeId 单调生成器递增区分。
    /// 新日志按来源使用更精确的 [`Self::LogBoot`] / [`Self::LogAudit`]；本值仅用于
    /// 读取迁移前 source 未细分的旧记录，不再新写入。
    Log = 0x0005,

    /// 运行日志·启动诊断（对应 app_log.source=boot）
    ///
    /// 与 [`Self::Log`] 共用编码布局；区别仅在高 14 位 kind，便于按类型查询/归档。
    LogBoot = 0x0006,

    /// 运行日志·业务审计（对应 app_log.source=audit）
    ///
    /// 与 [`Self::Log`] 共用编码布局；区别仅在高 14 位 kind，便于按类型查询/归档。
    LogAudit = 0x0007,

    /// 显示器（独立资产项，与主机多对 1）
    ///
    /// `monitors.id`：高 14 位 kind + 低 48 位建档时间；资产编号为普通唯一列 `asset_no`。
    Monitor = 0x0008,

    /// MAC 地址（终端辅助指纹，与主机多对 1）
    ///
    /// `terminal_macs.id`：高 14 位 kind + 低 48 位建档时间；`mac` 存 48 位 i64 压缩值；
    /// `net_type` 0=有线（默认）/1=无线；id 先后即先有线后无线、同类按 MAC 值升序的录入顺序。
    Mac = 0x0009,

    /// 硬盘序列号（终端辅助指纹，与主机多对 1）
    ///
    /// `terminal_disks.id`：高 14 位 kind + 低 48 位建档时间；`capacity` 存规正后的显示值，
    /// `disk_type` 0=机械（默认）/1=固态；id 先后即固态优先、容量降序的录入顺序。
    Disk = 0x000A,

    /// 员工档案（人事库 `hr_staff`；主表以 user_id 为锚，通常不另发 Staff id，本 kind reserved）
    Staff = 0x000B,

    /// 合同/协议记录（`hr_contract.id`）
    Contract = 0x000C,

    /// 职务履历（`hr_position.id`）
    Position = 0x000D,

    /// 人员变动（`hr_change.id`）
    Change = 0x000E,

    /// 职称/注册证书（`hr_certificate.id`）
    Certificate = 0x000F,

    /// 服务器实例（身份库内部资源的拥有人 / 增量读者）
    ///
    /// 用 time-id 生成：部署时生成一次并**持久化**为自己的 `Server:id`，
    /// 多实例各占一个、各存自己的增量游标。低 48 位是真毫秒时间，
    /// 可直接被 `datetime_of_id` 还原；不搞 max 递减、也不从 1 开始。
    /// 11 号（PANGU）是万物起源的初始拥有人，移交模块实现后身份库
    /// 的 own 从 11 号移交给本机 `Server:id`。
    Server = 0x0010,

    /// 流程实例（**临时资源**，与完整 `Resource` 分开）
    ///
    /// - 类型仍用 [`Self::ResourceKind`] 记录（请假流程 = 一个类型 / 模板，
    ///   `storage_mode = full`），流程只是该类型下的一个实例；
    /// - 体量小 → **全量包**传输，无补包、无增量合并；
    /// - 读者只读、不提修改建议；**到你了你能改，过你了你已放弃权利**
    ///   （Rust move 语义：同一时刻只有一个持有者）；
    /// - 因写权单点、单向、瞬时，**不走资源移交的六步原子协议**；
    /// - 流转是一个轮回：认可 / 部分接收 / 全盘否定都回到发起人，
    ///   发起人可抛弃、也可修正后二次发起。
    Flow = 0x0011,

    /// 组
    ///
    /// 会话 / 项目共用本 kind（**不另开 Conversation kind**）：群是主体
    /// （principal，有成员、可进 `relations` 层级），会话是客体
    /// （`resources` 里的一行，owner = `Server:id`，读者走 read 行）。
    /// 一个群可挂多个会话资源，故群 id 与会话 id 必须分开。
    ///
    /// 事实拥有者通过 `groups.owner_id`，层级通过 `org_edges`，
    /// 资源归组通过 `resources.parent_id`。
    ///
    /// **编号 0x0012，不用 0x3FFF**：0x3FFF 是 14 位满值、又是提取 kind 的
    /// 掩码本身，占用它会让"未知 kind"无法表示，也堵死通配哨兵。
    Group = 0x0012,

    /// 增量区间端点
    ///
    /// `Delta.id` / `Delta.next_id` 的专用 kind：增量链版本游标，不指向实体，
    /// 不落任何业务表。独立占号后，端点 id 与实体 id 按 kind 一眼可分，
    /// 也避免端点与 User / Resource 等真实实体撞域。
    Delta = 0x0013,
}

// ============================================================
// 构造与查询
// ============================================================

impl IdKind {
    /// 从 14 位值构造
    pub fn from_u16(bits: u16) -> Option<Self> {
        match bits {
            0x0000 => Some(Self::User),
            0x0001 => Some(Self::Terminal),
            0x0002 => Some(Self::Resource),
            0x0003 => Some(Self::ResourceKind),
            0x0004 => Some(Self::Department),
            0x0005 => Some(Self::Log),
            0x0006 => Some(Self::LogBoot),
            0x0007 => Some(Self::LogAudit),
            0x0008 => Some(Self::Monitor),
            0x0009 => Some(Self::Mac),
            0x000A => Some(Self::Disk),
            0x000B => Some(Self::Staff),
            0x000C => Some(Self::Contract),
            0x000D => Some(Self::Position),
            0x000E => Some(Self::Change),
            0x000F => Some(Self::Certificate),
            0x0010 => Some(Self::Server),
            0x0011 => Some(Self::Flow),
            0x0012 => Some(Self::Group),
            0x0013 => Some(Self::Delta),
            // 0x3FFF 保留：掩码满值 + 通配哨兵，故意不映射任何实体。
            _ => None,
        }
    }

    /// 取 14 位值
    pub fn to_u16(self) -> u16 {
        self as u16
    }

    // ============================================================
    // 粗分类判断
    // ============================================================

    /// 是否是 User 类（PANGU 或用户）
    pub fn is_user_kind(self) -> bool {
        matches!(self, Self::User)
    }

    /// 是否是终端
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Terminal)
    }

    /// 是否是资源实例
    pub fn is_resource(self) -> bool {
        matches!(self, Self::Resource)
    }

    /// 是否是资源类型定义
    pub fn is_resource_kind(self) -> bool {
        matches!(self, Self::ResourceKind)
    }

    /// 是否是部门
    pub fn is_department(self) -> bool {
        matches!(self, Self::Department)
    }

    /// 是否是运行日志记录（通用 / 启动诊断 / 业务审计三类都算）
    pub fn is_log(self) -> bool {
        matches!(self, Self::Log | Self::LogBoot | Self::LogAudit)
    }

    /// 是否是服务器实例
    pub fn is_server(self) -> bool {
        matches!(self, Self::Server)
    }

    /// 是否是流程实例（临时资源）
    pub fn is_flow(self) -> bool {
        matches!(self, Self::Flow)
    }

    /// 由 app_log.source 选日志类型的 kind：boot → [`Self::LogBoot`]，其余 → [`Self::LogAudit`]。
    ///
    /// 只用于新写入；迁移前的旧行保留 `Log`（0x0005）兼容。
    pub fn for_log_source(source: &str) -> Self {
        if source == "boot" {
            Self::LogBoot
        } else {
            Self::LogAudit
        }
    }

    /// 是否是组
    pub fn is_group(self) -> bool {
        matches!(self, Self::Group)
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// 全部 kind 的唯一登记表（代码侧真源）。新增 kind 必须同时改三处：
    /// 枚举值、`from_u16`、本数组；再到知识库 `IdKind分配清单.md` 登记一行。
    /// 下面三条守护测试会挡住重复、漏登记、跳号与占用保留位。
    const ALL_KINDS: [IdKind; 20] = [
        IdKind::User,
        IdKind::Terminal,
        IdKind::Resource,
        IdKind::ResourceKind,
        IdKind::Department,
        IdKind::Log,
        IdKind::LogBoot,
        IdKind::LogAudit,
        IdKind::Monitor,
        IdKind::Mac,
        IdKind::Disk,
        IdKind::Staff,
        IdKind::Contract,
        IdKind::Position,
        IdKind::Change,
        IdKind::Certificate,
        IdKind::Server,
        IdKind::Flow,
        IdKind::Group,
        IdKind::Delta,
    ];

    #[test]
    fn test_roundtrip() {
        for k in ALL_KINDS {
            assert_eq!(IdKind::from_u16(k.to_u16()), Some(k));
        }
    }

    /// 守护：kind 常量绝不重叠。
    ///
    /// 三条一起成立才算合法：
    /// 1. 数组内两两值不同；
    /// 2. 每个 kind 都能被 `from_u16` 还原；
    /// 3. `from_u16` 不会返回数组之外的 kind（枚举漏登记）。
    #[test]
    fn test_no_duplicate_values() {
        let mut seen: std::collections::BTreeMap<u16, IdKind> = std::collections::BTreeMap::new();
        for k in ALL_KINDS {
            if let Some(prev) = seen.insert(k.to_u16(), k) {
                panic!(
                    "kind 值重叠：{:?} 与 {:?} 都是 0x{:04X}",
                    prev,
                    k,
                    k.to_u16()
                );
            }
        }
        for k in ALL_KINDS {
            assert_eq!(
                IdKind::from_u16(k.to_u16()),
                Some(k),
                "from_u16 缺少 {:?}",
                k
            );
        }
        for bits in 0u16..=0x3FFF {
            if let Some(k) = IdKind::from_u16(bits) {
                assert!(
                    ALL_KINDS.contains(&k),
                    "from_u16(0x{bits:04X}) => {k:?} 未登记到 ALL_KINDS"
                );
            }
        }
    }

    #[test]
    fn test_values() {
        assert_eq!(IdKind::User as u16, 0x0000);
        assert_eq!(IdKind::Terminal as u16, 0x0001);
        assert_eq!(IdKind::Resource as u16, 0x0002);
        assert_eq!(IdKind::ResourceKind as u16, 0x0003);
        assert_eq!(IdKind::Department as u16, 0x0004);
        assert_eq!(IdKind::Log as u16, 0x0005);
        assert_eq!(IdKind::LogBoot as u16, 0x0006);
        assert_eq!(IdKind::LogAudit as u16, 0x0007);
        assert_eq!(IdKind::Monitor as u16, 0x0008);
        assert_eq!(IdKind::Mac as u16, 0x0009);
        assert_eq!(IdKind::Disk as u16, 0x000A);
        assert_eq!(IdKind::Staff as u16, 0x000B);
        assert_eq!(IdKind::Contract as u16, 0x000C);
        assert_eq!(IdKind::Position as u16, 0x000D);
        assert_eq!(IdKind::Change as u16, 0x000E);
        assert_eq!(IdKind::Certificate as u16, 0x000F);
        assert_eq!(IdKind::Server as u16, 0x0010);
        assert_eq!(IdKind::Flow as u16, 0x0011);
        assert_eq!(IdKind::Group as u16, 0x0012);
    }

    #[test]
    fn test_unknown() {
        assert_eq!(IdKind::from_u16(0x0010), Some(IdKind::Server));
        assert_eq!(IdKind::from_u16(0x1000), None);
        assert_eq!(IdKind::from_u16(0x3FFE), None);
        // 0x3FFF 是保留哨兵：既是掩码满值，也要能表示"非法 / 通配"，故不得有实体。
        assert_eq!(IdKind::from_u16(0x3FFF), None);
        assert_eq!(IdKind::from_u16(0xFFFF), None);
    }

    /// 守护：保留位不得被任何实体占用。
    ///
    /// `0x3FFF` 是提取 kind 的掩码满值（`(id >> 48) & 0x3FFF`），
    /// 一旦有实体取这个值，"未知 kind" 与 "该实体" 就无法区分。
    #[test]
    fn test_reserved_bits_not_assigned() {
        for k in ALL_KINDS {
            assert_ne!(
                k.to_u16(),
                0x3FFF,
                "{:?} 占用了保留位 0x3FFF（该位留作非法/通配哨兵）",
                k
            );
        }
        assert_eq!(IdKind::from_u16(0x3FFF), None);
    }

    /// 守护：编号连续、不跳号，便于人肉核对清单。
    #[test]
    fn test_no_gaps() {
        let mut bits: Vec<u16> = ALL_KINDS.iter().map(|k| k.to_u16()).collect();
        bits.sort_unstable();
        for (i, b) in bits.iter().enumerate() {
            assert_eq!(*b, i as u16, "kind 编号出现跳号：期望 0x{i:04X}，实际 0x{b:04X}");
        }
    }

    #[test]
    fn test_all_within_14_bits() {
        for k in ALL_KINDS {
            assert!(k.to_u16() <= 0x3FFF, "kind {:?} exceeds 14 bits", k);
        }
    }

    #[test]
    fn test_classification() {
        assert!(IdKind::User.is_user_kind());
        assert!(IdKind::Terminal.is_terminal());
        assert!(IdKind::Resource.is_resource());
        assert!(IdKind::ResourceKind.is_resource_kind());
        assert!(IdKind::Department.is_department());
        assert!(IdKind::Log.is_log());
        assert!(IdKind::LogBoot.is_log());
        assert!(IdKind::LogAudit.is_log());
        assert!(IdKind::Flow.is_flow());
        assert!(IdKind::Group.is_group());
    }

    #[test]
    fn test_log_kind_from_source() {
        assert_eq!(IdKind::for_log_source("boot"), IdKind::LogBoot);
        assert_eq!(IdKind::for_log_source("audit"), IdKind::LogAudit);
        assert_eq!(IdKind::for_log_source(""), IdKind::LogAudit);
    }

    #[test]
    fn test_no_overlap() {
        assert!(!IdKind::User.is_terminal());
        assert!(!IdKind::Resource.is_resource_kind());
        assert!(!IdKind::Group.is_user_kind());
    }
}