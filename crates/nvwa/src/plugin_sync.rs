//! A11桌面侧插件两阶段同步驱动（J1）。
//!
//! # 职责
//!
//! A11服务的插件包（`PluginPackages`）到达后，把"拉起外挂 → Prepare → 统一 Activate →
//! 收状态 → 关外挂"串成一次同步。对应决策（12-19 拍板）：
//!
//! - **触发**：登录后随资源类型刷新自动同步（用户无感）。
//! - **生命周期**：按需拉起、同步完成即退出（子进程不常驻）。
//! - **失败**：不阻断登录；失败插件标 stale 只读，等下次同步（强一致不让位）。
//! - **前端**：只读展示状态，不暴露写命令。
//!
//! # 设计
//!
//! 同步的核心是 [`run_sync`]——它只依赖 [`HostLink`](a11_plugin::HostLink)，不关心
//! link 背后是真实子进程还是内存 mock，故可离线单测完整两阶段。真实 spawn 由
//! [`spawn_and_sync`] 提供，把子进程 stdin/stdout 包成 [`StreamLink`]。

use std::io::{BufReader, BufWriter};
use std::process::{Command, Stdio};

use a11_plugin::{HostLink, HostMsg, PluginMsg, PluginPackageView, PluginSupervisor, RES_IT_TYPE_ID, StreamLink};
use serde::{Deserialize, Serialize};

/// 插件同步后的可见状态（给前端只读展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStatusView {
    /// 插件号（十进制串，避免前端精度丢失）。
    pub type_id: String,
    /// 稳定代号（res_it / …）。
    pub code: String,
    /// 展示名。
    pub name: String,
    /// 当前已激活版本（未激活为 0）。
    pub version: u64,
    /// 统一世代 epoch（未激活为 0）。
    pub epoch: u64,
    /// 是否失联 / 未激活（stale 只读）。
    pub stale: bool,
}

/// 一次同步的输入：A11服务下发的待更新包 + 模型目录。
#[derive(Debug, Clone)]
pub struct SyncInput {
    /// A11服务下发的插件全量修改包（只含本地版本落后的）。
    pub packages: Vec<PluginPackageView>,
    /// 下发给插件的模型目录（绝对路径，A11桌面同目录 model/）。
    pub model_dir: String,
}

/// 跑一次完整两阶段同步，返回每个插件的可见状态。
///
/// 纯逻辑：`links` 是 (插件号, 通道) 列表，通常来自 spawn；`now` 由调用方注入毫秒时钟。
/// 任一插件失败不抛死整体——失败的插件标 `stale=true`，其余照常激活（不阻断登录）。
pub fn run_sync<L: HostLink>(
    links: Vec<(i64, L)>,
    input: &SyncInput,
    now: u64,
) -> Vec<PluginStatusView> {
    let mut by_id: std::collections::BTreeMap<i64, &PluginPackageView> =
        std::collections::BTreeMap::new();
    for p in &input.packages {
        if let Ok(id) = p.type_id.parse::<i64>() {
            by_id.insert(id, p);
        }
    }
    let meta: Vec<(i64, String, String, u64)> = links
        .iter()
        .filter_map(|(id, _)| {
            by_id.get(id).map(|p| (*id, p.code.clone(), p.name.clone(), p.version))
        })
        .collect();

    let mut sup = PluginSupervisor::new(links);
    let target_version = meta.iter().map(|(_, _, _, v)| *v).max().unwrap_or(0);

    // 阶段一：分发（Prepare）。失败则全部标 stale。
    if target_version == 0 || sup.distribute(target_version, &input.model_dir, now).is_err() {
        return stale_all(&meta);
    }
    // 阶段二：统一 epoch 激活（Activate）。失败同样全部标 stale——两阶段是原子的。
    let epoch = match sup.activate_all(now) {
        Ok(e) => e,
        Err(_) => return stale_all(&meta),
    };

    // 两阶段成功后全员同版本 = 本轮目标版本（sup 生命周期到此结束，进程随之外挂关闭）。
    let _ = &sup;
    meta.into_iter()
        .map(|(id, code, name, _)| PluginStatusView {
            type_id: id.to_string(),
            code,
            name,
            version: target_version,
            epoch,
            stale: false,
        })
        .collect()
}

