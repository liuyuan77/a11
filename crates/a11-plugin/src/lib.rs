//! a11-plugin：资源类型插件契约（骨架）。
//!
//! # 核心口径（2026-12-11 定稿）
//!
//! - **插件号 = `resource_types.id`**，是数据表记录（id / code / name /
//!   storage_mode / schema_json）。新增一种资源类型 = 插一行，不改代码不重编译。
//! - **内置 `IdKind`（0x0000~0x0012）不是插件**：User / Terminal / Resource /
//!   Department / Server / Flow / Group 等完全集成在代码里，没有插件、不进注册表。
//! - **网页版**走 `Delta` 定制解码，用不了插件；**A11桌面**按
//!   `resource_types.id` 装载插件。
//! - **Delta 是统一通信底座**，`Delta.id == 0` 即全量包，无需其它标记。
//!
//! # 本阶段范围（骨架优先）
//!
//! 只提供编译期 `Plugin` trait + 静态注册表 `PluginRegistry` + 资源类型清单
//! `ResourceTypeView`。插件以进程内静态实现先验证"按类型装载"链路；
//! 独立 exe 外挂 + IPC 协议留到下一阶段。
//!
//! 现在两个外挂（信息设备工具等）仍可独立双击运行；待 IPC 阶段再统一为
//! `--managed` / `--standalone` 双模式。

pub mod external;
pub mod ipc;
pub mod managed;
pub mod sync;

pub use external::{ExternalPlugin, IT_OWNER_CAPABILITIES, RES_IT_TYPE_ID};
pub use ipc::{HostMsg, PluginMsg};
pub use managed::{HostLink, PluginSupervisor, StreamLink, SyncError};
pub use sync::{
    ActivationCoordinator, ActivationGate, CoordinatorError, GateError, PrepareOutcome,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// 资源类型清单项：对应 `main.resource_types` 一行，供A11服务下发给A11桌面装载插件。
///
/// `id` 即插件号（`resource_types.id`），用十进制串承载避免前端精度丢失（与
/// 项目其它 id 线路口径一致）。`code` 是稳定类型代号（res_it / res_hr / …）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceTypeView {
    /// 资源类型 id（= 插件号），十进制串。
    pub id: String,
    /// 稳定类型代号，如 res_it / res_hr / res_identity。
    pub code: String,
    /// 展示名。
    pub name: String,
    /// 存储策略：1 增量（过程物）/ 2 全量（结果物）。
    pub storage_mode: i64,
    /// 结构 schema（JSON 串，可空）。
    #[serde(default)]
    pub schema_json: String,
    /// 规则包版本（越大越高，缺省 = `id` 的数字部分）。A11桌面据此判断是否需要
    /// 重新分发；版本变化走两阶段同步启用（见 `crate::sync`）。
    #[serde(default)]
    pub version: u64,
}

/// 客户端持有的插件版本（按插件号上报，A11服务据此算差量分发）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginVersion {
    /// 插件号 = `resource_types.id`。
    pub type_id: String,
    /// 本地已装载版本。
    pub version: u64,
}

/// A11服务下发的插件全量修改包（按拥有者 / 读者权限过滤后可见）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPackageView {
    /// 插件号 = `resource_types.id`。
    pub type_id: String,
    /// 稳定代号（res_it / res_hr / …）。
    pub code: String,
    /// 展示名。
    pub name: String,
    /// 规则包版本（越大越高）。
    pub version: u64,
    /// 全量修改包载荷（schema_json，客户端据此装载规则）。
    #[serde(default)]
    pub payload: String,
}

/// 插件提供的一组能力（A11桌面据此决定菜单 / 面板 / 按钮是否可见）。
///
/// 只描述"能做什么"，不含权限；权限仍由资源 owner + 设备确权在A11服务判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// 查看资源内容。
    Read,
    /// 落地外部台账 / 采集结果到本地资源库。
    Import,
    /// 字段语义对齐、型号归一等提示（AI 只提示不越权）。
    Align,
    /// 生成待 IT 确认的提示项（确认权在人）。
    Review,
    /// 上传资源增量（受A11服务写权校验，插件自身不写库）。
    Upload,
}

/// 资源类型插件契约（编译期 trait）。
///
/// A11桌面核心只认这个 trait，不关心插件内部实现。静态实现与未来的 IPC 代理
/// 都实现同一 trait——换装载方式不动核心。
pub trait Plugin: Send + Sync + 'static {
    /// 插件号 = `resource_types.id`（十进制 i64，与库内主键一致）。
    fn type_id(&self) -> i64;
    /// 稳定类型代号，须与该资源类型的 `code` 一致。
    fn code(&self) -> &str;
    /// 展示名。
    fn name(&self) -> &str;
    /// 提供哪些能力。
    fn capabilities(&self) -> &[Capability];
}

/// 静态插件注册表：按 `resource_types.id` 一号一插件，重复注册报错。
///
/// 角色装配时：拿到资源类型 id → 查注册表 → 得唯一插件 → 按 capabilities 拼界面。
/// 一号一插件意味着无需能力发现 / 协商，路由是确定的。
#[derive(Default)]
pub struct PluginRegistry {
    by_id: BTreeMap<i64, Arc<dyn Plugin>>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个插件。同号重复注册直接拒绝（防止两个插件抢同一资源类型）。
    pub fn register(&mut self, plugin: Arc<dyn Plugin>) -> Result<(), String> {
        let id = plugin.type_id();
        if self.by_id.contains_key(&id) {
            return Err(format!("插件号 {id} 已被 {} 占用（一号一插件）", self.by_id[&id].name()));
        }
        self.by_id.insert(id, plugin);
        Ok(())
    }

    /// 按资源类型 id 取插件（唯一）。
    pub fn get(&self, type_id: i64) -> Option<Arc<dyn Plugin>> {
        self.by_id.get(&type_id).cloned()
    }

    /// 按类型代号取插件（清单里给的是 code，装载时先按 code 查 id 或直接按 code 取）。
    pub fn get_by_code(&self, code: &str) -> Option<Arc<dyn Plugin>> {
        self.by_id.values().find(|p| p.code() == code).cloned()
    }

    /// 已注册插件数。
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    /// 已注册插件的类型 id 列表（升序）。
    pub fn type_ids(&self) -> Vec<i64> {
        self.by_id.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy(u16, &'static str);
    impl Plugin for Dummy {
        fn type_id(&self) -> i64 { self.0 as i64 }
        fn code(&self) -> &str { self.1 }
        fn name(&self) -> &str { "测试插件" }
        fn capabilities(&self) -> &[Capability] { &[Capability::Read, Capability::Align] }
    }

    #[test]
    fn register_and_lookup() {
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(Dummy(1001, "res_it"))).unwrap();
        assert_eq!(reg.len(), 1);
        assert_eq!(reg.get(1001).unwrap().code(), "res_it");
        assert_eq!(reg.get_by_code("res_it").unwrap().type_id(), 1001);
        assert!(reg.get(9999).is_none());
    }

    #[test]
    fn one_type_one_plugin() {
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(Dummy(1001, "res_it"))).unwrap();
        assert!(reg.register(Arc::new(Dummy(1001, "res_it_dup"))).is_err());
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn resource_type_view_serde() {
        let v = ResourceTypeView {
            id: "1001".into(),
            code: "res_it".into(),
            name: "IT资源".into(),
            storage_mode: 1,
            schema_json: String::new(),
            version: 1001,
        };
        let json = serde_json::to_string(&v).unwrap();
        let back: ResourceTypeView = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
    }
}
