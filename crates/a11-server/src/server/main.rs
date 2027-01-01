//! A11服务（bin 入口）：登录认证、统一会话模型、消息持久化与离线缓存。
//!
//! # 架构
//!
//! A11服务内置 HTTP(S) 服务，浏览器直接访问即用（无独立客户端）：
//!
//! - `GET /`、`GET /css/*`、`GET /js/*` —— 静态网页（frontend/ 目录）
//! - `POST /api/cmd` —— 命令：请求体即一条 `ClientMsg`（JSON），
//!   响应为 `{"ok":true,"responses":[ServerMsg...]}` 或 `{"ok":false,"error":"..."}`
//! - `GET /api/events` —— 事件轮询：返回该会话积压的 `[ServerMsg...]`
//!
//! 资源调度中心与花名册导入都不在A11服务：库由 pangu 本地初始化工具创建
//! （`pangu.exe --init <库路径>`），Excel 解析/批量写入也只在 pangu；
//! A11服务只打开既有库，不新建、不迁移、不注入创世账号——避免形成后门。
//!
//! # 文件分工（按阅读次序）
//!
//! 1. [`main`]     —— 本文件：参数、打开既有库、绑端口并启动 axum 服务（HTTP / HTTPS）
//! 2. [`state`]    —— 会话（cookie token → 用户）与全局状态、事件投递
//! 3. [`db`]       —— 开库校验与工号登录查找（re-export 自 a11-core::db；建库能力不在A11服务）
//! 4. [`query`]    —— 用户/会话快照、建会话
//! 5. [`api`]      —— 命令分发（ClientMsg → 各业务模块）
//! 6. [`api_auth`] —— 登录 / 登出 / 主动改密
//! 7. [`api_chat`] —— 通讯录、会话、消息分页、增量
//! 8. [`api_admin`]—— 身份证查阅 / 单人录入
//! 9. [`http`]     —— Axum 路由与中间件（CORS / 安全头 / 会话 Cookie）
//! 10. [`util`]    —— 通用工具（re-export 自 a11-core::util）
//! 11. [`manage`]  —— 管理口（状态 / 配置 / 优雅关停，局域网可访问，须 PANGU 登录）
//!
//! # 领域模型约定
//!
//! - 所有主键都是领域 `Id`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 线上 JSON 用十进制字符串承载 id，避免 JS Number 精度丢失。
//! - 会话即 `Group`，成员关系即 `Relation { id, parent }`；2 人组为私聊，≥3 人为群聊。

// release 构建隐藏控制台黑窗：服务常驻后台，状态/配置/关停都在网页管理口完成。
// debug 构建保留控制台便于开发调试，且 e2e 测试靠它启动（不依赖输出，但保留无害）。
// 隐藏后原 println!/eprintln! 不可见，启动/错误信息统一经 bootlog 落盘到 server.log。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod api_admin;
mod api_auth;
mod api_device;
mod api_dispatch;
mod api_notice;
mod api_terminal;
mod api_chat;
mod api_llm_device;
mod api_flow;
mod api_migration;
mod flow_engine;
mod llm;
mod kb;
mod api_resource;
mod api_session;
mod api_sync;
mod api_md;
mod audit;
mod bootlog;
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

use a11::model::SystemTimeId;

use crate::db::open_db;
use crate::manage::{ManageState, ShutdownAction};
use crate::state::AppState;

/// 等待关停信号：watch 初始为 Stop，管理口 send(Stop/Restart) 后返回。
async fn wait_shutdown(mut rx: watch::Receiver<ShutdownAction>) {
    if *rx.borrow() != ShutdownAction::Stop {
        return;
    }
    let _ = rx.changed().await;
}

/// 优雅重启：在旧进程的两个服务都退出、端口释放后，拉起一个新进程接管。
///
/// 新进程沿用本次启动的命令行参数（业务口地址）与环境变量（A11_DB / TLS / 端口等），
/// 工作目录也一致；不继承管理会话（token 只在内存，重启自然失效，需重新登录）。
/// Windows 上用 CREATE_NO_WINDOW：新进程不弹控制台黑窗（与 release GUI 子系统一致），
/// 不再用 CREATE_NEW_CONSOLE——那会为每次重启弹出一个新的 cmd 窗口。
fn respawn_self() -> Result<()> {
    use std::ffi::OsString;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    #[cfg(windows)]
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let exe = std::env::current_exe().context("取当前程序路径失败")?;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut cmd = Command::new(&exe);
    cmd.args(&args);
    // 标记子进程为重启产生：它不应再次弹出管理页（只有最初双击那次才弹）。
    cmd.env("A11_RESPAWNED", "1");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    match cmd.spawn() {
        Ok(child) => {
            bootlog::log_line(&format!(
                "[A11服务] 已拉起新进程（PID {}），本进程退出",
                child.id()
            ));
            Ok(())
        }
        Err(e) => Err(anyhow::anyhow!("拉起新进程失败：{e}")),
    }
}

