//! 插件两阶段同步启用（2026-12-11 口径定稿，2026-12-18 实现）。
//!
//! # 口径（用户原话）
//!
//! 资源类型的 id 时间部分同时代表插件版本，**越大版本越高**；插件按拥有者 /
//! 读者权限分发（全量修改包），**分发到位后同步启用**，避免各端对同一份数据
//! 解读有差异。
//!
//! # 两阶段
//!
//! - **Prepare（阶段一，分发）**：宿主下发新版本规则包。外挂备妥但**不启用**，
//!   旧版本继续服务。此时 `active` 不变，只写 `pending`。
//! - **Activate（阶段二，启用）**：所有目标外挂都 Prepared 后，宿主生成**统一
//!   epoch** 下发；外挂收到 epoch 的那一刻才把 pending **原子切换**为 active。
//!   同一 epoch 保证所有端在同一世代切换，不会新旧混用。
//!
//! # 三道约束（对应工作日志"下一阶段仍未做"）
//!
//! 1. **原子切换**：`prepare` 绝不改 `active`，只有 `activate` 提升版本；
//! 2. **失联 stale**：Prepare 后超过时限未收到 Activate，pending 作废，
//!    迟到的 Activate 被拒，防止启用一个过期准备；
//! 3. **低版本拒绝**：版本必须单调递增，旧版本 prep/activate 一概拒绝。
//!
//! 时钟由调用方注入毫秒值（`now_ms()` 为墙钟默认实现），使状态机可离线单测、
//! 不依赖 `Instant` 的序列化。

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Prepare 后未收到 Activate 的默认失联时限（毫秒）。
pub const DEFAULT_STALE_MS: u64 = 30_000;

/// 当前墙钟毫秒（UNIX 纪元起）。协议循环用它给状态机注入时钟。
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 外挂侧激活闸门的拒绝原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    /// 传入版本低于当前已激活版本（版本必须递增）。
    LowVersion { incoming: u64, active: u64 },
    /// 没有备妥版本却收到启用指令。
    NoPending,
    /// 备妥版本已失联过期，不能启用（pending 已清）。
    Stale { version: u64 },
    /// epoch 不递增，是旧世代的启用指令。
    StaleEpoch { incoming: u64, active: u64 },
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GateError::LowVersion { incoming, active } => {
                write!(f, "版本回退：收到 {incoming}，当前已激活 {active}")
            }
            GateError::NoPending => write!(f, "没有已备妥版本，无法启用"),
            GateError::Stale { version } => {
                write!(f, "版本 {version} 备妥已失联超时，启用被拒")
            }
            GateError::StaleEpoch { incoming, active } => {
                write!(f, "世代回退：epoch {incoming} 不高于当前 {active}")
            }
        }
    }
}

impl std::error::Error for GateError {}

/// Prepare 的正常结果：新备妥，或已是该版本（幂等，不重复装载）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareOutcome {
    /// 新版本已备妥，等宿主 Activate。
    Prepared { version: u64 },
    /// 已是该版本（等于 active 或不高于 pending），无需重新准备。
    AlreadyCurrent { version: u64 },
}

#[derive(Debug, Clone)]
struct Activation {
    version: u64,
    epoch: u64,
    model_dir: String,
}

#[derive(Debug, Clone)]
struct Pending {
    version: u64,
    model_dir: String,
    prepared_at_ms: u64,
}

/// 外挂侧激活闸门：管理 Prepare → Activate 的原子切换。
///
/// 一个实例对应一个外挂进程的一轮版本协商；`active` 是该外挂当前正在服务的
/// 版本，`pending` 是备妥待启用的下一版。`Clone`/`Debug` 便于测试观察。
#[derive(Debug, Clone)]
pub struct ActivationGate {
    active: Option<Activation>,
    pending: Option<Pending>,
    stale_ms: u64,
}

