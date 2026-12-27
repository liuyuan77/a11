//! it_owner 的插件身份与受管（--managed）模式循环。
//!
//! # 入口形态
//!
//! - 普通 CLI：读 Excel → 字段对齐 → 品牌归一 → 导出标准表 / 报告；
//! - `--managed`（被A11桌面拉起）：从 stdin 逐行读 [`HostMsg`]，从 stdout 回 [`PluginMsg`]；
//!   独立 GUI 已弃用移除，收到 `OpenWindow` 时仅按回调记审计、不开窗口；
//!   `ExportLedger` 则在插件进程内读 IT 库并写用户选定的 21 列登记表。
//!
//! # 权限边界（红线）
//!
//! 插件不自己写库：`WriteRequest` 只是把请求回给宿主，由A11服务按资源 owner +
//! 设备确权判定。`ExportLedger` 是明确例外——只按宿主下发的路径写出本地 xlsx 文件，
//! 不碰任何数据库；读 IT 本地库 → 21 列映射 → 写表均在插件进程内完成。
//! AI 只做语义对齐与提示，确认权在 IT 人员。
//!
//! ## 两阶段同步启用
//! 版本协商交给 [`a11_plugin::ActivationGate`]：Prepare 只备妥不启用，
//! Activate 收到统一 epoch 才原子切换；低版本 / 失联 / 旧 epoch 一律拒绝，
//! 保证插件分发到位后各端对同一数据解读一致（口径见 a11-plugin::sync）。

use std::io::{self, BufRead, Write};

use a11_plugin::{
    Capability, HostMsg, Plugin, PluginMsg, PrepareOutcome, RES_IT_TYPE_ID,
};
use a11_plugin::sync::{now_ms, ActivationGate, GateError};

/// it_owner 的插件身份（进程内实现，与宿主侧 ExternalPlugin 描述对应）。
pub struct InfodevPlugin;

