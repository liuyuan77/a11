//! a11 服务端（bin 入口）：登录认证、统一会话模型、消息持久化与离线缓存。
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
//! 1. [`main`]     —— 本文件：参数、打开既有库、绑端口并启动 axum 服务（HTTP / HTTPS）
//! 2. [`state`]    —— 会话（cookie token → 用户）与全局状态、事件投递
//! 3. [`db`]       —— 开库校验与工号登录查找（re-export 自 a11-core::db；建库能力不在服务端）
//! 4. [`query`]    —— 用户/会话快照、建会话
//! 5. [`api`]      —— 命令分发（ClientMsg → 各业务模块）
//! 6. [`api_auth`] —— 登录 / 登出 / 主动改密
//! 7. [`api_chat`] —— 通讯录、会话、消息分页、增量块
//! 8. [`api_admin`]—— 身份证查阅 / 单人录入
//! 9. [`http`]     —— Axum 路由与中间件（CORS / 安全头 / 会话 Cookie）
//! 10. [`util`]    —— 通用工具（re-export 自 a11-core::util）
//! 11. [`manage`]  —— 回环管理口（状态 / 配置 / 优雅关停，仅 127.0.0.1）
//!
//! # 领域模型约定
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 线上 JSON 用十进制字符串承载 id，避免 JS Number 精度丢失。
//! - 会话即 `Group`，成员关系即 `Relation { id, parent }`；2 人组为私聊，≥3 人为群聊。

mod api;
mod api_admin;
mod api_auth;
mod api_terminal;
mod api_chat;
mod audit;
mod config;
mod db;
mod http;
mod manage;
mod query;
mod state;
mod tls;
mod util;

use anyhow::{bail, Context, Result};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::watch;

use a11::model::BeijingTimeId;

use crate::db::open_db;
use crate::manage::ManageState;
use crate::state::AppState;

/// 等待关停信号：watch 初始为 false，管理口 send(true) 后返回。
async fn wait_shutdown(mut rx: watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    let _ = rx.changed().await;
}

#[tokio::main]
async fn main() -> Result<()> {
    let started = Instant::now();
    // 端口：命令行位置参数 > A11_ADDR/A11_MANAGE_PORT > server.json > 默认。
    // 默认绑 0.0.0.0 让局域网可访问；管理口永远只绑回环，且两口不能同端口。
    let addr = config::resolve_addr(std::env::args().nth(1).as_deref());
    let manage_port = config::resolve_manage_port();
    if config::addr_port(&addr) == Some(manage_port) {
        bail!(
            "业务口与管理口不能用同一端口 {manage_port}：请改 server.json 的 addr / manage_port，或设 A11_ADDR / A11_MANAGE_PORT"
        );
    }
    let manage_addr = format!("127.0.0.1:{manage_port}");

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

    // 关停信号：管理口发送，业务口与管理口各自监听并优雅退出。
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // 先取 TLS 配置（state 会移入 router）
    let (tls_on, tls_cert, tls_key) = (
        state.config.tls,
        state.config.tls_cert.clone(),
        state.config.tls_key.clone(),
    );
    let app = http::build_router(state.clone());

    // 管理口只绑回环、永远明文 HTTP（不经外部 TLS），两个服务共享关停信号。
    let manage_state = ManageState::new(
        state,
        shutdown_tx,
        started,
        addr.clone(),
        manage_addr.clone(),
    );
    let manage_app = manage::build_router(manage_state);

    if tls_on {
        // 进程内 HTTPS：rustls 终结 TLS，自签证书首次启动自动生成
        tls::ensure_cert(&tls_cert, &tls_key).context("准备 TLS 证书失败")?;
        let server_cfg = tls::server_config(&tls_cert, &tls_key)?;
        let tls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(server_cfg);
        let addr: SocketAddr = addr.parse().context("地址格式错误")?;
        println!("[a11 服务端] 已启动（HTTPS），浏览器访问 https://{addr}");
        println!("[提示] 自签证书首次访问会有“不安全”警告，选“高级 → 继续前往”即可");
        println!("[a11 管理口] 已启动（仅本机）：http://{manage_addr}");
        println!("[提示] 配置修改与优雅关停请访问管理口，业务口不提供这些能力");

        let handle = axum_server::Handle::new();
        let h2 = handle.clone();
        let rx2 = shutdown_rx.clone();
        tokio::spawn(async move {
            wait_shutdown(rx2).await;
            h2.graceful_shutdown(Some(Duration::from_secs(8)));
        });

        let manage_rx = shutdown_rx.clone();
        let manage_task = tokio::spawn(async move {
            let listener = TcpListener::bind(&manage_addr)
                .await
                .expect("管理口绑定端口失败");
            axum::serve(listener, manage_app.into_make_service())
                .with_graceful_shutdown(wait_shutdown(manage_rx))
                .await
        });

        let result = axum_server::bind_rustls(addr, tls_cfg)
            .handle(handle)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .context("服务异常退出（含绑定端口失败）");
        let _ = manage_task.await;
        result?;
    } else {
        let listener = TcpListener::bind(&addr).await.context("绑定端口失败")?;
        println!("[a11 服务端] 已启动，浏览器访问 http://{addr}");
        println!("[a11 管理口] 已启动（仅本机）：http://{manage_addr}");

        let manage_rx = shutdown_rx.clone();
        let manage_task = tokio::spawn(async move {
            let listener = TcpListener::bind(&manage_addr)
                .await
                .expect("管理口绑定端口失败");
            axum::serve(listener, manage_app.into_make_service())
                .with_graceful_shutdown(wait_shutdown(manage_rx))
                .await
        });

        let result = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(wait_shutdown(shutdown_rx))
        .await
        .context("服务异常退出");
        let _ = manage_task.await;
        result?;
    }
    println!("[a11 服务端] 已优雅关停");
    Ok(())
}
