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

    const URL: &str = a11::DEFAULT_SERVER_URL;
    const T0: i64 = 1_000_000;

    fn grant(days: i64) -> OfflineGrant {
        OfflineGrant::issue(&verdict(STATUS_CONFIRMED, "T:1"), URL, days_to_ms(days), T0)
    }

    #[test]
    fn grant_valid_only_when_confirmed_same_server_and_within_grace() {
        let g = grant(7);
        assert!(g.is_valid(URL, T0));
        assert!(g.is_valid(URL, T0 + days_to_ms(7) - 1));
        assert!(!g.is_valid(URL, T0 + days_to_ms(7)));
        assert!(!g.is_valid("https://other:42024", T0));
        let pending = OfflineGrant::issue(&verdict("pending", "T:1"), URL, days_to_ms(7), T0);
        assert!(!pending.is_valid(URL, T0));
    }

    #[test]
    fn issue_renews_granted_at() {
        let g = grant(7);
        let renewed = OfflineGrant::issue(&verdict(STATUS_CONFIRMED, "T:1"), URL, days_to_ms(7), T0 + 500);
        assert_eq!(renewed.granted_at, T0 + 500);
        assert!(renewed.expires_at() > g.expires_at());
    }
}
