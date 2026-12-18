//! 宿主侧受管外挂客户端与两阶段同步监督器。
//!
//! # 职责
//!
//! - [`HostLink`]：宿主⇄外挂的一条同步请求-应答通道。发一条 `HostMsg`，读一条
//!   `PluginMsg`。可用真实子进程实现（[`ChildLink`]），也可用内存 mock 单测。
//! - [`PluginSupervisor`]：用 [`crate::ActivationCoordinator`] 协调多个外挂，
//!   驱动"分发 Prepare → 全部备妥 → 统一 epoch 激活"的两阶段同步。
//!
//! # 口径（用户 2026-12-11 定稿）
//!
//! 插件按拥有者/读者权限分发（全量修改包），**分发到位后同步启用**，避免各端
//! 对同一份数据解读不一致。监督器保证：任一外挂低版本拒绝 / 未备妥 / 失联，
//! 整批都不激活——要么全员同版本同 epoch，要么谁都不切换。

use std::io::{self, BufRead, Write};

use crate::sync::{ActivationCoordinator, CoordinatorError};
use crate::{HostMsg, PluginMsg};

/// 宿主⇄外挂的同步请求-应答通道。
///
/// 一次 `exchange` 发一条宿主消息、读一条外挂应答。外挂启动时主动发一条
/// `Ready`，由 `initial_ready` 读取；之后的每条请求恰好一条应答。
pub trait HostLink {
    fn send(&mut self, msg: &HostMsg) -> io::Result<()>;
    fn recv(&mut self) -> io::Result<PluginMsg>;

    /// 发一条并读一条应答。
    fn exchange(&mut self, msg: &HostMsg) -> io::Result<PluginMsg> {
        self.send(msg)?;
        self.recv()
    }
}

/// 基于可读/可写流的 [`HostLink`] 实现（子进程 stdin/stdout 或内存流通用）。
pub struct StreamLink<W: Write, R: BufRead> {
    out: W,
    inp: R,
}

impl<W: Write, R: BufRead> StreamLink<W, R> {
    pub fn new(out: W, inp: R) -> Self {
        Self { out, inp }
    }

    /// 读外挂启动时主动发出的 `Ready`，返回 (插件号, 当前版本)。
    pub fn initial_ready(&mut self) -> io::Result<(i64, u64)> {
        match self.recv()? {
            PluginMsg::Ready { type_id, version } => Ok((type_id, version)),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("期望 Ready，收到 {other:?}"),
            )),
        }
    }
}

impl<W: Write, R: BufRead> HostLink for StreamLink<W, R> {
    fn send(&mut self, msg: &HostMsg) -> io::Result<()> {
        let line = serde_json::to_string(msg)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        writeln!(self.out, "{line}")?;
        self.out.flush()
    }

    fn recv(&mut self) -> io::Result<PluginMsg> {
        let mut line = String::new();
        let n = self.inp.read_line(&mut line)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "外挂已关闭stdout"));
        }
        serde_json::from_str(line.trim())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }
}

/// 同步分发错误。
#[derive(Debug)]
pub enum SyncError {
    Io(io::Error),
    /// 外挂明确拒绝（低版本 / 失联 / 旧 epoch）。
    Rejected { type_id: i64, message: String },
    /// 外挂回报的版本与本轮目标不符。
    Version(CoordinatorError),
    /// 尚未全员备妥（或已失联），不得激活。
    NotReady,
    /// 外挂回了非预期消息。
    Unexpected { type_id: i64, got: String },
}

impl From<io::Error> for SyncError {
    fn from(e: io::Error) -> Self {
        SyncError::Io(e)
    }
}

impl From<CoordinatorError> for SyncError {
    fn from(e: CoordinatorError) -> Self {
        SyncError::Version(e)
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SyncError::Io(e) => write!(f, "外挂通信失败：{e}"),
            SyncError::Rejected { type_id, message } => write!(f, "插件 {type_id} 拒绝：{message}"),
            SyncError::Version(e) => write!(f, "版本协商失败：{e}"),
            SyncError::NotReady => write!(f, "外挂未全员备妥或已失联，禁止激活"),
            SyncError::Unexpected { type_id, got } => write!(f, "插件 {type_id} 非预期应答：{got}"),
        }
    }
}

impl std::error::Error for SyncError {}

/// 多外挂两阶段同步监督器。
///
/// `links` 是 (插件号, 通道) 列表。`stale_ms` 透传给协调器，控制"分发到激活"
/// 的最长容忍时间。`now` 由调用方注入毫秒时钟，便于离线单测。
pub struct PluginSupervisor<L: HostLink> {
    links: Vec<(i64, L)>,
    coord: ActivationCoordinator,
}

impl<L: HostLink> PluginSupervisor<L> {
    pub fn new(links: Vec<(i64, L)>) -> Self {
        Self { links, coord: ActivationCoordinator::new() }
    }

    pub fn with_stale_ms(links: Vec<(i64, L)>, stale_ms: u64) -> Self {
        Self {
            links,
            coord: ActivationCoordinator::with_stale_ms(stale_ms),
        }
    }

