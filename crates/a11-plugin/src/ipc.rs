//! 宿主 ⇄ 窗口外挂的结构化消息协议（骨架）。
//!
//! 设计口径（2026-12-11 定稿，2026-12-18 落骨架）：
//!
//! - **消息是枚举，不用字符串命令**：编译期穷尽，加字段不会漏改；serde 序列化，
//!   走 stdio 换行分隔的 JSON（Windows named pipe 可后续接入，不换消息类型）。
//! - **外挂不自己写库**：数据库写操作只发 `WriteRequest`，由宿主 / A11服务按 kind 与设备
//!   确权判定。这与"插件不含权限、A11服务守设备边界"的口径一致。
//!   例外：`ExportLedger` 只写用户经宿主保存框选定的本地 xlsx 文件（纯文件写出，不碰
//!   任何数据库、不联网），业务计算与写表全在插件进程内完成，实现进程隔离。
//! - **版本在 Prepare / Ack 协商**：`Ready(version)` 带回实际版本，宿主确认一致
//!   才发 `Activate(epoch)`；本阶段只定义消息、不实现完整两阶段同步启用。
//!
//! 一个 exe 两种模式：`--standalone`（双击独立运行）与 `--managed`（被A11桌面拉起，
//! 走本协议循环）。共用同一套核心逻辑，只是权限来源不同。

use serde::{Deserialize, Serialize};

use crate::Capability;

/// 宿主 → 外挂。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostMsg {
    /// 握手：外挂报身份。
    Handshake {},
    /// 准备：下发规则包版本与模型目录（骨架阶段只记录，不实际装载规则包）。
    Prepare { version: u64, model_dir: String },
    /// 统一启用：epoch 是世代，外挂在此刻挂载能力。
    Activate { epoch: u64 },
    /// 打开窗口：受管模式下拉起外挂 GUI，可带台账路径。
    OpenWindow { input: Option<String> },
    /// 查询外挂当前状态。
    Query {},
    /// 导出 IT 本地库全部设备为 21 列登记表（用户选定路径由宿主下发）。
    ///
    /// `it_dir` 为 IT 资源目录，插件据此只读打开 `a11_it.db`；`output` 为宿主保存框
    /// 选定的 xlsx 目标路径。宿主不读库、不链接插件库，读→映射→写全在插件进程内。
    ExportLedger { it_dir: String, output: String },
    /// 关闭外挂。
    Shutdown {},
}

/// 外挂 → 宿主。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "evt", rename_all = "snake_case")]
pub enum PluginMsg {
    /// 握手应答：报插件号与当前版本。
    Ready { type_id: i64, version: u64 },
    /// 就绪上报：某版本已备妥，等宿主下发 epoch。
    Prepared { version: u64 },
    /// 激活确认。
    Acknowledged { epoch: u64 },
    /// 状态：插件号、能力集与版本协商状态。
    ///
    /// `version`/`epoch` 是当前已激活的版本与统一世代（未激活为 0）；
    /// `pending_version` 是备妥待启用的版本（无则 None）。字段带 default，
    /// 老客户端发的 State 仍可反序列化。
    State {
        type_id: i64,
        capabilities: Vec<Capability>,
        #[serde(default)]
        version: u64,
        #[serde(default)]
        epoch: u64,
        #[serde(default)]
        pending_version: Option<u64>,
    },
    /// 写请求：只请求，不自己写库（权限由A11服务判）。
    WriteRequest {
        resource_type: i64,
        payload: String,
    },
    /// 登记表导出完成：`path` 为实际写出的文件名，`rows` 为设备行数。
    Exported { path: String, rows: usize },
    /// 审计事件。
    Audit { summary: String },
    /// 错误。
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_msg_roundtrip() {
        for msg in [
            HostMsg::Handshake {},
            HostMsg::Prepare { version: 7, model_dir: "D:/model".into() },
            HostMsg::Activate { epoch: 42 },
            HostMsg::OpenWindow { input: Some("a.xlsx".into()) },
            HostMsg::Query {},
            HostMsg::ExportLedger { it_dir: "D:/a11-resources/it".into(), output: "D:/out.xlsx".into() },
            HostMsg::Shutdown {},
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            let back: HostMsg = serde_json::from_str(&json).unwrap();
            assert_eq!(back, msg);
        }
    }

    #[test]
    fn plugin_msg_roundtrip() {
        for msg in [
            PluginMsg::Ready { type_id: 2, version: 1 },
            PluginMsg::Prepared { version: 7 },
            PluginMsg::Acknowledged { epoch: 42 },
            PluginMsg::State {
                type_id: 2,
                capabilities: vec![Capability::Align, Capability::Review],
                version: 7,
                epoch: 42,
                pending_version: Some(8),
            },
            PluginMsg::WriteRequest { resource_type: 2, payload: "{}".into() },
            PluginMsg::Exported { path: "D:/out.xlsx".into(), rows: 12 },
            PluginMsg::Audit { summary: "对齐完成".into() },
            PluginMsg::Error { message: "缺模型".into() },
        ] {
            let json = serde_json::to_string(&msg).unwrap();
            let back: PluginMsg = serde_json::from_str(&json).unwrap();
            assert_eq!(back, msg);
        }
    }
}
