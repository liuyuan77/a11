//! 进程外插件（窗口外挂）的宿主侧描述。
//!
//! # 为什么需要它
//!
//! it_owner 是独立 exe，A11桌面不能（也不该）依赖它的重型语义栈（fastembed / calamine /
//! eframe）。宿主侧只持有一份"外挂描述"——实现同一个 [`Plugin`] trait，但内部记录的
//! 是 exe 路径与受管启动方式，真正的计算在对面进程完成。
//!
//! 换装载方式不动核心：进程内静态插件、进程外代理插件都实现 [`Plugin`]。
//! 本阶段外挂仍可独立双击（`--standalone`），`--managed` 走 [`crate::ipc`] 协议。

use crate::{Capability, Plugin};

/// 标准资源类型号：`res_it` = 2（与 a11-core resource_types 开天播种一致）。
pub const RES_IT_TYPE_ID: i64 = 2;

/// 信息设备台账外挂的能力集（AI 只提示不越权，确认权在 IT）。
pub const IT_OWNER_CAPABILITIES: &[Capability] = &[
    Capability::Read,
    Capability::Import,
    Capability::Align,
    Capability::Review,
];

/// 宿主侧的进程外插件描述。
#[derive(Debug, Clone)]
pub struct ExternalPlugin {
    type_id: i64,
    code: String,
    name: String,
    capabilities: Vec<Capability>,
    /// 受管启动时使用的 exe 路径（缺省 = 同目录 it_owner.exe）。
    exe: String,
}

impl ExternalPlugin {
    pub fn new(
        type_id: i64,
        code: impl Into<String>,
        name: impl Into<String>,
        capabilities: &[Capability],
        exe: impl Into<String>,
    ) -> Self {
        Self {
            type_id,
            code: code.into(),
            name: name.into(),
            capabilities: capabilities.to_vec(),
            exe: exe.into(),
        }
    }

    /// 造一个 info 设备台账外挂的宿主描述（res_it / id=2）。
    pub fn it_owner(exe: impl Into<String>) -> Self {
        Self::new(
            RES_IT_TYPE_ID,
            "res_it",
            "IT 拥有人插件",
            IT_OWNER_CAPABILITIES,
            exe,
        )
    }

    /// 外挂 exe 路径（受管模式由此拉起）。
    pub fn exe(&self) -> &str {
        &self.exe
    }
}

impl Plugin for ExternalPlugin {
    fn type_id(&self) -> i64 {
        self.type_id
    }
    fn code(&self) -> &str {
        &self.code
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn capabilities(&self) -> &[Capability] {
        &self.capabilities
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_owner_descriptor() {
        let p = ExternalPlugin::it_owner("it_owner.exe");
        assert_eq!(p.type_id(), 2);
        assert_eq!(p.code(), "res_it");
        assert!(p.capabilities().contains(&Capability::Align));
        assert!(!p.capabilities().contains(&Capability::Upload));
        assert_eq!(p.exe(), "it_owner.exe");
    }
}
