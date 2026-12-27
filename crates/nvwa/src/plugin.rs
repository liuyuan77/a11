//! A11桌面资源类型插件宿主（骨架）。
//!
//! # 口径（2026-12-11 定稿）
//!
//! - A11桌面按 `resource_types.id` 装载插件；内置 `IdKind` 完全集成在代码里，无插件。
//! - 网页版走 `Delta` 定制解码、用不了插件；只有A11桌面这一侧走插件。
//! - A11服务下发的资源类型清单（`ServerMsg::ResourceTypes`）就是装载依据。
//! - 本阶段是骨架：注册表 + 清单匹配 + 已装载查询；外挂进程 IPC 留下一阶段，
//!   现有两个窗口外挂仍可独立双击运行。
//!
//! 插件只提供"能做什么"（Capability），不含权限；写权仍由A11服务按资源 owner +
//! 设备确权判定，插件自身不写库、AI 只提示不越权、确认权在 IT 人员。

use a11::model::ResourceTypeView;
use a11_plugin::{Capability, Plugin, PluginRegistry};
use std::sync::Mutex;

/// 已装载插件的视图（给前端展示"这类资源由哪个插件承载"）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LoadedPluginView {
    /// 资源类型 id（= 插件号）。
    pub type_id: String,
    pub code: String,
    pub type_name: String,
    pub plugin_name: String,
    pub capabilities: Vec<Capability>,
}

/// 插件宿主：持有A11服务下发的资源类型清单 + 静态插件注册表。
///
/// `Mutex` 仅保护清单快照（一次命令写入、多次查询读取），不持锁做网络或重计算。
pub struct PluginHost {
    types: Mutex<Vec<ResourceTypeView>>,
    registry: Mutex<PluginRegistry>,
    /// 最近一次两阶段同步后的插件状态快照（供前端只读展示）。
    status: Mutex<Vec<crate::plugin_sync::PluginStatusView>>,
}

impl PluginHost {
    pub fn new() -> Self {
        Self {
            types: Mutex::new(Vec::new()),
            registry: Mutex::new(PluginRegistry::new()),
            status: Mutex::new(Vec::new()),
        }
    }

    /// 保存同步后的状态快照。
    pub fn set_status(&self, status: Vec<crate::plugin_sync::PluginStatusView>) {
        if let Ok(mut guard) = self.status.lock() {
            *guard = status;
        }
    }

    /// 当前插件状态快照（不联网）。
    pub fn plugin_status(&self) -> Vec<crate::plugin_sync::PluginStatusView> {
        self.status.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// A11服务下发清单后调用：保存快照。
    pub fn set_types(&self, types: Vec<ResourceTypeView>) {
        if let Ok(mut guard) = self.types.lock() {
            *guard = types;
        }
    }

    /// 注册一个进程内插件实现（一号一插件，重复号拒绝）。
    /// 骨架阶段暂无主程序插件注册点，保留接缝供下一阶段外挂接入。
    #[allow(dead_code)]
    pub fn register(&self, plugin: std::sync::Arc<dyn Plugin>) -> Result<(), String> {
        self.registry
            .lock()
            .map_err(|_| "插件注册表锁被污染".to_string())?
            .register(plugin)
    }

    /// 按资源类型 id 取插件（A11桌面装配的核心入口）。
    /// 骨架阶段无主程序调用，保留接缝供下一阶段外挂装配。
    #[allow(dead_code)]
    pub fn plugin_for_type(&self, type_id: i64) -> Option<std::sync::Arc<dyn Plugin>> {
        self.registry.lock().ok()?.get(type_id)
    }

    /// 列出"清单中已装载插件"的资源类型（供前端展示插件入口）。
    ///
    /// 未装载插件的类型不出现——内置类型本就不在清单，无插件类型不占入口。
    pub fn loaded_plugins(&self) -> Vec<LoadedPluginView> {
        let types = match self.types.lock() {
            Ok(g) => g.clone(),
            Err(_) => return Vec::new(),
        };
        let registry = match self.registry.lock() {
            Ok(g) => g,
            Err(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        for t in types {
            let id = match t.id.parse::<i64>() {
                Ok(v) => v,
                Err(_) => continue,
            };
            if let Some(plugin) = registry.get(id) {
                out.push(LoadedPluginView {
                    type_id: t.id.clone(),
                    code: t.code.clone(),
                    type_name: t.name.clone(),
                    plugin_name: plugin.name().to_string(),
                    capabilities: plugin.capabilities().to_vec(),
                });
            }
        }
        out
    }

    /// 当前清单快照（调试 / 前端展示资源类型清单本身）。
    pub fn resource_types(&self) -> Vec<ResourceTypeView> {
        self.types.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dummy;
    impl Plugin for Dummy {
        fn type_id(&self) -> i64 { 2 }
        fn code(&self) -> &str { "res_it" }
        fn name(&self) -> &str { "信息设备台账插件" }
        fn capabilities(&self) -> &[Capability] { &[Capability::Import, Capability::Align, Capability::Review] }
    }

    #[test]
    fn load_by_type_id_and_list() {
        let host = PluginHost::new();
        host.register(std::sync::Arc::new(Dummy)).unwrap();
        host.set_types(vec![ResourceTypeView {
            id: "2".into(),
            code: "res_it".into(),
            name: "IT资源".into(),
            storage_mode: 1,
            schema_json: String::new(),
            version: 2,
        }]);
        assert!(host.plugin_for_type(2).is_some());
        assert!(host.plugin_for_type(999).is_none());
        let loaded = host.loaded_plugins();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].plugin_name, "信息设备台账插件");
        assert_eq!(loaded[0].capabilities.len(), 3);
    }
}