/// release 启动成功后，用系统默认浏览器打开回环管理口配置页，替代原来的 cmd 黑窗
/// ——弹出来的是网页配置（状态/配置/优雅关停），比一个只有几行字的控制台有用。
///
/// `scheme` 与业务口保持一致：TLS 开启时管理口也是 HTTPS，故这里传 "https"。
/// 三重保护，避免误弹 / 重复弹：
/// - 仅 release（非 debug）构建启用；debug 与 e2e 不受影响；
/// - `A11_RESPAWNED=1` 的重启子进程不弹（只有用户最初启动那次弹）；
/// - `A11_NO_OPEN_MANAGE=1` 可显式关闭（无人值守 / 服务器无桌面场景）。
#[cfg(not(debug_assertions))]
fn open_manage_page(manage_addr: &str, scheme: &str) {
    use std::process::Command;
    #[cfg(windows)]
    use std::os::windows::process::CommandExt;

    if std::env::var_os("A11_RESPAWNED").is_some()
        || std::env::var_os("A11_NO_OPEN_MANAGE").is_some()
    {
        return;
    }
    let url = format!("{scheme}://{manage_addr}/");
    let mut cmd = Command::new("cmd");
    cmd.args(["/c", "start", "", &url]);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(_) => bootlog::log_line(&format!("[a11] 已打开管理口配置页：{url}")),
        Err(e) => bootlog::log_line(&format!("[警告] 自动打开管理页失败：{e}；请手动访问 {url}")),
    }
}

#[cfg(debug_assertions)]
fn open_manage_page(_manage_addr: &str, _scheme: &str) {}

