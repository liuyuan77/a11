//! a11 服务端（bin 入口）：认证 + 角色、统一会话模型、消息持久化与离线缓存。
//!
//! # 架构
//!
//! 服务端内置 HTTP(S) 服务，浏览器直接访问即用（无独立客户端）：
//!
//! - `GET /`、`GET /css/*`、`GET /js/*` —— 静态网页（frontend/ 目录）
//! - `POST /api/cmd` —— 命令：请求体即一条 `ClientMsg`（JSON），
//!   响应为 `{"ok":true,"responses":[ServerMsg...]}` 或 `{"ok":false,"error":"..."}`
//! - `GET /api/events` —— 事件轮询：返回该会话积压的 `[ServerMsg...]`
//!
//! 身份库与花名册导入都不在服务端：库由 pangu 本地初始化工具创建
//! （`pangu.exe --init <库路径>`），Excel 解析/批量写入也只在 pangu；
//! 服务端只打开既有库，不新建、不迁移、不注入创世账号——避免形成后门。
//!
//! # 文件分工（按阅读次序）
//!
//! 1. [`main`]     —— 本文件：参数、打开既有库、绑端口、accept 循环
//! 2. [`state`]    —— 会话（cookie token → 用户）与全局状态、事件投递
//! 3. [`db`]       —— 开库校验与工号登录查找（re-export 自 a11-core::db；建库能力不在服务端）
//! 4. [`query`]    —— 用户/会话快照、建会话
//! 5. [`api`]      —— 命令分发（ClientMsg → 各业务模块）
//! 6. [`api_auth`] —— 登录 / 登出 / 主动改密
//! 7. [`api_chat`] —— 通讯录、会话、消息分页、增量块
//! 8. [`api_admin`]—— 身份证查阅 / 单人录入
//! 9. [`http`]     —— 手写 HTTP/1.1 编解码与路由
//! 10. [`util`]    —— 通用工具（re-export 自 a11-core::util）
//!
//! # 领域模型约定
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 线上 JSON 用十进制字符串承载 id，避免 JS Number 精度丢失。
//! - 会话即 `Group`，成员关系即 `Relation { id, parent }`；2 人组为私聊，≥3 人为群聊。

mod api;
mod api_admin;
mod api_auth;
mod api_device;
mod api_chat;
mod audit;
mod config;
mod db;
mod http;
mod query;
mod state;
mod tls;
mod util;

use anyhow::{Context, Result};
use std::net::SocketAddr;
use tokio::net::TcpListener;

use a11::model::BeijingTimeId;

use crate::db::open_db;
use crate::state::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:42024".to_string());
    // 时间 id 生成器：next_id 每次读时钟并保证单调，初始值 0 即可
    let ids = BeijingTimeId::new(0);
    // 只打开盘古建好的库：库不存在 / 结构不符直接报错退出，不自建、不迁移。
    let conn = open_db()?;
    let cfg = config::SecurityConfig::from_env();
    let audit = match audit::AuditLog::open(&cfg.audit_log) {
        Ok(a) => Some(a),
        Err(e) => {
            eprintln!("[警告] 审计日志无法打开（{}），本轮不记录审计", e);
            None
        }
    };
    let state = AppState::new(conn, ids, cfg, audit);

    // 先取 TLS 配置（state 会移入 router）
    let (tls_on, tls_cert, tls_key) = (
        state.config.tls,
        state.config.tls_cert.clone(),
        state.config.tls_key.clone(),
    );
    let app = http::build_router(state);

    if tls_on {
        // 进程内 HTTPS：rustls 终结 TLS，自签证书首次启动自动生成
        tls::ensure_cert(&tls_cert, &tls_key).context("准备 TLS 证书失败")?;
        let server_cfg = tls::server_config(&tls_cert, &tls_key)?;
        let tls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(server_cfg);
        let addr: SocketAddr = addr.parse().context("地址格式错误")?;
        println!("[a11 服务端] 已启动（HTTPS），浏览器访问 https://{addr}");
        println!("[提示] 自签证书首次访问会有“不安全”警告，选“高级 → 继续前往”即可");
        axum_server::bind_rustls(addr, tls_cfg)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .context("服务异常退出（含绑定端口失败）")?;
    } else {
        // axum 路由与中间件见 http::build_router；
        // ConnectInfo 让处理器拿到 TCP 对端 IP（登录限流用）。
        let listener = TcpListener::bind(&addr).await.context("绑定端口失败")?;
        println!("[a11 服务端] 已启动，浏览器访问 http://{addr}");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .context("服务异常退出")?;
    }
    Ok(())
}
