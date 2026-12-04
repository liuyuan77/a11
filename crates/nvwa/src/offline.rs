//! 离线授权凭据与启动/心跳状态机。
//!
//! # 用户定调（2026-12-02，逻辑反过来）
//!
//! 设备验证不是「准入证」，而是「否决权」：
//!
//! - **约定时间内**：本地有未过期的离线凭据 → **直接起 APP 端**（内部页面/离线模式），
//!   不等服务器验证；
//! - **超过约定时间**：退回网页版（外链壳在线）；
//! - **心跳保此**：APP 端后台心跳探测服务器，在线即重新获取认证、续期凭据；
//! - **验证不过切断**：服务器明确否决设备（status != confirmed）→ 立即清除凭据、
//!   切回网页版；失联（网络错误）不算否决，约定时间内继续用 APP 端。
//!
//! 凭据落盘 exe 同目录 `nvwa_grant.json`（绿色便携，与 settings / 库同目录），
//! 绑定 `server_url` + `terminal_id`，只记录「何时认证过 / 认了多久」，不存密码。
//! 时间统一用项目内部 i64 毫秒（北京时区，见 `a11::util::datetime_i64`）。

use crate::bridge::DeviceVerdict;
use a11::terminal::STATUS_CONFIRMED;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 约定时间默认值（天）。设置页可改；改这里只影响首次无设置的新装。
pub const DEFAULT_VALID_DAYS: i64 = 7;
const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;
const GRANT_VERSION: u32 = 1;

/// 离线授权凭据：证明「这台设备在这台服务器上、于某时刻认证过」。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfflineGrant {
    pub version: u32,
    /// 上次成功认证的时刻（北京内部 i64 毫秒）
    pub granted_at: i64,
    /// 约定有效期（毫秒）
    pub valid_ms: i64,
    /// 绑定服务器，换服务器需重新认证
    pub server_url: String,
    /// 服务器认定的设备 id
    pub terminal_id: String,
    /// 上次认证状态（confirmed 才有效）
    pub status: String,
}

impl OfflineGrant {
    /// 用一次在线认可结论签发/续期凭据。
    pub fn issue(v: &DeviceVerdict, server_url: &str, valid_ms: i64, now: i64) -> Self {
        Self {
            version: GRANT_VERSION,
            granted_at: now,
            valid_ms: valid_ms.max(0),
            server_url: server_url.trim_end_matches('/').to_string(),
            terminal_id: v.terminal_id.clone(),
            status: v.status.clone(),
        }
    }

    /// 到期时刻。
    pub fn expires_at(&self) -> i64 {
        self.granted_at.saturating_add(self.valid_ms)
    }

    /// 凭据是否可用于「离线放行」：版本对、状态 confirmed、服务器匹配、且未过期。
    pub fn is_valid(&self, server_url: &str, now: i64) -> bool {
        self.version == GRANT_VERSION
            && self.status == STATUS_CONFIRMED
            && self.server_url.trim_end_matches('/') == server_url.trim_end_matches('/')
            && now < self.expires_at()
    }

    /// 从凭据还原一个「已越过分水岭」的结论，供内部页面查询。
    pub fn to_verdict(&self) -> DeviceVerdict {
        DeviceVerdict {
            approved: self.status == STATUS_CONFIRMED,
            status: self.status.clone(),
            terminal_id: self.terminal_id.clone(),
            offline_allowed: true,
            review: false,
        }
    }

    fn path() -> Result<PathBuf, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(exe
            .parent()
            .ok_or_else(|| "无法定位程序目录".to_string())?
            .join("nvwa_grant.json"))
    }

    pub fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::path().ok()?).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(Self::path()?, json).map_err(|e| e.to_string())
    }

    pub fn clear() {
        if let Ok(path) = Self::path() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 启动决策：有约定时间内的凭据 → 先起 APP 端；否则网页版。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartMode {
    App,
    Web,
}

pub fn decide_start(grant: Option<&OfflineGrant>, server_url: &str, now: i64) -> StartMode {
    match grant {
        Some(g) if g.is_valid(server_url, now) => StartMode::App,
        _ => StartMode::Web,
    }
}

/// 心跳探测结果：服务器在线与否 + 设备结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// 连不上 / 协议无结论（失联）——不算否决
    Offline,
    /// 连上但设备被否
    Denied,
    /// 连上且认可
    Approved,
}