/// 入口薄壳：GUI 子系统下没有控制台，顶层 `Err`（端口占用 / 库打不开 / 证书失败等）
/// 若直接由运行时打印会看不到，这里统一落盘到 server.log 再以非 0 退出。
#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        bootlog::log_line(&format!("[A11服务] 启动失败：{e:#}"));
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let started = Instant::now();
    // 端口：命令行位置参数 > A11_ADDR/A11_MANAGE_PORT > server.json > 默认。
    // 两口都绑 0.0.0.0 让局域网可访问；管理口仍须 PANGU 工号+密码登录，且两口不能同端口。
    let addr = config::resolve_addr(std::env::args().nth(1).as_deref());
    let manage_port = config::resolve_manage_port();
    if config::addr_port(&addr) == Some(manage_port) {
        bail!(
            "业务口与管理口不能用同一端口 {manage_port}：请改 server.json 的 addr / manage_port，或设 A11_ADDR / A11_MANAGE_PORT"
        );
    }
    let manage_addr = format!("0.0.0.0:{manage_port}");
    // 自动打开配置页用回环地址（0.0.0.0 不是可访问的主机地址）。
    let manage_local = format!("127.0.0.1:{manage_port}");

    // 时间 id 生成器：next_id 每次读时钟并保证单调，初始值 0 即可
    let ids = SystemTimeId::new(0);
    // 只打开盘古建好的库：库不存在 / 结构不符直接报错退出，不自建、不迁移。
    let conn = open_db()?;
    // 日志结构化入库：v3.7 起 app_log 归位资源调度中心，注册独立连接往盘古建好的
    // main.app_log 填内容（续写盘古建库审计）。A11服务不建表；失败只警告不中断。
    let id_path = a11::db::identity_db_path();
    bootlog::attach_log_db(std::path::Path::new(&id_path));
    let cfg = config::SecurityConfig::from_env();
    let audit = match audit::AuditLog::open(&cfg.audit_log) {
        Ok(a) => Some(a),
        Err(e) => {
            bootlog::log_line(&format!("[警告] 审计日志无法打开（{e}），本轮不记录审计"));
            None
        }
    };
    let state = AppState::new(conn, ids, cfg, audit);
    {
        let b = state.clock_baseline();
        bootlog::log_line(&format!(
            "[校时] 基准：来源={} 偏差={}ms 校准时刻={} 外部核对={}",
            b.ref_source, b.offset_ms, b.calibrated_at_ms, b.verified
        ));
        if !b.verified {
            bootlog::log_line("[校时] 提示：本机时钟未经外部参考源核对，建议开天前设置 A11_TIME_REF_URL");
        }
    }

    // 聊天侧表结构（messages.state 列 + 流程/资源登记表）启动即校验：
    // 结构由盘古建好，A11服务只确认，缺表直接在启动日志里可见。
    if let Err(e) = api_chat::ensure_chat_tables(&state) {
        bootlog::log_line(&format!("[警告] 聊天表结构校验失败：{e:#}"));
    }
    if let Err(e) = flow_engine::ensure_tables(&state) {
        bootlog::log_line(&format!("[警告] 流程/资源表结构校验失败：{e:#}"));
    }
    // 三类资源本体（人事 / IT / 资源调度中心）登记到 main.resources，判权与读者名单开箱可用。
    if let Err(e) = api_resource::ensure_scope_resources(&state) {
        bootlog::log_line(&format!("[警告] 资源本体登记失败：{e:#}"));
    }

    // 第一层移交（软件层面，2026-12-18 定调）：服务器启动 → 盘古放弃服务器职责，
    // 自持库（资源调度中心 + 信息中心）从 PANGU 归本机 Server:id（幂等）。
    // IT / HR 属A11桌面侧：开天时 owner 已是 PANGU 用户、数据无需改；第二层权限移交
    // 由 PANGU 用户走正常双边确认（--transfer / 移交页）。见《资源移交规则.md》§2.7。
    match flow_engine::server_id(&state) {
        Ok(sid) => match a11::transfer::handover_server_part(&state.db.lock().unwrap(), sid) {
            Ok(rep) => bootlog::log_line(&format!(
                "[移交] 服务器启动自持库归 Server:{sid}（本次 {} 个、已归位 {} 个）",
                rep.moved.len(),
                rep.unchanged.len()
            )),
            Err(e) => bootlog::log_line(&format!("[警告] 服务器启动自持库移交失败：{e:#}")),
        },
        Err(e) => bootlog::log_line(&format!("[警告] 取 Server:id 失败，跳过启动移交：{e:#}")),
    }

    // 关停信号：管理口发送 Stop/Restart，业务口与管理口各自监听并优雅退出。
    // 另留一个 receiver 读最终动作，决定进程是直接退出还是拉起新进程。
    let (shutdown_tx, shutdown_rx) = watch::channel(ShutdownAction::Stop);
    let action_rx = shutdown_rx.clone();

    // 先取 TLS 配置（state 会移入 router）
    let (tls_on, tls_cert, tls_key) = (
        state.config.tls,
        state.config.tls_cert.clone(),
        state.config.tls_key.clone(),
    );
    let app = http::build_router(state.clone());

    // 管理口对局域网开放（仍须 PANGU 登录）；TLS 开启时与业务口共用同一套 rustls
    // 配置（同一张自签证书，SAN 含本机全部 IP），也走 HTTPS；两服务共享关停信号。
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
        let tls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(server_cfg.clone());
        let manage_tls_cfg = axum_server::tls_rustls::RustlsConfig::from_config(server_cfg);
        let addr: SocketAddr = addr.parse().context("地址格式错误")?;
        let manage_addr_sock: SocketAddr = manage_addr.parse().context("管理口地址格式错误")?;
        bootlog::log_line(&format!("[A11服务] 已启动（HTTPS），浏览器访问 https://{addr}"));
        bootlog::log_line("[提示] 自签证书首次访问会有“不安全”警告，选“高级 → 继续前往”即可");
        bootlog::log_line(&format!(
            "[a11 管理口] 已启动（局域网可访问 · HTTPS）：https://{manage_local}（管理口监听 {manage_addr}）"
        ));
        bootlog::log_line("[提示] 配置修改与优雅关停请访问管理口，须 PANGU 工号+密码登录；业务口不提供这些能力");
        open_manage_page(&manage_local, "https");

        let handle = axum_server::Handle::new();
        let h2 = handle.clone();
        let rx2 = shutdown_rx.clone();
        tokio::spawn(async move {
            wait_shutdown(rx2).await;
            h2.graceful_shutdown(Some(Duration::from_secs(8)));
        });

        // 管理口同样用 bind_rustls + Handle 做优雅关停，与业务口共享关停信号。
        let manage_handle = axum_server::Handle::new();
        let mh2 = manage_handle.clone();
        let mrx = shutdown_rx.clone();
        tokio::spawn(async move {
            wait_shutdown(mrx).await;
            mh2.graceful_shutdown(Some(Duration::from_secs(8)));
        });
        let manage_task = tokio::spawn(async move {
            axum_server::bind_rustls(manage_addr_sock, manage_tls_cfg)
                .handle(manage_handle)
                .serve(manage_app.into_make_service())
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
        bootlog::log_line(&format!("[A11服务] 已启动，浏览器访问 http://{addr}"));
        bootlog::log_line(&format!(
            "[a11 管理口] 已启动（局域网可访问）：http://{manage_local}（管理口监听 {manage_addr}）"
        ));
        open_manage_page(&manage_local, "http");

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
    let action = *action_rx.borrow();
    if action == ShutdownAction::Restart {
        // 两个服务都已退出、端口已释放，此时拉起新进程接管。
        if let Err(e) = respawn_self() {
            bootlog::log_line(&format!("[A11服务] 重启失败：{e}；请用 start-secure.bat 手动启动"));
            return Err(e);
        }
        bootlog::log_line("[A11服务] 已交班给新进程");
    } else {
        bootlog::log_line("[A11服务] 已优雅关停");
    }
    llm::stop_service();
    Ok(())
}
