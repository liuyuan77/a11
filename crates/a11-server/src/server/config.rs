//! 安全配置：集中读取环境变量与 server.json，避免散落各处。
//!
//! 反向代理（Caddy）终结 TLS 后，a11 A11服务只监听 127.0.0.1，
//! 后端看到的始终是明文 HTTP，无法自行判断对外协议。因此 Cookie 的
//! `Secure` 标志、HSTS 头、CORS 白名单都由配置显式控制。
//!
//! # 配置来源与优先级
//!
//! **环境变量 > server.json > 内置默认值**。
//! start.bat 里 `set A11_TLS=1` 会覆盖 server.json 的同名项（TLS 类只能这样改，
//! 管理页不提供 TLS 开关，避免「改了却不生效」的误解）；阈值 / 白名单 / 审计
//! 路径、监听地址与端口这类由管理页写入 server.json，下次启动生效。
//!
//! | 变量 | 默认 | 含义 |
//! |---|---|---|
//! | `A11_ADDR` | `0.0.0.0:42024` | 业务口监听地址（host:port），也可由命令行第一个参数指定 |
//! | `A11_TLS` | 关 | 进程内 HTTPS（rustls）；开启后自动生成自签证书并启用 Secure + HSTS |
//! | `A11_TLS_CERT` | `tls/a11_cert.pem` | TLS 证书 PEM 路径（可换成 CA 签发的正式证书） |
//! | `A11_TLS_KEY` | `tls/a11_key.pem` | TLS 私钥 PEM 路径 |
//! | `A11_PUBLIC_SCHEME` | `http` | 对外协议，`https` 时启用 Cookie Secure + HSTS（反向代理场景用） |
//! | `A11_ALLOWED_ORIGINS` | 空 | 允许的跨源 Origin（逗号分隔）；空则拒绝所有跨源 |
//! | `A11_SESSION_HOURS` | 24 | 会话空闲过期时长（小时） |
//! | `A11_LOGIN_MAX_FAIL` | 5 | 登录失败次数阈值（普通号码，按号码计数） |
//! | `A11_PANGU_LOGIN_MAX_FAIL` | 3 | 0 号（PANGU）失败阈值：创世期它是最值钱账号且 0 人尽皆知，从严 |
//! | `A11_IP_LOGIN_MAX_FAIL` | 20 | IP 层全局失败阈值：防换号扫号（同一 IP 累计所有登录失败） |
//! | `A11_LOGIN_LOCK_MINUTES` | 15 | 触发限流后的锁定时长（分钟） |
//! | `A11_AUDIT_LOG` | `a11_audit.log` | 审计日志文件路径 |
//! | `A11_MANAGE_PORT` | 42025 | 管理口端口（绑 0.0.0.0，局域网可访问，须 PANGU 登录） |
//!
//! # 端口配置
//!
//! 业务口与管理口都可在管理页或 server.json 里改，优先级：
//! **命令行位置参数 > `A11_ADDR` / `A11_MANAGE_PORT` > server.json > 内置默认**。
//! 管理口与业务口都绑 `0.0.0.0` 对局域网开放（2026-12-18 用户定调）；
//! 管理口的访问保护靠 PANGU 工号+密码登录，不靠网络隔离。
//! 两口端口不能相同，否则启动直接报错。

use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// 业务口默认监听地址：对局域网开放（HTTPS 由 rustls 在进程内终结）。
pub(crate) const DEFAULT_ADDR: &str = "0.0.0.0:42024";
/// 管理口默认端口：绑 0.0.0.0，局域网可访问（须 PANGU 登录）。
pub(crate) const DEFAULT_MANAGE_PORT: u16 = 42025;

/// 合法监听地址：必须是 `host:port` 且端口 > 0。
pub(crate) fn valid_addr(s: &str) -> bool {
    s.parse::<SocketAddr>()
        .map(|a| a.port() > 0)
        .unwrap_or(false)
}

/// 取地址里的端口号。
pub(crate) fn addr_port(s: &str) -> Option<u16> {
    s.parse::<SocketAddr>().ok().map(|a| a.port())
}