/// 心跳动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeatAction {
    /// 保持 APP 端，什么都不做
    Keep,
    /// 在线重新获取认证：续期凭据、保持 APP 端
    Renew,
    /// 切断：清凭据回网页版（设备被否 / 凭据过期）
    Cut,
}

/// 心跳决策（纯函数，可单测）。
///
/// 次序：设备被否 > 在线认可续期 > 失联时看本地时限。
/// - `Denied` → 立即 Cut（「验证不过后切断」）；
/// - `Approved` → Renew（「在线了重新获取认证」）；
/// - `Offline` → 凭据仍在约定时间内 Keep，过期则 Cut。
pub fn decide_beat(grant: Option<&OfflineGrant>, probe: Probe, server_url: &str, now: i64) -> BeatAction {
    if probe == Probe::Denied {
        return BeatAction::Cut;
    }
    if probe == Probe::Approved {
        return BeatAction::Renew;
    }
    // 失联：只认本地约定时间，不因连不上就否定设备。
    match grant {
        Some(g) if g.is_valid(server_url, now) => BeatAction::Keep,
        _ => BeatAction::Cut,
    }
}

pub fn days_to_ms(days: i64) -> i64 {
    days.max(0).saturating_mul(MS_PER_DAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(status: &str, id: &str) -> DeviceVerdict {
        DeviceVerdict {
            approved: status == STATUS_CONFIRMED,
            status: status.to_string(),
            terminal_id: id.to_string(),
            offline_allowed: true,
            review: false,
        }
    }

    const URL: &str = "https://10.17.1.169:42024";
    const T0: i64 = 1_000_000;

    fn grant(days: i64) -> OfflineGrant {
        OfflineGrant::issue(&verdict(STATUS_CONFIRMED, "T:1"), URL, days_to_ms(days), T0)
    }

    #[test]
    fn start_app_within_grace() {
        let g = grant(7);
        assert_eq!(decide_start(Some(&g), URL, T0), StartMode::App);
        assert_eq!(decide_start(Some(&g), URL, T0 + days_to_ms(7) - 1), StartMode::App);
    }

    #[test]
    fn start_web_after_grace() {
        let g = grant(7);
        assert_eq!(decide_start(Some(&g), URL, T0 + days_to_ms(7)), StartMode::Web);
    }

    #[test]
    fn start_web_without_grant_or_wrong_server() {
        assert_eq!(decide_start(None, URL, T0), StartMode::Web);
        let g = grant(7);
        assert_eq!(decide_start(Some(&g), "https://other:42024", T0), StartMode::Web);
    }

    #[test]
    fn start_web_when_grant_not_confirmed() {
        let g = OfflineGrant::issue(&verdict("pending", "T:1"), URL, days_to_ms(7), T0);
        assert_eq!(decide_start(Some(&g), URL, T0), StartMode::Web);
    }

    #[test]
    fn beat_denied_cuts_even_within_grace() {
        assert_eq!(decide_beat(Some(&grant(7)), Probe::Denied, URL, T0), BeatAction::Cut);
    }

    #[test]
    fn beat_approved_renews() {
        assert_eq!(decide_beat(Some(&grant(7)), Probe::Approved, URL, T0), BeatAction::Renew);
        // 即便凭据已过期，在线认可也能重新取得认证
        assert_eq!(
            decide_beat(Some(&grant(1)), Probe::Approved, URL, T0 + days_to_ms(2)),
            BeatAction::Renew
        );
    }

    #[test]
    fn beat_offline_keeps_within_grace_cuts_after() {
        let g = grant(7);
        assert_eq!(decide_beat(Some(&g), Probe::Offline, URL, T0 + days_to_ms(6)), BeatAction::Keep);
        assert_eq!(decide_beat(Some(&g), Probe::Offline, URL, T0 + days_to_ms(8)), BeatAction::Cut);
    }

    #[test]
    fn beat_offline_without_grant_cuts() {
        assert_eq!(decide_beat(None, Probe::Offline, URL, T0), BeatAction::Cut);
    }

    #[test]
    fn issue_renews_granted_at() {
        let g = grant(7);
        let renewed = OfflineGrant::issue(&verdict(STATUS_CONFIRMED, "T:1"), URL, days_to_ms(7), T0 + 500);
        assert_eq!(renewed.granted_at, T0 + 500);
        assert!(renewed.expires_at() > g.expires_at());
    }
}