impl Default for ActivationGate {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivationGate {
    pub fn new() -> Self {
        Self::with_stale_ms(DEFAULT_STALE_MS)
    }

    pub fn with_stale_ms(stale_ms: u64) -> Self {
        Self { active: None, pending: None, stale_ms }
    }

    /// 阶段一：备妥一个新版本。旧 `active` 不受影响（旧版本继续服务）。
    ///
    /// - 版本低于 active → [`GateError::LowVersion`]；
    /// - 版本等于 active 或不高于 pending → `AlreadyCurrent`（幂等）；
    /// - 否则覆盖 pending 并记准备时刻。
    pub fn prepare(
        &mut self,
        version: u64,
        model_dir: impl Into<String>,
        now: u64,
    ) -> Result<PrepareOutcome, GateError> {
        if let Some(a) = &self.active {
            if version < a.version {
                return Err(GateError::LowVersion { incoming: version, active: a.version });
            }
            if version == a.version {
                return Ok(PrepareOutcome::AlreadyCurrent { version });
            }
        }
        if let Some(p) = &self.pending {
            if version <= p.version {
                return Ok(PrepareOutcome::AlreadyCurrent { version: p.version });
            }
        }
        self.pending = Some(Pending {
            version,
            model_dir: model_dir.into(),
            prepared_at_ms: now,
        });
        Ok(PrepareOutcome::Prepared { version })
    }

    /// pending 是否已失联过期。
    pub fn pending_is_stale(&self, now: u64) -> bool {
        self.pending
            .as_ref()
            .map(|p| now.saturating_sub(p.prepared_at_ms) > self.stale_ms)
            .unwrap_or(false)
    }

    /// 阶段二：原子启用。只有此刻 pending 才提升为 active，返回确认的 epoch。
    ///
    /// - 无 pending → `NoPending`；
    /// - pending 已 stale → 清 pending、返回 `Stale`（迟到启用不生效）；
    /// - epoch 不高于当前 active → `StaleEpoch`；
    /// - 通过：active ← pending（携带版本与模型目录），pending 清空。
    pub fn activate(&mut self, epoch: u64, now: u64) -> Result<u64, GateError> {
        let p = self.pending.as_ref().ok_or(GateError::NoPending)?;
        if now.saturating_sub(p.prepared_at_ms) > self.stale_ms {
            let v = p.version;
            self.pending = None;
            return Err(GateError::Stale { version: v });
        }
        if let Some(a) = &self.active {
            if epoch <= a.epoch {
                return Err(GateError::StaleEpoch { incoming: epoch, active: a.epoch });
            }
        }
        let p = self.pending.take().expect("pending 已在上文确认存在");
        self.active = Some(Activation { version: p.version, epoch, model_dir: p.model_dir });
        Ok(epoch)
    }

    /// 当前正在服务的版本（未激活为 `None`）。
    pub fn active_version(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.version)
    }

    /// 当前启用世代（未激活为 `None`）。
    pub fn active_epoch(&self) -> Option<u64> {
        self.active.as_ref().map(|a| a.epoch)
    }

    /// 当前服务版本的模型目录。
    pub fn active_model_dir(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.model_dir.as_str())
    }

    /// 备妥待启用的版本。
    pub fn pending_version(&self) -> Option<u64> {
        self.pending.as_ref().map(|p| p.version)
    }

    /// 应使用的模型目录：优先当前 active（正在服务的版本），未激活时用 pending。
    pub fn effective_model_dir(&self) -> Option<&str> {
        self.active_model_dir()
            .or_else(|| self.pending.as_ref().map(|p| p.model_dir.as_str()))
    }
}

/// 宿主侧协调器错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorError {
    /// 尚未 begin 就标记备妥。
    NoTarget,
    /// 外挂回报的备妥版本与本轮目标不符。
    VersionMismatch { type_id: i64, expected: u64, got: u64 },
}