/// 解析业务口监听地址：命令行 > 环境变量 > server.json > 默认。
/// 非法值一律回落下一级，不让写错的配置把服务带崩（启动日志会打印实际值）。
pub(crate) fn resolve_addr(cli: Option<&str>) -> String {
    cli.filter(|s| valid_addr(s))
        .map(str::to_string)
        .or_else(|| {
            std::env::var("A11_ADDR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| valid_addr(s))
        })
        .or_else(|| {
            ConfigFile::load()
                .addr
                .map(|s| s.trim().to_string())
                .filter(|s| valid_addr(s))
        })
        .unwrap_or_else(|| DEFAULT_ADDR.to_string())
}

/// 解析管理口端口：环境变量 > server.json > 默认。
pub(crate) fn resolve_manage_port() -> u16 {
    std::env::var("A11_MANAGE_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .or_else(|| ConfigFile::load().manage_port.filter(|p| *p > 0))
        .unwrap_or(DEFAULT_MANAGE_PORT)
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
}

/// 可由回环管理页修改并存盘的配置项（server.json，程序当前目录）。
///
/// 只放「阈值 / 白名单 / 审计路径」这类重启即可安全生效的项；TLS 开关与证书
/// 路径刻意不放进来——它们由 start.bat 的环境变量控制，管理页改了会被覆盖，
/// 不如明确告知「TLS 请改 start.bat 后重启」。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct ConfigFile {
    /// 业务口监听地址（host:port），如 0.0.0.0:42024
    #[serde(default)]
    pub addr: Option<String>,
    /// 管理口端口（绑 0.0.0.0，局域网可访问，须 PANGU 登录）
    #[serde(default)]
    pub manage_port: Option<u16>,
    #[serde(default)]
    pub session_hours: Option<usize>,
    #[serde(default)]
    pub login_max_fail: Option<usize>,
    #[serde(default)]
    pub pangu_login_max_fail: Option<usize>,
    #[serde(default)]
    pub ip_login_max_fail: Option<usize>,
    #[serde(default)]
    pub login_lock_minutes: Option<usize>,
    #[serde(default)]
    pub allowed_origins: Option<Vec<String>>,
    #[serde(default)]
    pub audit_log: Option<String>,
}

impl ConfigFile {
    pub(crate) const PATH: &'static str = "server.json";

    /// 读 server.json；文件不存在 / 损坏时回落到空配置（保持原有默认行为）。
    pub(crate) fn load() -> Self {
        fs::read_to_string(Self::PATH)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// 写回 server.json（管理页「保存配置」调用）。
    pub(crate) fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(Self::PATH, text).map_err(|e| format!("写入 server.json 失败：{e}"))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SecurityConfig {
    /// 进程内 HTTPS（rustls 终结 TLS）
    pub tls: bool,
    /// TLS 证书路径
    pub tls_cert: String,
    /// TLS 私钥路径
    pub tls_key: String,
    /// 对外协议是否为 HTTPS（决定 Cookie Secure / HSTS）
    pub public_https: bool,
    /// 允许的 Origin 白名单（完整 origin，如 https://a11.example.com）
    pub allowed_origins: Vec<String>,
    /// 会话空闲过期时长
    pub session_ttl: Duration,
    /// 登录失败次数阈值（普通号码，按号码计数）
    pub login_max_fail: usize,
    /// 0 号（PANGU）失败阈值（从严）
    pub pangu_login_max_fail: usize,
    /// IP 层全局失败阈值（防扫号）
    pub ip_login_max_fail: usize,
    /// 限流锁定时长
    pub login_lock: Duration,
    /// 审计日志路径
    pub audit_log: String,
}

impl SecurityConfig {
    pub(crate) fn from_env() -> Self {
        let env_flag = |name: &str| {
            std::env::var(name)
                .map(|v| {
                    let v = v.trim();
                    v.eq_ignore_ascii_case("1") || v.eq_ignore_ascii_case("true")
                })
                .unwrap_or(false)
        };
        let tls = env_flag("A11_TLS");
        // TLS 开启即对外是 HTTPS：Secure cookie 与 HSTS 自动联动，
        // 反向代理场景（外部终结 TLS）则用 A11_PUBLIC_SCHEME=https
        let public_https =
            tls || std::env::var("A11_PUBLIC_SCHEME")
                .map(|v| v.trim().eq_ignore_ascii_case("https"))
                .unwrap_or(false);

        // 阈值类：环境变量优先，其次 server.json，最后默认值。
        let file = ConfigFile::load();
        let pick = |name: &str, from_file: Option<usize>, default: usize| -> usize {
            match std::env::var(name) {
                Ok(_) => env_usize(name, default), // 环境变量出现即优先（含非法值回落默认）
                Err(_) => from_file.filter(|v| *v > 0).unwrap_or(default),
            }
        };
        // allowed_origins：环境变量存在时以它为准（空串 = 清空白名单）；
        // 否则用 server.json；两者都没有则空。
        let allowed_origins = match std::env::var("A11_ALLOWED_ORIGINS") {
            Ok(v) => v
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            Err(_) => file.allowed_origins.clone().unwrap_or_default(),
        };

        Self {
            tls,
            tls_cert: std::env::var("A11_TLS_CERT")
                .unwrap_or_else(|_| "tls/a11_cert.pem".to_string()),
            tls_key: std::env::var("A11_TLS_KEY")
                .unwrap_or_else(|_| "tls/a11_key.pem".to_string()),
            public_https,
            allowed_origins,
            session_ttl: Duration::from_secs(
                pick("A11_SESSION_HOURS", file.session_hours, 24) as u64 * 3600,
            ),
            login_max_fail: pick("A11_LOGIN_MAX_FAIL", file.login_max_fail, 5),
            pangu_login_max_fail: pick(
                "A11_PANGU_LOGIN_MAX_FAIL",
                file.pangu_login_max_fail,
                3,
            ),
            ip_login_max_fail: pick("A11_IP_LOGIN_MAX_FAIL", file.ip_login_max_fail, 20),
            login_lock: Duration::from_secs(
                pick("A11_LOGIN_LOCK_MINUTES", file.login_lock_minutes, 15) as u64 * 60,
            ),
            audit_log: match std::env::var("A11_AUDIT_LOG") {
                Ok(v) => v,
                Err(_) => file
                    .audit_log
                    .clone()
                    .unwrap_or_else(|| "a11_audit.log".to_string()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_file_roundtrip() {
        let c = ConfigFile {
            addr: Some("0.0.0.0:43000".into()),
            manage_port: Some(43001),
            session_hours: Some(8),
            login_max_fail: Some(7),
            pangu_login_max_fail: None,
            ip_login_max_fail: Some(33),
            login_lock_minutes: Some(5),
            allowed_origins: Some(vec!["https://a.example.com".into()]),
            audit_log: Some("custom.log".into()),
        };
        let s = serde_json::to_string(&c).unwrap();
        let back: ConfigFile = serde_json::from_str(&s).unwrap();
        assert_eq!(back.addr.as_deref(), Some("0.0.0.0:43000"));
        assert_eq!(back.manage_port, Some(43001));
        assert_eq!(back.session_hours, Some(8));
        assert_eq!(back.login_max_fail, Some(7));
        assert_eq!(back.ip_login_max_fail, Some(33));
        assert_eq!(back.login_lock_minutes, Some(5));
        assert_eq!(back.audit_log.as_deref(), Some("custom.log"));
    }

    #[test]
    fn empty_config_file_is_all_none() {
        let c: ConfigFile = serde_json::from_str("{}").unwrap();
        assert!(c.session_hours.is_none());
        assert!(c.allowed_origins.is_none());
        assert!(c.addr.is_none());
        assert!(c.manage_port.is_none());
    }

    #[test]
    fn addr_validation() {
        assert!(valid_addr("0.0.0.0:42024"));
        assert!(valid_addr("127.0.0.1:42025"));
        assert!(!valid_addr("0.0.0.0:0"));
        assert!(!valid_addr("0.0.0.0"));
        assert!(!valid_addr("bad:42024"));
        assert_eq!(addr_port("0.0.0.0:43000"), Some(43000));
        assert_eq!(addr_port("bad"), None);
    }
}
