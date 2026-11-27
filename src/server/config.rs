//! 安全配置：集中读取环境变量，避免散落各处。
//!
//! 反向代理（Caddy）终结 TLS 后，a11 服务端只监听 127.0.0.1，
//! 后端看到的始终是明文 HTTP，无法自行判断对外协议。因此 Cookie 的
//! `Secure` 标志、HSTS 头、CORS 白名单都由环境变量显式配置。
//!
//! | 变量 | 默认 | 含义 |
//! |---|---|---|
//! | `A11_PUBLIC_SCHEME` | `http` | 对外协议，`https` 时启用 Cookie Secure + HSTS |
//! | `A11_ALLOWED_ORIGINS` | 空 | 允许的跨源 Origin（逗号分隔）；空则拒绝所有跨源 |
//! | `A11_SESSION_HOURS` | 24 | 会话空闲过期时长（小时） |
//! | `A11_LOGIN_MAX_FAIL` | 5 | 登录失败次数阈值 |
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
    /// 对外协议是否为 HTTPS（决定 Cookie Secure / HSTS）
    pub public_https: bool,
    /// 允许的 Origin 白名单（完整 origin，如 https://a11.example.com）
    pub allowed_origins: Vec<String>,
    /// 会话空闲过期时长
    pub session_ttl: Duration,
    /// 登录失败次数阈值
    pub login_max_fail: usize,
    /// 限流锁定时长
    pub login_lock: Duration,
    /// 审计日志路径
    pub audit_log: String,
}

impl SecurityConfig {
    pub(crate) fn from_env() -> Self {
        let public_https = std::env::var("A11_PUBLIC_SCHEME")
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
            public_https,
            allowed_origins,
            session_ttl: Duration::from_secs(env_usize("A11_SESSION_HOURS", 24) as u64 * 3600),
            login_max_fail: env_usize("A11_LOGIN_MAX_FAIL", 5),
            login_lock: Duration::from_secs(
                env_usize("A11_LOGIN_LOCK_MINUTES", 15) as u64 * 60,
            ),
            audit_log: std::env::var("A11_AUDIT_LOG")
                .unwrap_or_else(|_| "a11_audit.log".to_string()),
        }
    }
}
