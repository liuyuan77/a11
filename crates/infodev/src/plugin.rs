//! infodev 的插件身份与受管（--managed）模式循环。
//!
//! # 一个 exe 两种模式
//!
//! - `--standalone`（默认，双击）：直接开 GUI 离线版，现状不变；
//! - `--managed`（被女娲拉起）：从 stdin 逐行读 [`HostMsg`]，从 stdout 回 [`PluginMsg`]，
//!   收到 `OpenWindow` 时拉起 GUI。两种模式共用 lib.rs 核心链路。
//!
//! # 权限边界（红线）
//!
//! 插件不自己写库：`WriteRequest` 只是把请求回给宿主，由服务端按资源 owner +
//! 设备确权判定。AI 只做语义对齐与提示，确认权在 IT 人员。
//! 本阶段为骨架：Prepare/Activate 记录版本与 epoch，完整两阶段同步启用留下一阶段。

use std::io::{self, BufRead, Write};

use a11_plugin::{Capability, HostMsg, Plugin, PluginMsg, RES_IT_TYPE_ID};

/// infodev 的插件身份（进程内实现，与宿主侧 ExternalPlugin 描述对应）。
pub struct InfodevPlugin;

impl Plugin for InfodevPlugin {
    fn type_id(&self) -> i64 {
        RES_IT_TYPE_ID
    }
    fn code(&self) -> &str {
        "res_it"
    }
    fn name(&self) -> &str {
        "信息设备台账插件"
    }
    fn capabilities(&self) -> &[Capability] {
        &[
            Capability::Read,
            Capability::Import,
            Capability::Align,
            Capability::Review,
        ]
    }
}

/// 受管模式：stdio 换行 JSON 协议循环。
///
/// `on_open_window` 是外部传入的回调——收到 `OpenWindow` 时拉起 GUI（阻塞至窗口关闭），
/// 返回后继续循环。签名 `(台账路径, 模型目录)`，均由宿主下发或 GUI 层给默认值。
/// GUI 逻辑留在 gui.rs，本模块不依赖 eframe。
///
/// 返回 `Ok(())` 表示收到 `Shutdown` 或 stdin 正常结束。
pub fn serve_managed<F>(on_open_window: F) -> io::Result<()>
where
    F: Fn(Option<String>, Option<String>) -> Result<(), String> + Send + Sync,
{
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    // 握手：报插件号与协议版本。
    emit(&mut out, &PluginMsg::Ready { type_id: RES_IT_TYPE_ID, version: 1 })?;

    let mut version = 1u64;
    let mut model_dir = String::new();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: HostMsg = match serde_json::from_str(&line) {
            Ok(m) => m,
            Err(e) => {
                emit(&mut out, &PluginMsg::Error { message: format!("非法消息：{e}") })?;
                continue;
            }
        };
        match msg {
            HostMsg::Handshake {} => {
                emit(&mut out, &PluginMsg::Ready { type_id: RES_IT_TYPE_ID, version })?;
            }
            HostMsg::Prepare { version: v, model_dir: dir } => {
                version = v;
                model_dir = dir;
                // 骨架：不实际加载规则包，只确认收到。模型目录存在性由核心链路校验。
                emit(&mut out, &PluginMsg::Prepared { version })?;
            }
            HostMsg::Activate { epoch } => {
                emit(&mut out, &PluginMsg::Acknowledged { epoch })?;
            }
            HostMsg::Query {} => {
                let p = InfodevPlugin;
                emit(
                    &mut out,
                    &PluginMsg::State {
                        type_id: p.type_id(),
                        capabilities: p.capabilities().to_vec(),
                    },
                )?;
            }
            HostMsg::OpenWindow { input } => {
                // 受管模式拉起 GUI；model_dir 由 Prepare 下发。
                let dir = if model_dir.is_empty() { None } else { Some(model_dir.clone()) };
                match on_open_window(input, dir) {
                    Ok(()) => emit(
                        &mut out,
                        &PluginMsg::Audit { summary: "窗口已关闭".into() },
                    )?,
                    Err(e) => emit(&mut out, &PluginMsg::Error { message: e })?,
                }
            }
            HostMsg::Shutdown {} => {
                emit(&mut out, &PluginMsg::Audit { summary: "外挂退出".into() })?;
                return Ok(());
            }
        }
    }
    Ok(())
}

fn emit<W: Write>(out: &mut W, msg: &PluginMsg) -> io::Result<()> {
    let line = serde_json::to_string(msg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writeln!(out, "{line}")?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_identity() {
        let p = InfodevPlugin;
        assert_eq!(p.type_id(), 2);
        assert_eq!(p.code(), "res_it");
        assert!(p.capabilities().contains(&Capability::Align));
        assert!(!p.capabilities().contains(&Capability::Upload));
    }
}
