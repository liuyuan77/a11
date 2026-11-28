//! 安全配置：集中读取环境变量，避免散落各处。
//!
//! 反向代理（Caddy）终结 TLS 后，a11 服务端只监听 127.0.0.1，
//! 后端看到的始终是明文 HTTP，无法自行判断对外协议。因此 Cookie 的
//! `Secure` 标志、HSTS 头、CORS 白名单都由环境变量显式配置。
//!
//! | 变量 | 默认 | 含义 |
//! |---|---|---|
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

use std::time::Duration;

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(default)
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
        let allowed_origins = std::env::var("A11_ALLOWED_ORIGINS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        Self {
            tls,
            tls_cert: std::env::var("A11_TLS_CERT")
                .unwrap_or_else(|_| "tls/a11_cert.pem".to_string()),
            tls_key: std::env::var("A11_TLS_KEY")
                .unwrap_or_else(|_| "tls/a11_key.pem".to_string()),
            public_https,
            allowed_origins,
            session_ttl: Duration::from_secs(env_usize("A11_SESSION_HOURS", 24) as u64 * 3600),
            login_max_fail: env_usize("A11_LOGIN_MAX_FAIL", 5),
            pangu_login_max_fail: env_usize("A11_PANGU_LOGIN_MAX_FAIL", 3),
            ip_login_max_fail: env_usize("A11_IP_LOGIN_MAX_FAIL", 20),
            login_lock: Duration::from_secs(
                env_usize("A11_LOGIN_LOCK_MINUTES", 15) as u64 * 60,
            ),
            audit_log: std::env::var("A11_AUDIT_LOG")
                .unwrap_or_else(|_| "a11_audit.log".to_string()),
        }
    }
}