    /// 阶段一：向所有外挂下发改版包版本，收集 Prepared。
    ///
    /// 任一外挂拒绝或版本不符即整批失败；成功返回本轮已备妥的外挂数。
    pub fn distribute(&mut self, version: u64, model_dir: &str, now: u64) -> Result<usize, SyncError> {
        self.coord.begin(version, now);
        for (type_id, link) in &mut self.links {
            let reply = link.exchange(&HostMsg::Prepare {
                version,
                model_dir: model_dir.to_string(),
            })?;
            match reply {
                PluginMsg::Prepared { version: v } => {
                    self.coord.mark_prepared(*type_id, v)?;
                }
                PluginMsg::Error { message } => {
                    return Err(SyncError::Rejected { type_id: *type_id, message });
                }
                other => {
                    return Err(SyncError::Unexpected {
                        type_id: *type_id,
                        got: format!("{other:?}"),
                    });
                }
            }
        }
        Ok(self.coord.prepared_count())
    }

    /// 阶段二：全员备妥后生成统一 epoch，向所有外挂下发 Activate。
    ///
    /// 未全员备妥 / 失联返回 [`SyncError::NotReady`]；成功返回统一 epoch。
    pub fn activate_all(&mut self, now: u64) -> Result<u64, SyncError> {
        let ids: Vec<i64> = self.links.iter().map(|(id, _)| *id).collect();
        if !self.coord.all_prepared(&ids, now) {
            return Err(SyncError::NotReady);
        }
        let epoch = self.coord.next_epoch();
        for (type_id, link) in &mut self.links {
            let reply = link.exchange(&HostMsg::Activate { epoch })?;
            match reply {
                PluginMsg::Acknowledged { epoch: acked } if acked == epoch => {}
                PluginMsg::Error { message } => {
                    return Err(SyncError::Rejected { type_id: *type_id, message });
                }
                other => {
                    return Err(SyncError::Unexpected {
                        type_id: *type_id,
                        got: format!("{other:?}"),
                    });
                }
            }
        }
        Ok(epoch)
    }

    pub fn coordinator(&self) -> &ActivationCoordinator {
        &self.coord
    }

    pub fn plugin_ids(&self) -> Vec<i64> {
        self.links.iter().map(|(id, _)| *id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Capability;
    use std::collections::VecDeque;

    /// 内存通道：按预置应答队列回包，记录发出的宿主消息。
    struct MockLink {
        replies: VecDeque<PluginMsg>,
        sent: Vec<HostMsg>,
    }

    impl MockLink {
        fn with_replies(replies: Vec<PluginMsg>) -> Self {
            Self { replies: replies.into(), sent: Vec::new() }
        }
    }

    impl HostLink for MockLink {
        fn send(&mut self, msg: &HostMsg) -> io::Result<()> {
            self.sent.push(msg.clone());
            Ok(())
        }
        fn recv(&mut self) -> io::Result<PluginMsg> {
            self.replies.pop_front().ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "mock 应答耗尽")
            })
        }
    }

    fn prepared(v: u64) -> PluginMsg {
        PluginMsg::Prepared { version: v }
    }
    fn acked(e: u64) -> PluginMsg {
        PluginMsg::Acknowledged { epoch: e }
    }

    #[test]
    fn stream_link_initial_ready_and_exchange() {
        let input = b"{\"evt\":\"ready\",\"type_id\":2,\"version\":7}\n\
                      {\"evt\":\"prepared\",\"version\":8}\n";
        let reader = std::io::Cursor::new(input.to_vec());
        let mut written = Vec::new();
        {
            let mut link = StreamLink::new(&mut written, reader);
            assert_eq!(link.initial_ready().unwrap(), (2, 7));
            let reply = link
                .exchange(&HostMsg::Prepare { version: 8, model_dir: "D:/m".into() })
                .unwrap();
            assert_eq!(reply, PluginMsg::Prepared { version: 8 });
        }
        let sent = String::from_utf8(written).unwrap();
        assert!(sent.contains("\"cmd\":\"prepare\""));
    }

    #[test]
    fn supervisor_drives_two_phase_uniform_epoch() {
        let a = MockLink::with_replies(vec![prepared(7), acked(1)]);
        let b = MockLink::with_replies(vec![prepared(7), acked(1)]);
        let mut sup = PluginSupervisor::new(vec![(2, a), (3, b)]);

        assert_eq!(sup.distribute(7, "D:/m7", 1_000).unwrap(), 2);
        let epoch = sup.activate_all(1_100).unwrap();
        assert_eq!(epoch, 1);
        assert_eq!(sup.coordinator().current_epoch(), 1);
    }

    #[test]
    fn supervisor_blocks_activation_when_one_rejects() {
        // 3 号外挂回报低版本 6≠7，版本协商在 distribute 阶段即失败。
        let a = MockLink::with_replies(vec![prepared(7)]);
        let b = MockLink::with_replies(vec![prepared(6)]);
        let mut sup = PluginSupervisor::new(vec![(2, a), (3, b)]);

        assert!(sup.distribute(7, "D:/m7", 0).is_err());
        assert!(matches!(sup.activate_all(10), Err(SyncError::NotReady)));
    }

    #[test]
    fn supervisor_stale_blocks_activation() {
        let a = MockLink::with_replies(vec![prepared(7)]);
        let mut sup = PluginSupervisor::with_stale_ms(vec![(2, a)], 500);
        sup.distribute(7, "D:/m7", 0).unwrap();
        assert!(matches!(sup.activate_all(501), Err(SyncError::NotReady)));
    }

    #[test]
    fn state_message_carries_version_for_readiness() {
        let state = PluginMsg::State {
            type_id: 2,
            capabilities: vec![Capability::Read],
            version: 7,
            epoch: 42,
            pending_version: Some(8),
        };
        let json = serde_json::to_string(&state).unwrap();
        assert!(json.contains("\"version\":7"));
        assert!(json.contains("\"epoch\":42"));
        assert!(json.contains("\"pending_version\":8"));
    }
}