fn stale_all(meta: &[(i64, String, String, u64)]) -> Vec<PluginStatusView> {
    meta.iter()
        .map(|(id, code, name, _)| PluginStatusView {
            type_id: id.to_string(),
            code: code.clone(),
            name: name.clone(),
            version: 0,
            epoch: 0,
            stale: true,
        })
        .collect()
}

/// 真实场景：从 exe 拉起一个外挂进程，握手后返回 (插件号, StreamLink) 与子进程句柄。
///
/// 调用方负责在 `run_sync` 结束后 `child.wait()`（同步完成即退出，见决策 2A）。
/// 子进程 stdout 是协议通道，stderr 继承便于排错；CREATE_NO_WINDOW 避免闪黑框。
pub fn spawn_link(exe: &str) -> Result<(i64, impl HostLink, std::process::Child), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut child = Command::new(exe)
        .arg("--managed")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("拉起插件 {exe} 失败：{e}"))?;

    let stdin = child.stdin.take().ok_or_else(|| "插件 stdin 不可用".to_string())?;
    let stdout = child.stdout.take().ok_or_else(|| "插件 stdout 不可用".to_string())?;
    let mut link = StreamLink::new(
        BufWriter::new(stdin),
        BufReader::new(stdout),
    );
    let (type_id, _version) = link
        .initial_ready()
        .map_err(|e| format!("插件握手失败：{e}"))?;
    Ok((type_id, link, child))
}

/// 完整真实同步：spawn → 握手 → 两阶段 → 关进程 → 返回状态。
///
/// 失败不抛死——返回 stale 状态（决策 3A）。exe 不存在 / spawn 失败时同样标 stale。
pub fn sync_all(
    exe: &str,
    model_dir: &str,
    packages: Vec<PluginPackageView>,
    now: u64,
) -> Vec<PluginStatusView> {
    let meta: Vec<(i64, String, String, u64)> = packages
        .iter()
        .filter_map(|p| p.type_id.parse::<i64>().ok().map(|id| {
            (id, p.code.clone(), p.name.clone(), p.version)
        }))
        .collect();
    if meta.is_empty() {
        return Vec::new();
    }

    // 当前只支持一个外挂（res_it）；多插件时逐个 spawn 后汇总即可扩展。
    let (id, link, mut child) = match spawn_link(exe) {
        Ok(v) => v,
        Err(_) => return stale_all(&meta),
    };
    let input = SyncInput {
        packages,
        model_dir: model_dir.to_string(),
    };
    let statuses = run_sync(vec![(id, link)], &input, now);
    let _ = child.kill();
    let _ = child.wait();
    statuses
}

/// 经已握手的通道发一次导出命令，返回写出的设备行数（纯逻辑，可离线单测）。
///
/// 老版 `it_owner.exe` 不认识 `export_ledger`，会回 `Error`（非法消息）；
/// 这里统一提示升级，不保留静态降级（避免宿主重新链接插件库）。
pub fn export_ledger_via_link<L: HostLink>(
    link: &mut L,
    it_dir: &str,
    output: &str,
) -> Result<usize, String> {
    let reply = link
        .exchange(&HostMsg::ExportLedger {
            it_dir: it_dir.to_string(),
            output: output.to_string(),
        })
        .map_err(|e| format!("向 IT 插件发送导出命令失败：{e}"))?;
    match reply {
        PluginMsg::Exported { rows, .. } => Ok(rows),
        PluginMsg::Error { message } => {
            Err(format!("IT 插件导出失败（请确认 it_owner.exe 为最新版）：{message}"))
        }
        other => Err(format!("IT 插件非预期应答：{other:?}")),
    }
}

