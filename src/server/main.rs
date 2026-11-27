//! a11 服务端（bin 入口）：认证 + 角色、统一会话模型、消息持久化与离线缓存。
//!
//! # 架构
//!
//! 服务端内置 HTTP 服务，浏览器直接访问即用（无独立客户端）：
//!
//! - `GET /`、`GET /css/*`、`GET /js/*` —— 静态网页（frontend/ 目录）
//! - `POST /api/cmd` —— 命令：请求体即一条 `ClientMsg`（JSON），
//!   响应为 `{"ok":true,"responses":[ServerMsg...]}` 或 `{"ok":false,"error":"..."}`
//! - `GET /api/events` —— 事件轮询：返回该会话积压的 `[ServerMsg...]`
//! - `POST /api/import_excel` —— PANGU 特殊公民：上传花名册 xlsx 原始字节，
//!   返回解析出的用户清单预览（不写库）；确认后用 `import_users` 命令入库
//!
//! # 文件分工（按阅读次序）
//!
//! 1. [`main`]     —— 本文件：参数、建库、绑端口、accept 循环
//! 2. [`state`]    —— 会话（cookie token → 用户）与全局状态、事件投递
//! 3. [`db`]       —— 表结构、旧库迁移、创世种子、四类登录标识查找
//! 4. [`query`]    —— 用户/会话快照、建会话
//! 5. [`api`]      —— 命令分发（ClientMsg → 各业务模块）
//! 6. [`api_auth`] —— 注册 / 登录 / 登出
//! 7. [`api_chat`] —— 通讯录、会话、消息分页、增量块
//! 8. [`api_admin`]—— 改角色、花名册导入（守卫 / 预览 / 入库）
//! 9. [`http`]     —— 手写 HTTP/1.1 编解码与路由
//! 10. [`import`]  —— 花名册 xlsx 解析与严格校验
//!
//! # 领域模型约定
//!
//! - 所有主键都是领域 `Id<i64>`（kind + time 位编码），数据库以 INTEGER 存储。
//! - 线上 JSON 用十进制字符串承载 id，避免 JS Number 精度丢失。
//! - 会话即 `Group`，成员关系即 `Relation { id, parent }`；2 人组为私聊，≥3 人为群聊。

mod api;
mod api_admin;
mod api_auth;
mod api_chat;
mod audit;
mod config;
mod db;
mod http;
mod import;
mod query;
mod state;
mod util;

use anyhow::{Context, Result};
use tokio::net::TcpListener;

use a11::model::BeijingTimeId;

use crate::db::init_db;
use crate::state::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:42024".to_string());
    // 时间 id 生成器：next_id 每次读时钟并保证单调，初始值 0 即可
    let mut ids = BeijingTimeId::new(0);
    let conn = init_db(&mut ids)?;
    let cfg = config::SecurityConfig::from_env();
    let audit = match audit::AuditLog::open(&cfg.audit_log) {
        Ok(a) => Some(a),
        Err(e) => {
            eprintln!("[警告] 审计日志无法打开（{}），本轮不记录审计", e);
            None
        }
    };
    let state = AppState::new(conn, ids, cfg, audit);

    let listener = TcpListener::bind(&addr).await.context("绑定端口失败")?;
    println!("[a11 服务端] 已启动，浏览器访问 http://{addr}");

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let st = state.clone();
                tokio::spawn(async move {
                    if let Err(e) = http::handle_conn(stream, st).await {
                        eprintln!("[警告] 请求异常: {e}");
                    }
                });
            }
            Err(e) => eprintln!("[警告] 接受连接失败: {e}"),
        }
    }
}