impl Plugin for InfodevPlugin {
    fn type_id(&self) -> i64 {
        RES_IT_TYPE_ID
    }
    fn code(&self) -> &str {
        "res_it"
    }
    fn name(&self) -> &str {
        "IT 拥有人插件"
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

/// 受管模式业务回调集合：协议层只负责收发消息，具体业务由宿主注入的实现执行。
pub struct ManagedHooks {
    /// `OpenWindow`：已弃用，现仅记审计（签名 `(台账路径, 模型目录)`）。
    on_open_window: Box<dyn Fn(Option<String>, Option<String>) -> Result<(), String>>,
    /// `ExportLedger`：签名 `(IT 资源目录, 输出 xlsx 路径) -> 设备行数`。
    on_export_ledger: Box<dyn Fn(String, String) -> Result<usize, String>>,
}

impl ManagedHooks {
    pub fn new<O, E>(on_open_window: O, on_export_ledger: E) -> Self
    where
        O: Fn(Option<String>, Option<String>) -> Result<(), String> + 'static,
        E: Fn(String, String) -> Result<usize, String> + 'static,
    {
        Self {
            on_open_window: Box::new(on_open_window),
            on_export_ledger: Box::new(on_export_ledger),
        }
    }

    /// 仅版本协商测试用的空实现。
    #[cfg(test)]
    fn noop() -> Self {
        Self::new(|_, _| Ok(()), |_, _| Ok(0))
    }
}

/// 受管模式：stdio 换行 JSON 协议循环。
///
/// 本模块不依赖 eframe / rfd，也不直接链接 21 列台账写出；业务回调由 `main.rs`
/// 注入，保证 stdout 永远是纯协议通道。
/// 返回 `Ok(())` 表示收到 `Shutdown` 或 stdin 正常结束。
pub fn serve_managed(hooks: ManagedHooks) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    run_protocol(stdin.lock(), stdout.lock(), hooks)
}

/// 协议循环核心：reader/writer 可注入，便于离线单测完整流程。
fn run_protocol<R, W>(reader: R, mut out: W, hooks: ManagedHooks) -> io::Result<()>
where
    R: BufRead,
    W: Write,
{
    // 激活闸门：版本协商、原子切换、失联 / 低版本拒绝全权交给它。
    let mut gate = ActivationGate::new();

    // 握手：报插件号与当前已激活版本（未激活为 0）。
    emit(&mut out, &PluginMsg::Ready { type_id: RES_IT_TYPE_ID, version: gate.active_version().unwrap_or(0) })?;

    for line in reader.lines() {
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
                emit(
                    &mut out,
                    &PluginMsg::Ready {
                        type_id: RES_IT_TYPE_ID,
                        version: gate.active_version().unwrap_or(0),
                    },
                )?;
            }
            HostMsg::Prepare { version: v, model_dir: dir } => {
                // 阶段一：只备妥，不启用；低版本被 gate 拒绝。
                match gate.prepare(v, dir, now_ms()) {
                    Ok(PrepareOutcome::Prepared { version }) => {
                        emit(&mut out, &PluginMsg::Prepared { version })?;
                    }
                    Ok(PrepareOutcome::AlreadyCurrent { version }) => {
                        // 幂等回报：已是该版本，宿主可据此判定到位。
                        emit(&mut out, &PluginMsg::Prepared { version })?;
                    }
                    Err(GateError::LowVersion { .. }) => {
                        // 宿主版本落后：回报当前版本，让宿主对齐到更高版本。
                        emit(
                            &mut out,
                            &PluginMsg::Error {
                                message: format!("低版本分发被拒：{}", GateError::LowVersion {
                                    incoming: v,
                                    active: gate.active_version().unwrap_or(0),
                                }),
                            },
                        )?;
                    }
                    Err(e) => emit(&mut out, &PluginMsg::Error { message: e.to_string() })?,
                }
            }
            HostMsg::Activate { epoch } => {
                // 阶段二：统一 epoch 到达才原子切换；失联 / 旧 epoch 被 gate 拒绝。
                match gate.activate(epoch, now_ms()) {
                    Ok(acked) => emit(&mut out, &PluginMsg::Acknowledged { epoch: acked })?,
                    Err(e) => emit(&mut out, &PluginMsg::Error { message: e.to_string() })?,
                }
            }
            HostMsg::Query {} => {
                let p = InfodevPlugin;
                emit(
                    &mut out,
                    &PluginMsg::State {
                        type_id: p.type_id(),
                        capabilities: p.capabilities().to_vec(),
                        version: gate.active_version().unwrap_or(0),
                        epoch: gate.active_epoch().unwrap_or(0),
                        pending_version: gate.pending_version(),
                    },
                )?;
            }
            HostMsg::OpenWindow { input } => {
                // 独立 GUI 已弃用移除；模型目录仍取当前服务版本（未激活用 pending）。
                let dir = gate.effective_model_dir().map(str::to_string);
                match (hooks.on_open_window)(input, dir) {
                    Ok(()) => emit(
                        &mut out,
                        &PluginMsg::Audit { summary: "OpenWindow 已忽略（独立 GUI 已移除）".into() },
                    )?,
                    Err(e) => emit(&mut out, &PluginMsg::Error { message: e })?,
                }
            }
            HostMsg::ExportLedger { it_dir, output } => {
                match (hooks.on_export_ledger)(it_dir, output.clone()) {
                    Ok(rows) => emit(&mut out, &PluginMsg::Exported { path: output, rows })?,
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

    /// 喂一组宿主消息，收集外挂全部应答（换行 JSON）。
    fn exchange(host_lines: &[String], hooks: ManagedHooks) -> Vec<PluginMsg> {
        let input = host_lines.join("\n");
        let reader = std::io::Cursor::new(input.into_bytes());
        let mut out = Vec::new();
        run_protocol(reader, &mut out, hooks).unwrap();
        let text = String::from_utf8(out).unwrap();
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<PluginMsg>(l).unwrap())
            .collect()
    }

    fn host(cmd: &str) -> String {
        cmd.to_string()
    }

    #[test]
    fn two_phase_flow_end_to_end() {
        let replies = exchange(&[
            host(r#"{"cmd":"prepare","version":7,"model_dir":"D:/m7"}"#),
            host(r#"{"cmd":"query"}"#),
            host(r#"{"cmd":"activate","epoch":42}"#),
            host(r#"{"cmd":"query"}"#),
            host(r#"{"cmd":"shutdown"}"#),
        ], ManagedHooks::noop());

        // 握手 Ready(version=0) → Prepared(7) → State(未激活)
        // → Acknowledged(42) → State(version=7,epoch=42) → Audit(退出)
        assert!(matches!(&replies[0], PluginMsg::Ready { type_id: 2, version: 0 }));
        assert!(matches!(&replies[1], PluginMsg::Prepared { version: 7 }));
        assert!(matches!(
            &replies[2],
            PluginMsg::State { version: 0, epoch: 0, pending_version: Some(7), .. }
        ), "prepare 后仍是未激活状态");
        assert!(matches!(&replies[3], PluginMsg::Acknowledged { epoch: 42 }));
        assert!(matches!(
            &replies[4],
            PluginMsg::State { version: 7, epoch: 42, pending_version: None, .. }
        ), "activate 后原子切换到 v7@42");
        assert!(matches!(&replies[5], PluginMsg::Audit { .. }));
    }

    #[test]
    fn low_version_and_stale_epoch_are_rejected_over_ipc() {
        let replies = exchange(&[
            host(r#"{"cmd":"prepare","version":9,"model_dir":"D:/m9"}"#),
            host(r#"{"cmd":"activate","epoch":5}"#),
            // 低版本 8 < 已激活 9：prepare 被拒，pending 保持空。
            host(r#"{"cmd":"prepare","version":8,"model_dir":"D:/m8"}"#),
            // 无 pending 的 activate 被拒（低版本 prepare 未污染 pending）。
            host(r#"{"cmd":"activate","epoch":6}"#),
            // 有效新版本备妥后，旧 epoch(5) 被拒，新 epoch(6) 才切换。
            host(r#"{"cmd":"prepare","version":10,"model_dir":"D:/m10"}"#),
            host(r#"{"cmd":"activate","epoch":5}"#),
            host(r#"{"cmd":"activate","epoch":6}"#),
            host(r#"{"cmd":"shutdown"}"#),
        ], ManagedHooks::noop());
        // Ready0, Prepared9, Ack5, Error(低版本8), Error(无pending),
        // Prepared10, Error(旧epoch5), Ack6, Audit
        assert!(matches!(&replies[1], PluginMsg::Prepared { version: 9 }));
        assert!(matches!(&replies[2], PluginMsg::Acknowledged { epoch: 5 }));
        assert!(matches!(&replies[3], PluginMsg::Error { message } if message.contains("低版本")));
        assert!(matches!(&replies[4], PluginMsg::Error { message } if message.contains("没有已备妥")));
        assert!(matches!(&replies[5], PluginMsg::Prepared { version: 10 }));
        assert!(matches!(&replies[6], PluginMsg::Error { message } if message.contains("世代回退")));
        assert!(matches!(&replies[7], PluginMsg::Acknowledged { epoch: 6 }));
    }

    #[test]
    fn export_ledger_reports_rows_and_errors() {
        let replies = exchange(
            &[
                host(r#"{"cmd":"export_ledger","it_dir":"D:/it","output":"D:/ok.xlsx"}"#),
                host(r#"{"cmd":"export_ledger","it_dir":"D:/it","output":"D:/bad.xlsx"}"#),
                host(r#"{"cmd":"shutdown"}"#),
            ],
            ManagedHooks::new(
                |_, _| Ok(()),
                |it_dir, output| {
                    assert_eq!(it_dir, "D:/it");
                    if output.ends_with("bad.xlsx") {
                        Err("写文件失败".into())
                    } else {
                        Ok(7)
                    }
                },
            ),
        );
        assert!(matches!(
            &replies[1],
            PluginMsg::Exported { path, rows: 7 } if path == "D:/ok.xlsx"
        ));
        assert!(matches!(
            &replies[2],
            PluginMsg::Error { message } if message.contains("写文件失败")
        ));
    }
}