/// 按需拉起 `it_owner.exe --managed`，完成一次 21 列台账导出后关闭外挂进程。
///
/// 宿主只提供 IT 资源目录与用户选定的输出路径；读库、21 列映射与写表全在插件进程内。
pub fn export_ledger_once(exe: &str, it_dir: &str, output: &str) -> Result<usize, String> {
    let (type_id, mut link, mut child) = spawn_link(exe)?;
    if type_id != RES_IT_TYPE_ID {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("插件号不符：期望 {RES_IT_TYPE_ID}，收到 {type_id}"));
    }
    let result = export_ledger_via_link(&mut link, it_dir, output);
    let _ = link.send(&HostMsg::Shutdown {});
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::io;

    struct MockLink {
        replies: VecDeque<PluginMsg>,
        sent: Vec<HostMsg>,
    }
    impl HostLink for MockLink {
        fn send(&mut self, msg: &HostMsg) -> io::Result<()> {
            self.sent.push(msg.clone());
            Ok(())
        }
        fn recv(&mut self) -> io::Result<PluginMsg> {
            self.replies.pop_front().ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "mock 无应答"))
        }
    }

    fn pkg(id: &str, code: &str, version: u64) -> PluginPackageView {
        PluginPackageView {
            type_id: id.into(),
            code: code.into(),
            name: format!("{code} 插件"),
            version,
            payload: String::new(),
        }
    }

    #[test]
    fn two_phase_sync_success() {
        let link = MockLink {
            replies: VecDeque::from(vec![
                PluginMsg::Prepared { version: 7 },
                PluginMsg::Acknowledged { epoch: 1 },
                PluginMsg::State { type_id: 2, capabilities: vec![], version: 7, epoch: 1, pending_version: None },
            ]),
            sent: Vec::new(),
        };
        let input = SyncInput {
            packages: vec![pkg("2", "res_it", 7)],
            model_dir: "D:/model".into(),
        };
        let out = run_sync(vec![(2, link)], &input, now_ms());
        assert_eq!(out.len(), 1);
        assert!(!out[0].stale);
        assert_eq!(out[0].version, 7);
        assert_eq!(out[0].epoch, 1);
    }

    #[test]
    fn rejected_prepare_marks_stale_without_panic() {
        let link = MockLink {
            replies: VecDeque::from(vec![PluginMsg::Error { message: "低版本".into() }]),
            sent: Vec::new(),
        };
        let input = SyncInput {
            packages: vec![pkg("2", "res_it", 9)],
            model_dir: "D:/model".into(),
        };
        let out = run_sync(vec![(2, link)], &input, now_ms());
        assert_eq!(out.len(), 1);
        assert!(out[0].stale, "失败标 stale，不阻断");
        assert_eq!(out[0].version, 0);
    }

    #[test]
    fn empty_packages_is_noop() {
        let input = SyncInput { packages: vec![], model_dir: String::new() };
        let out = run_sync(Vec::<(i64, MockLink)>::new(), &input, now_ms());
        assert!(out.is_empty());
    }

    fn mock_link(replies: Vec<PluginMsg>) -> MockLink {
        MockLink { replies: VecDeque::from(replies), sent: Vec::new() }
    }

    #[test]
    fn export_ledger_via_link_success() {
        let mut link = mock_link(vec![PluginMsg::Exported { path: "D:/out.xlsx".into(), rows: 12 }]);
        let rows = export_ledger_via_link(&mut link, "D:/a11-resources/it", "D:/out.xlsx").unwrap();
        assert_eq!(rows, 12);
        assert_eq!(
            link.sent,
            vec![HostMsg::ExportLedger {
                it_dir: "D:/a11-resources/it".into(),
                output: "D:/out.xlsx".into(),
            }]
        );
    }

    #[test]
    fn export_ledger_via_link_plugin_error_suggests_upgrade() {
        let mut link = mock_link(vec![PluginMsg::Error { message: "非法消息".into() }]);
        let err = export_ledger_via_link(&mut link, "D:/it", "D:/out.xlsx").unwrap_err();
        assert!(err.contains("最新版"), "{err}");
        assert!(err.contains("非法消息"), "{err}");
    }

    #[test]
    fn export_ledger_via_link_unexpected_reply_is_error() {
        let mut link = mock_link(vec![PluginMsg::Audit { summary: "忽略".into() }]);
        let err = export_ledger_via_link(&mut link, "D:/it", "D:/out.xlsx").unwrap_err();
        assert!(err.contains("非预期应答"), "{err}");
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }
}