impl fmt::Display for CoordinatorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CoordinatorError::NoTarget => write!(f, "尚未开始分发（无目标版本）"),
            CoordinatorError::VersionMismatch { type_id, expected, got } => {
                write!(f, "插件 {type_id} 备妥版本 {got} 与本轮目标 {expected} 不符")
            }
        }
    }
}

impl std::error::Error for CoordinatorError {}

/// 宿主侧一轮同步启用的协调器。
///
/// 流程：`begin(version)` → 各外挂回报 → `mark_prepared(type_id, version)` →
/// `all_prepared(ids)` 全齐（且未失联）→ `next_epoch()` 得统一 epoch 下发
/// `Activate`。版本不符的回报被拒，避免把不同版本的外挂混进同一世代。
#[derive(Debug, Clone)]
pub struct ActivationCoordinator {
    target_version: Option<u64>,
    prepared: BTreeMap<i64, u64>,
    epoch: u64,
    prepared_at_ms: Option<u64>,
    stale_ms: u64,
}

impl Default for ActivationCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ActivationCoordinator {
    pub fn new() -> Self {
        Self::with_stale_ms(DEFAULT_STALE_MS)
    }

    pub fn with_stale_ms(stale_ms: u64) -> Self {
        Self { target_version: None, prepared: BTreeMap::new(), epoch: 0, prepared_at_ms: None, stale_ms }
    }

    /// 开始一轮分发：设定目标版本，清空上一轮备妥集合，记起始时刻。
    pub fn begin(&mut self, version: u64, now: u64) {
        self.target_version = Some(version);
        self.prepared.clear();
        self.prepared_at_ms = Some(now);
    }

    /// 记录一个外挂备妥；版本必须与本轮目标一致。
    pub fn mark_prepared(&mut self, type_id: i64, version: u64) -> Result<(), CoordinatorError> {
        let target = self.target_version.ok_or(CoordinatorError::NoTarget)?;
        if version != target {
            return Err(CoordinatorError::VersionMismatch { type_id, expected: target, got: version });
        }
        self.prepared.insert(type_id, version);
        Ok(())
    }

    /// 是否所有目标外挂都备妥，且本轮未失联超时。
    pub fn all_prepared(&self, type_ids: &[i64], now: u64) -> bool {
        let Some(target) = self.target_version else {
            return false;
        };
        if self
            .prepared_at_ms
            .map(|t| now.saturating_sub(t) > self.stale_ms)
            .unwrap_or(true)
        {
            return false;
        }
        type_ids.iter().all(|id| self.prepared.get(id) == Some(&target))
    }

    /// 本轮是否失联超时（可用于触发作废 / 重试）。
    pub fn is_stale(&self, now: u64) -> bool {
        self.prepared_at_ms
            .map(|t| now.saturating_sub(t) > self.stale_ms)
            .unwrap_or(false)
    }

    /// 生成下一个统一 epoch（单调递增）。仅应在 `all_prepared` 为真后调用。
    pub fn next_epoch(&mut self) -> u64 {
        self.epoch = self.epoch.saturating_add(1);
        self.epoch
    }

    pub fn current_epoch(&self) -> u64 {
        self.epoch
    }

    pub fn target_version(&self) -> Option<u64> {
        self.target_version
    }

    pub fn prepared_count(&self) -> usize {
        self.prepared.len()
    }

    pub fn prepared_versions(&self) -> &BTreeMap<i64, u64> {
        &self.prepared
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_does_not_touch_active_until_activate() {
        let mut g = ActivationGate::new();
        assert_eq!(g.active_version(), None);
        // 阶段一：备妥 v7，active 仍为空。
        assert_eq!(
            g.prepare(7, "D:/model/v7", 1_000),
            Ok(PrepareOutcome::Prepared { version: 7 })
        );
        assert_eq!(g.active_version(), None, "prepare 不得启用");
        assert_eq!(g.pending_version(), Some(7));
        assert_eq!(g.effective_model_dir(), Some("D:/model/v7"));

        // 阶段二：统一 epoch=42 激活，此刻才切换。
        assert_eq!(g.activate(42, 1_100), Ok(42));
        assert_eq!(g.active_version(), Some(7));
        assert_eq!(g.active_epoch(), Some(42));
        assert_eq!(g.active_model_dir(), Some("D:/model/v7"));
        assert_eq!(g.pending_version(), None, "激活后 pending 清空");
    }

    #[test]
    fn low_version_is_rejected() {
        let mut g = ActivationGate::new();
        g.prepare(7, "v7", 0).unwrap();
        g.activate(1, 10).unwrap(); // active = v7@1

        // 旧版本在 prepare 阶段被拒。
        assert_eq!(
            g.prepare(6, "v6", 20),
            Err(GateError::LowVersion { incoming: 6, active: 7 })
        );
        assert_eq!(g.active_version(), Some(7), "拒绝后 active 不变");

        // 相同版本幂等，不重建 pending。
        assert_eq!(
            g.prepare(7, "v7again", 20),
            Ok(PrepareOutcome::AlreadyCurrent { version: 7 })
        );
        assert_eq!(g.pending_version(), None);
    }

    #[test]
    fn stale_pending_is_dropped_and_late_activate_rejected() {
        let mut g = ActivationGate::with_stale_ms(1_000);
        g.prepare(9, "v9", 0).unwrap();
        assert!(!g.pending_is_stale(500));
        assert!(g.pending_is_stale(1_001));

        // 迟到启用：pending 被清，返回 Stale，active 保持空。
        assert_eq!(g.activate(1, 2_000), Err(GateError::Stale { version: 9 }));
        assert_eq!(g.active_version(), None);
        assert_eq!(g.pending_version(), None);
    }

    #[test]
    fn non_increasing_epoch_is_rejected() {
        let mut g = ActivationGate::new();
        g.prepare(1, "v1", 0).unwrap();
        g.activate(5, 1).unwrap(); // epoch=5

        g.prepare(2, "v2", 2).unwrap();
        assert_eq!(
            g.activate(5, 3),
            Err(GateError::StaleEpoch { incoming: 5, active: 5 })
        );
        assert_eq!(g.active_version(), Some(1), "旧世代不得切换版本");
        assert_eq!(g.activate(6, 4), Ok(6));
        assert_eq!(g.active_version(), Some(2));
    }

    #[test]
    fn activate_without_pending_is_rejected() {
        let mut g = ActivationGate::new();
        assert_eq!(g.activate(1, 0), Err(GateError::NoPending));
    }

    #[test]
    fn coordinator_gates_uniform_epoch() {
        let mut c = ActivationCoordinator::with_stale_ms(1_000);
        assert_eq!(c.mark_prepared(2, 7), Err(CoordinatorError::NoTarget));

        c.begin(7, 0);
        assert_eq!(c.mark_prepared(2, 7), Ok(()));
        // 版本不符被拒。
        assert_eq!(
            c.mark_prepared(3, 6),
            Err(CoordinatorError::VersionMismatch { type_id: 3, expected: 7, got: 6 })
        );
        assert!(!c.all_prepared(&[2, 3], 100), "3 号未备妥");

        assert_eq!(c.mark_prepared(3, 7), Ok(()));
        assert!(c.all_prepared(&[2, 3], 100));

        assert_eq!(c.next_epoch(), 1);
        assert_eq!(c.next_epoch(), 2, "epoch 单调递增");
    }

    #[test]
    fn coordinator_stale_blocks_activation() {
        let mut c = ActivationCoordinator::with_stale_ms(500);
        c.begin(7, 0);
        c.mark_prepared(2, 7).unwrap();
        assert!(c.all_prepared(&[2], 400));
        assert!(c.is_stale(501));
        assert!(!c.all_prepared(&[2], 501), "失联后不得启用");
    }
}
