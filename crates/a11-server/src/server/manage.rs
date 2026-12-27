//! 管理口：运行状态、配置查看/落盘、优雅关停（局域网可访问，须 PANGU 登录）。
//!
//! # 为什么单独开一个端口
//!
//! 业务口（默认 42024，端口可配）对局域网开放，任何操作都带业务会话；
//! 管理动作（尤其关停与改配置）不能混在里面。管理口同样绑 `0.0.0.0`
//! （默认 42025，端口可配），局域网可访问；访问保护不靠网络隔离，而靠
//! **PANGU 工号 11 + 密码**登录，与管理会话完全隔离（2026-12-18 用户定调）。
//!
//! # 优雅关停
//!
//! 点「关停服务」不直接杀进程，而是经 watch 通道通知 main：
//! main 调 `Handle::graceful_shutdown`，停止接新请求、等在途请求（含数据库写入）
//! 收尾后再退出。这样不会像 taskkill 那样把 SQLite 写一半就掐断。
//!
//! # 配置来源
//!
//! 管理页展示「当前生效配置」（`SecurityConfig`，环境变量优先级最高）与
//! 「server.json 内容」（管理页可改，下次重启生效）。TLS 类只能改 start.bat，
//! 页面明确标注，避免改了不生效的困惑。

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::config::{addr_port, valid_addr, ConfigFile, SecurityConfig};
use crate::db::find_login;
use crate::state::AppState;
use crate::util::{to_wire, verify_password};
use a11::util::{datetime_i64_from_text, datetime_of_id, datetime_text};

/// 管理会话 cookie（与业务 `a11_sid` 完全隔离；局域网可访问，HTTPS 时加 Secure）。
const MGMT_COOKIE: &str = "a11_mgmt";

/// 管理口审计主体：管理口只有 PANGU 一个账号，subject 恒为其工号。
///
/// 一律取 [`a11::db::PANGU_ID`]，禁止写死字面量——2026-12-18 发现 8 处审计
/// subject 仍是 `8e6a5f0`（PANGU 0→11）之前的 `"0"`，导致按工号 11 检索不到
/// 管理口操作。唯一例外是「非 PANGU 工号尝试登录」（身份未知，记 `"?"`）。
fn mgmt_subject() -> String {
    a11::db::PANGU_ID.to_string()
}

/// 关停动作：管理口发 Stop 或 Restart，main 在双服务优雅退出后据此决定是否拉起新进程。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ShutdownAction {
    #[default]
    Stop,
    Restart,
}

#[derive(Clone)]
pub(crate) struct ManageState {
    pub(crate) app: AppState,
    /// 已签发的管理会话 token（单管理员：PANGU）；重启即失效，须重新登录。
    tokens: Arc<Mutex<HashSet<String>>>,
    /// 关停信号：管理 handler 发 Stop/Restart，main 收后优雅关停（重启时再拉起新进程）。
    shutdown_tx: watch::Sender<ShutdownAction>,
    /// 进程启动时刻（展示运行时长）。
    started: Arc<Instant>,
    /// 业务口监听地址（展示用）。
    listen: Arc<String>,
    /// 管理口监听地址（展示用）。
    manage_listen: Arc<String>,
}

impl ManageState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        app: AppState,
        shutdown_tx: watch::Sender<ShutdownAction>,
        started: Instant,
        listen: String,
        manage_listen: String,
    ) -> Self {
        Self {
            app,
            tokens: Arc::new(Mutex::new(HashSet::new())),
            shutdown_tx,
            started: Arc::new(started),
            listen: Arc::new(listen),
            manage_listen: Arc::new(manage_listen),
        }
    }

    fn new_token() -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn authed(&self, headers: &HeaderMap) -> bool {
        let Some(token) = mgmt_cookie(headers) else {
            return false;
        };
        self.tokens.lock().unwrap().contains(&token)
    }
}

/// 组装管理口路由：管理页 + 登录 + 状态 + 配置 + 关停 + 资源调度中心阅读（只读）。
pub(crate) fn build_router(state: ManageState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/status", get(status))
        .route("/api/config", post(save_config))
        .route("/api/shutdown", post(shutdown_now))
        .route("/api/restart", post(restart_now))
        .route("/api/identity/overview", get(identity_overview))
        .route("/api/identity/table", get(identity_table))
        .route("/api/identity/audit", get(identity_audit))
        .with_state(state)
        .layer(axum::middleware::from_fn(security_mw))
}

async fn security_mw(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    // 与业务口一致：HTML 响应补 charset=utf-8，避免 WebView2 + nosniff 下按
    // 系统默认 GBK 解码导致中文乱码（下载类二进制 content-type 不动）。
    if h.get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_ascii_lowercase().starts_with("text/html"))
        .unwrap_or(false)
    {
        h.insert(CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    }
    h.insert("X-Content-Type-Options", HeaderValue::from_static("nosniff"));
    h.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    h.insert("Referrer-Policy", HeaderValue::from_static("no-referrer"));
    // 管理页内联了样式与脚本（本机管理口，风险面仅回环）；放宽这两项以正常渲染。
    h.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

// ============================================================
// 处理器
// ============================================================

async fn index() -> Html<String> {
    // 与A11桌面前端共用同一份 I64 / I128 显示格式工具（单一真源，不各写一套）。
    let helper64 = include_str!("../../../../frontend/js/displayI64.js");
    let helper128 = include_str!("../../../../frontend/js/displayI128.js");
    Html(include_str!("manage.html").replace(
        "</body>",
        &format!("<script>{helper64}</script>\n<script>{helper128}</script>\n</body>"),
    ))
}

/// 管理口登录：只认 PANGU（工号 0）+ 密码，成功签发独立管理会话。
async fn login(
    State(st): State<ManageState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // 已登录则直接放行
    if st.authed(&headers) {
        return json_ok(json!({"ok": true}));
    }
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    let password = body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    // 只认 PANGU 工号（11）：把 "11" / "0011" 这类输入统一按 parse_login_number 处理
    let is_pangu = matches!(
        a11::db::parse_login_number(id),
        Some(n) if n == a11::db::PANGU_ID as u64
    );
    if !is_pangu {
        st.app.audit("mgmt_login_fail", "?", "非 PANGU 工号尝试登录管理口");
        return json_err(StatusCode::FORBIDDEN, "管理口仅 PANGU（工号 11）可登录");
    }
    let verified = {
        let db = st.app.db.lock().unwrap();
        match find_login(&db, id) {
            Ok((_, hash, ..)) => verify_password(password, &hash),
            Err(_) => false,
        }
    };
    if !verified {
        st.app.audit("mgmt_login_fail", &mgmt_subject(), "PANGU 管理口密码错误");
        return json_err(StatusCode::UNAUTHORIZED, "密码错误");
    }
    let token = ManageState::new_token();
    st.tokens.lock().unwrap().insert(token.clone());
    st.app.audit("mgmt_login_ok", &mgmt_subject(), "管理口登录成功");
    let mut res = json_ok(json!({"ok": true})).into_response();
    let secure = if st.app.config.public_https { "; Secure" } else { "" };
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{MGMT_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict{secure}"
    )) {
        res.headers_mut().insert(SET_COOKIE, v);
    }
    res
}

async fn logout(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    if let Some(token) = mgmt_cookie(&headers) {
        st.tokens.lock().unwrap().remove(&token);
        st.app.audit("mgmt_logout", &mgmt_subject(), "管理口退出");
    }
    let mut res = json_ok(json!({"ok": true})).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{MGMT_COOKIE}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
    )) {
        res.headers_mut().insert(SET_COOKIE, v);
    }
    res
}

/// 运行状态 + 当前生效配置 + server.json 内容 + 配置来源标注。
async fn status(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    let cfg: &SecurityConfig = &st.app.config;
    let (users, online) = {
        let db = st.app.db.lock().unwrap();
        let n = db
            .query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))
            .unwrap_or(0);
        (n, st.app.online.lock().unwrap().len())
    };
    let file = ConfigFile::load();
    let now_ms = st.started.elapsed().as_millis();
    let body = json!({
        "ok": true,
        "status": {
            "listen": st.listen.as_str(),
            "manage_listen": st.manage_listen.as_str(),
            "tls": cfg.tls,
            "uptime_secs": now_ms / 1000,
            "users": users,
            "online": online,
        },
        "effective": {
            "session_hours": cfg.session_ttl.as_secs() / 3600,
            "login_max_fail": cfg.login_max_fail,
            "pangu_login_max_fail": cfg.pangu_login_max_fail,
            "ip_login_max_fail": cfg.ip_login_max_fail,
            "login_lock_minutes": cfg.login_lock.as_secs() / 60,
            "allowed_origins": cfg.allowed_origins,
            "audit_log": cfg.audit_log,
        },
        "file": file,
        "env_locked": {
            "note": "下列项若由环境变量设置，则优先级高于 server.json；TLS 类请改 start.bat 后重启。",
            "addr": std::env::var("A11_ADDR").unwrap_or_default(),
            "manage_port": std::env::var("A11_MANAGE_PORT").unwrap_or_default(),
            "tls": std::env::var("A11_TLS").unwrap_or_default(),
            "session_hours": std::env::var("A11_SESSION_HOURS").unwrap_or_default(),
            "login_max_fail": std::env::var("A11_LOGIN_MAX_FAIL").unwrap_or_default(),
            "ip_login_max_fail": std::env::var("A11_IP_LOGIN_MAX_FAIL").unwrap_or_default(),
        },
    });
    json_ok(body)
}

/// 保存配置到 server.json（下次重启生效）。校验数值范围，防止写坏配置。
async fn save_config(
    State(st): State<ManageState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    let mut file = ConfigFile::load();
    macro_rules! take_usize {
        ($key:literal, $field:ident) => {
            if let Some(v) = body.get($key) {
                if v.is_null() {
                    file.$field = None;
                } else {
                    let n = match v.as_u64() {
                        Some(n) if n > 0 => n as usize,
                        _ => return json_err(StatusCode::BAD_REQUEST, concat!($key, " 须为正整数")),
                    };
                    file.$field = Some(n);
                }
            }
        };
    }
    // 端口 / 监听地址：校验格式且两口不能同端口（改后需重启，管理页也要换地址访问）。
    if let Some(v) = body.get("addr") {
        let s = v.as_str().unwrap_or("").trim().to_string();
        if !valid_addr(&s) {
            return json_err(
                StatusCode::BAD_REQUEST,
                "addr 须为 host:port（端口 1-65535），如 0.0.0.0:42024",
            );
        }
        if addr_port(&s) == addr_port(&st.manage_listen) {
            return json_err(StatusCode::BAD_REQUEST, "业务口端口不能与管理口相同");
        }
        file.addr = Some(s);
    }
    if let Some(v) = body.get("manage_port") {
        if v.is_null() {
            file.manage_port = None;
        } else {
            let p = match v.as_u64() {
                Some(n) if (1..=65535).contains(&n) => n as u16,
                _ => return json_err(StatusCode::BAD_REQUEST, "manage_port 须为 1-65535 的端口"),
            };
            if Some(p) == addr_port(&st.listen) {
                return json_err(StatusCode::BAD_REQUEST, "管理口端口不能与业务口相同");
            }
            file.manage_port = Some(p);
        }
    }
    take_usize!("session_hours", session_hours);
    take_usize!("login_max_fail", login_max_fail);
    take_usize!("pangu_login_max_fail", pangu_login_max_fail);
    take_usize!("ip_login_max_fail", ip_login_max_fail);
    take_usize!("login_lock_minutes", login_lock_minutes);
    if let Some(v) = body.get("allowed_origins") {
        let list: Vec<String> = match v.as_array() {
            Some(a) => a
                .iter()
                .filter_map(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            None if v.is_null() => Vec::new(),
            _ => return json_err(StatusCode::BAD_REQUEST, "allowed_origins 须为字符串数组"),
        };
        file.allowed_origins = Some(list);
    }
    if let Some(v) = body.get("audit_log") {
        let s = v.as_str().unwrap_or("").trim().to_string();
        if s.is_empty() {
            return json_err(StatusCode::BAD_REQUEST, "audit_log 不能为空");
        }
        file.audit_log = Some(s);
    }

    // 同一请求里同时改两口时，也要互相校验（不能只跟当前生效值比）。
    if let (Some(a), Some(m)) = (file.addr.as_deref().and_then(addr_port), file.manage_port) {
        if a == m {
            return json_err(StatusCode::BAD_REQUEST, "业务口端口不能与管理口相同");
        }
    }

    if let Err(e) = file.save() {
        return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    st.app.audit("mgmt_config_save", &mgmt_subject(), "保存 server.json（下次重启生效）");
    json_ok(json!({
        "ok": true,
        "message": "配置已写入 server.json，下次启动服务生效",
    }))
}

/// 优雅关停：先回确认，再通知 main（延迟 200ms 让响应发出，宽限 8s 等在途请求收尾）。
async fn shutdown_now(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    signal_stop(&st, &headers, ShutdownAction::Stop, "mgmt_shutdown", "通过管理口发起优雅关停")
}

/// 优雅重启：与关停同样的收尾流程，但通知 main 在退出后重新拉起自身进程。
/// 新进程继承命令行参数与环境变量，端口短暂释放后重新绑定；管理会话重启即失效需重新登录。
async fn restart_now(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    signal_stop(&st, &headers, ShutdownAction::Restart, "mgmt_restart", "通过管理口发起优雅重启")
}

fn signal_stop(
    st: &ManageState,
    headers: &HeaderMap,
    action: ShutdownAction,
    audit_event: &str,
    audit_detail: &str,
) -> Response {
    if !st.authed(headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    st.app.audit(audit_event, &mgmt_subject(), audit_detail);
    let tx = st.shutdown_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = tx.send(action);
    });
    let message = if action == ShutdownAction::Restart {
        "正在优雅重启：等在途请求与数据库写入收尾后退出，并由新进程重新接管端口。"
    } else {
        "正在优雅关停：停止接收新请求，等在途请求与数据库写入收尾后退出。"
    };
    json_ok(json!({ "ok": true, "message": message }))
}

// ============================================================
// 资源调度中心阅读（回环只读）：用来检查分库/字段/数据的实行情况
//
// 设计约束：
// - 只能读，不能改；所有列显式白名单，password 哈希永不进入任何视图；
// - 表名与列名均为编译期常量，拼 SQL 无注入面；
// - 每次阅读都写审计（谁在何时看了哪张表），与业务口身份证查阅同口径；
// - id 以线上十进制字符串输出，避免浏览器 Number 精度丢失。
// ============================================================

/// 可读表白名单。label 用于页面标签，headers 与 sql 的列一一对应。
struct IdentityTable {
    label: &'static str,
    headers: &'static [&'static str],
    sql: &'static str,
    /// 该列存压缩后的 i64，需解压为 18 位身份证；0 表示未填。
    decode_card_col: Option<usize>,
    /// 这些列是 DateTime 内部 i64 毫秒，显示时换算成 `YYYY-MM-DD HH:MM:SS`。
    time_cols: &'static [usize],
    /// 这些列是领域 id（i64），时间编码在低 48 位，显示时经 datetime_of_id 还原。
    id_time_cols: &'static [usize],
    /// 这些列是领域 id（i64），须转成线上字符串。
    wire_cols: &'static [usize],
    /// 这些列存 ProcessorId 的 i64 位模式，显示时还原成 16 位 hex（兼容旧 TEXT 行）。
    cpu_cols: &'static [usize],
    /// 这些列存 48 位 MAC 的 i64 值，显示时还原成 AA-BB-CC-DD-EE-FF（兼容旧 TEXT 行）。
    mac_cols: &'static [usize],
    /// 这些列存 UUID 的 BLOB(16)，显示时还原成 36 位小写连字符文本（兼容旧 TEXT 行）。
    guid_cols: &'static [usize],
}

/// 阅读页「表内容」可点开的表 = **资源调度中心维护的那条权利链条**（用户 2026-12-07 定调）。
///
/// 资源调度中心的职责只有一件：**把权利链条维护完整**——谁（主体）经什么授权（关系）
/// 拥有哪些资源（客体），以及权利怎么转移（过程）。所以阅读页按链条顺序列出，
/// 不按存储顺序列：
///
/// - 主体：`users` / `departments` / `relations` / `terminals`
///   （+ 指纹附表 `terminal_macs` / `terminal_disks`）；
/// - 授权：`device_users`（机器给谁用）、`terminal_requests`（入台账前的暂存）；
/// - 客体：`resource_types`（类型模板）、`resources`（`owner_id` 是归属唯一真源）；
/// - 过程：`resource_migrations`（六步移交）、`flows`（独立流程库，棒在谁手上）；
/// - 审计：`app_log`（真源在信息中心 a11_info.db，中心库内为运行副本）。
///
/// **不在此清单**：IT 资产台账关系副本（it_terminals / 显示器 / it_assets）已废除，
/// 资产信息只在 `chain` 库的增量链；显示器已不在终端身份确认名单、中心不收录。
/// macs / disks 是认定锚点（非资产副本），列在「主体」分组。会话库 a11_message.db
/// 与独立组表已废除；旧 flow_steps 时间轴随批次3 下线，流程单只在 flow.flows。
const READABLE_TABLE_NAMES: &[&str] = &[
    "users",
    "departments",
    "relations",
    "terminals",
    "terminal_macs",
    "terminal_disks",
    "device_users",
    "terminal_requests",
    "resource_types",
    "resources",
    "resource_migrations",
    "flows",
    "flow_targets",
    "flow_returns",
    "app_log",
];

/// 阅读页 chip 的分组：把「主体 → 授权 → 客体 → 过程 → 审计」显式标出来，
/// 让人一眼看出每张表在权利链条上的位置，而不是一堆平铺的表名。
fn table_group(name: &str) -> &'static str {
    match name {
        "users" | "departments" | "relations" | "terminals" | "terminal_macs"
        | "terminal_disks" => "主体",
        "device_users" | "terminal_requests" => "授权",
        "resource_types" | "resources" => "客体",
        "resource_migrations" | "flows" | "flow_targets" | "flow_returns" => "过程",
        _ => "审计",
    }
}

fn identity_table_spec(name: &str) -> Option<IdentityTable> {
    Some(match name {
        "users" => IdentityTable {
            label: "用户（工号 / 姓名 / 手机 / 邮箱 / 主部门，不含密码哈希）",
            headers: &["工号", "姓名", "手机", "邮箱", "主部门号"],
            sql: "SELECT id, name, phone, COALESCE(email,''), primary_dept FROM users ORDER BY name",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0, 4],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        "departments" => IdentityTable {
            label: "部门（parent_id 主父；kind 0=组织/1=会话）",
            headers: &["部门号", "名称", "主父部门号", "类型"],
            sql: "SELECT id, name, parent_id, kind FROM departments ORDER BY name",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0, 2],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        "relations" => IdentityTable {
            label: "组织关系（仅非主关系：兼任 / 兼父；rel_kind 1=兼父 2=兼任）",
            headers: &["发起 id", "目标部门号", "关系类型"],
            sql: "SELECT from_id, to_id, rel_kind FROM v_relations ORDER BY to_id, from_id",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0, 1],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        "terminals" => IdentityTable {
            label: "终端台账（中心副本：10 列 = 认定锚点 + 归属 + 状态；部门走 department_members 反查；显示器不收录；资产明细随 0 包进 chain.deltas，不落关系表）",
            headers: &[
                "id", "machine_guid", "system_uuid", "cpu", "owner",
                "owner_suffix", "state", "edit_mask", "last_hello", "audit",
            ],
            sql: "SELECT id, machine_guid, system_uuid, cpu, owner, \
                  owner_suffix, state, edit_mask, last_hello, audit \
                  FROM terminals ORDER BY id",
            decode_card_col: None,
            time_cols: &[8],
            id_time_cols: &[],
            wire_cols: &[0, 4],
            cpu_cols: &[3],
            mac_cols: &[],
            guid_cols: &[1, 2],
        },
        "terminal_macs" => IdentityTable {
            label: "终端 MAC（多对 1；0=有线 1=无线；先有线后无线、按 MAC 值升序配 id）",
            headers: &["id", "terminal_id", "mac", "net_type"],
            sql: "SELECT id, terminal_id, mac, net_type FROM terminal_macs ORDER BY id",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[0],
            wire_cols: &[1],
            cpu_cols: &[],
            mac_cols: &[2],
            guid_cols: &[],
        },
        "terminal_disks" => IdentityTable {
            label: "终端硬盘（多对 1；0=机械 1=固态；按 id 排序）",
            headers: &["id", "terminal_id", "serial", "capacity", "disk_type"],
            sql: "SELECT id, terminal_id, serial, capacity, disk_type FROM terminal_disks ORDER BY id",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[0],
            wire_cols: &[1],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // ── 授权（关系）──────────────────────────────────────────────────────
        // 设备使用授权：机器给谁用。写权唯一属设备拥有人，故本表只表达「可读」。
        "device_users" => IdentityTable {
            label: "设备使用授权：本机开放给谁登录（只读；写权唯一属设备拥有人，不随授权转移）",
            headers: &["终端 id", "被授权人", "授权人", "授权时间", "状态"],
            sql: "SELECT terminal_id, user_id, granted_by, granted_at, \
                  CASE state WHEN 0 THEN '有效' WHEN 2 THEN '撤销' ELSE CAST(state AS TEXT) END \
                  FROM device_users ORDER BY terminal_id, user_id",
            decode_card_col: None,
            time_cols: &[3],
            id_time_cols: &[],
            wire_cols: &[0, 1, 2],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 待确认设备：权利链条的起点——机器已采集、尚未入台账（IT 不确认，设备不入库）。
        "terminal_requests" => IdentityTable {
            label: "待确认设备：采集已上报、IT 尚未确认入库（确认时才搬进 terminals 并定归属）",
            headers: &[
                "预分配 id", "machine_guid", "提交人", "归属 owner", "状态", "首次上报",
                "最近出现", "确认人", "确认时间",
            ],
            sql: "SELECT id, machine_guid, submitter, owner_id, \
                  CASE state WHEN 0 THEN '待确认' WHEN 1 THEN '已入库' WHEN 2 THEN '已否决' \
                             ELSE CAST(state AS TEXT) END, \
                  created_at, last_seen, decided_by, decided_at \
                  FROM terminal_requests ORDER BY created_at DESC",
            decode_card_col: None,
            time_cols: &[5, 6, 8],
            id_time_cols: &[],
            wire_cols: &[0, 2, 3, 7],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[1],
        },
        // ── 客体（资源本体）──────────────────────────────────────────────────
        "resource_types" => IdentityTable {
            label: "资源/流程类型（模板；storage_mode 决定增量还是全量传输，流程一律全量）",
            headers: &["类型 id", "代号", "名称", "存储方式"],
            sql: "SELECT id, code, name, \
                  CASE storage_mode WHEN 1 THEN '增量（过程物）' WHEN 2 THEN '全量（结果物）' \
                                    ELSE CAST(storage_mode AS TEXT) END \
                  FROM resource_types ORDER BY id",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 资源本体：owner_id 是归属唯一真源，terminal_id 是当前修改终端（0=取 owner 名下首个）。
        // 增量只是搬运工、没有权限概念，所以归属只能看这张表。
        "resources" => IdentityTable {
            label: "资源本体：owner_id 是归属唯一真源（增量只是搬运工、无权限概念）；terminal_id 是当前修改终端",
            headers: &[
                "资源 id", "名称", "类型", "拥有者 id", "拥有者", "拥有者种类", "修改终端",
                "上级", "ref", "状态", "创建时间",
            ],
            sql: "SELECT r.id, r.name, COALESCE(t.name, ''), r.owner_id, COALESCE(u.name, ''), \
                  CASE (r.owner_id >> 48) & 0x3FFF \
                    WHEN 0 THEN '用户' WHEN 16 THEN '服务器' WHEN 18 THEN '群' \
                    WHEN 2 THEN '资源' ELSE '其它' END, \
                  r.terminal_id, r.parent_id, r.ref_id, \
                  CASE r.state WHEN 1 THEN '活跃' WHEN 2 THEN '办结' WHEN 3 THEN '归档' \
                               ELSE CAST(r.state AS TEXT) END, \
                  r.created_at \
                  FROM resources r \
                  LEFT JOIN resource_types t ON t.id = r.kind_id \
                  LEFT JOIN users u ON u.id = r.owner_id \
                  ORDER BY r.id",
            decode_card_col: None,
            time_cols: &[10],
            id_time_cols: &[],
            wire_cols: &[0, 3, 6, 7, 8],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // ── 过程（权利怎么转移）──────────────────────────────────────────────
        // 移交单：六步协议的状态机。id 与流程单 id 同值，当前处理方由 flows.to_id 承载
        // （老终端 → 服务器 → 新终端），本表只记阶段与负载。
        "resource_migrations" => IdentityTable {
            label: "资源移交单：六步协议状态机（提出→受理冻结→排空→封存→快照→收全确认→提交改归属）",
            headers: &[
                "移交单 id", "资源", "原拥有者", "新拥有者", "原终端", "新终端", "阶段",
                "最后一包", "快照包", "提出", "受理", "封存", "提交", "封存保留至", "复活次数", "备注",
            ],
            sql: "SELECT id, resource_id, from_owner, to_owner, from_terminal, to_terminal, \
                  CASE stage WHEN 0 THEN '待接收' WHEN 1 THEN '冻结' WHEN 2 THEN '排空' \
                             WHEN 3 THEN '封存' WHEN 4 THEN '快照' WHEN 5 THEN '确认' \
                             WHEN 6 THEN '提交完成' WHEN 7 THEN '被拒收' WHEN 8 THEN '超时未受理' \
                             WHEN 9 THEN '取消' WHEN 10 THEN '复活' ELSE CAST(stage AS TEXT) END, \
                  last_delta_end, snapshot_end, proposed_at, accepted_at, sealed_at, committed_at, \
                  sealed_until, revive_count, note \
                  FROM resource_migrations ORDER BY id DESC",
            decode_card_col: None,
            time_cols: &[9, 10, 11, 12, 13],
            id_time_cols: &[],
            wire_cols: &[0, 1, 2, 3, 4, 5],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 流程单：独立流程库 flow.flows 5 列（owner_id+id 完整 id，logic=any/all，payload 不透明）。
        "flows" => IdentityTable {
            label: "流程单（独立流程库）：完整 id = owner_id + id；logic = any（回1就过）/ all（都过才过）；本层名单在 flow_targets；payload 服务器不解析",
            headers: &["流程 id", "类型", "拥有人 owner_id", "logic", "本层目标 to_id 集合", "payload 字节"],
            sql: "SELECT f.id, COALESCE(t.code, ''), f.owner_id, f.logic, \
                         COALESCE((SELECT group_concat(ft.to_id, ',') FROM flow.flow_targets ft \
                                   WHERE ft.owner_id=f.owner_id AND ft.id=f.id), ''), \
                         length(f.payload) \
                  FROM flow.flows f LEFT JOIN main.resource_types t ON t.id = f.type_id \
                  ORDER BY f.id DESC",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0, 2],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 本层名单集合：一个目标一行（1 对 1 / 1 对多同表），过一个少一个。
        "flow_targets" => IdentityTable {
            label: "流程本层目标（flow_targets）：owner_id+id 定单，一行一个目标；过一个少一个，集合空本层完",
            headers: &["拥有人 owner_id", "流程 id", "目标 to_id"],
            sql: "SELECT owner_id, id, to_id FROM flow.flow_targets ORDER BY owner_id, id, to_id",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[],
            wire_cols: &[0, 1, 2],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 回程表（返发起人的消息）：参考 Delta 全量包，每次变化覆盖最新一份。
        "flow_returns" => IdentityTable {
            label: "流程回程（flow_returns）：返发起人的消息独立成表，参考 Delta 全量包（id=0 全量包、next_id=变化时刻）；同一流程只留最新快照，流程闭环后留待发起人拉取",
            headers: &["链序 seq", "发起人 owner_id", "流程 id", "Delta 起点 id", "Delta 终点 next_id", "快照字节", "生成时间"],
            sql: "SELECT seq, owner_id, flow_id, id, next_id, length(payload), created_at \
                  FROM flow.flow_returns ORDER BY seq DESC",
            decode_card_col: None,
            time_cols: &[6],
            id_time_cols: &[],
            wire_cols: &[1, 2],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        // 运行日志真源在信息中心 a11_info.db 的 app_log，中心 main.app_log 为运行副本：id 自带时间（低 48 位）与类型（高 14 位 kind），无 ts 列。
        // 时间已编码进 id 低 48 位、类型在高 14 位（kind）：一列 id 直接还原成可读时间，
        // 不再单列展示裸 id + 还原时间（那就成了重复的两列）。类型列由高位 kind 现算。
        "app_log" => IdentityTable {
            label: "运行日志（启动诊断 + 业务审计，结构化；真源在信息中心，中心库内为副本）",
            headers: &["时间", "类型", "级别", "来源", "事件", "主体", "详情"],
            // 第 0 列 id 按低 48 位还原成时间（id_time_cols）；第 1 列按高位 kind 现算类型名。
            // 排序直接用 id（高位类型固定时，id 大小即时间先后）。
            sql: "SELECT id, \
                  CASE (id >> 48) & 0x3FFF \
                    WHEN 0x0005 THEN '通用(旧)' \
                    WHEN 0x0006 THEN '启动诊断' \
                    WHEN 0x0007 THEN '业务审计' \
                    ELSE '未知' END, \
                  level, source, event, subject, detail \
                  FROM main.app_log ORDER BY id DESC",
            decode_card_col: None,
            time_cols: &[],
            id_time_cols: &[0],
            wire_cols: &[],
            cpu_cols: &[],
            mac_cols: &[],
            guid_cols: &[],
        },
        _ => return None,
    })
}

/// 期望结构：A11服务开库时校验的就是这些表/列，页面把校验结果直接展示出来。
const EXPECTED_IDENTITY_SCHEMA: &[(&str, &[&str])] = &[
    ("users", &["id", "password", "name", "phone", "email", "primary_dept"]),
    ("departments", &["id", "name", "parent_id", "kind"]),
    ("relations", &["from_id", "to_id"]),
    (
        "terminals",
        &[
            "id", "machine_guid", "system_uuid", "cpu", "owner",
            "owner_suffix", "state", "edit_mask", "last_hello", "audit",
        ],
    ),
    ("terminal_macs", &["id", "terminal_id", "mac", "net_type"]),
    (
        "terminal_disks",
        &["id", "terminal_id", "serial", "capacity", "disk_type"],
    ),
    // 授权（关系）：机器给谁用 + 入台账前的暂存
    (
        "device_users",
        &["terminal_id", "user_id", "granted_by", "granted_at", "state"],
    ),
    (
        "terminal_requests",
        &["id", "machine_guid", "submitter", "owner_id", "state", "decided_by"],
    ),
    // 客体（资源本体）：owner_id 是归属唯一真源
    ("resource_types", &["id", "code", "name", "storage_mode"]),
    (
        "resources",
        &["id", "name", "kind_id", "parent_id", "ref_id", "owner_id", "terminal_id", "state"],
    ),
    // 过程（权利怎么转移）
    (
        "resource_migrations",
        &["id", "resource_id", "from_owner", "to_owner", "stage", "sealed_until"],
    ),
    // 流程单：独立流程库 flow.flows（5 列）+ 本层目标 flow_targets，校验时按表名选 flow 库。
    (
        "flows",
        &["owner_id", "id", "type_id", "logic", "payload"],
    ),
    (
        "flow_targets",
        &["owner_id", "id", "to_id"],
    ),
    // 回程表（返发起人的消息，参考 Delta 全量包）：与流程单同库 flow。
    (
        "flow_returns",
        &["seq", "owner_id", "flow_id", "id", "next_id", "payload", "created_at"],
    ),
];

/// 已废弃列：A11服务开库时会拒绝它们，页面也标红便于核对。
const LEGACY_USER_COLS: &[&str] = &[
    "username", "role", "created_at", "must_change_pwd", "id_card_i64", "password_hash", "dept",
];

/// 总览：实际路径 + 结构核对 + 行数 + 创世种子 + 审计日志状态。
async fn identity_overview(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    let data = match identity_overview_data(&st) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    st.app.audit("mgmt_identity_read", &mgmt_subject(), "资源调度中心阅读：总览与结构核对");
    json_ok(json!({ "ok": true, "data": data }))
}

fn identity_overview_data(st: &ManageState) -> Result<Value> {
    use rusqlite::params;

    let db_path = a11::db::identity_db_path();
    let msg_path = a11::db::message_db_path(&db_path).to_string_lossy().into_owned();
    let info_path = a11::db::info_db_path(&db_path).to_string_lossy().into_owned();
    let chain_path = a11::db::chain_db_path(&db_path).to_string_lossy().into_owned();
    let flow_path = a11::db::flow_db_path(&db_path).to_string_lossy().into_owned();
    let db = st.app.db.lock().unwrap();

    let table_names = |schema: &str| -> Result<Vec<String>> {
        let sql = format!("SELECT name FROM {schema}.sqlite_master WHERE type='table' ORDER BY name");
        let mut stmt = db.prepare(&sql)?;
        Ok(stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    };
    let main_tables = table_names("main")?;
    // 群=部门、好友=员工：组织表就是 departments/relations，无独立 principal 表。
    let principal_tables: Vec<String> = ["departments", "relations"]
        .iter()
        .filter(|t| main_tables.contains(&t.to_string()))
        .map(|t| t.to_string())
        .collect();
    // IT 资产关系副本（it_terminals / it_assets / monitors）已全部废除：服务器 IT
    // 资源副本就是 chain.deltas 增量链（resource_id=IT 锚点）。中心 main 只保留两张认定锚点表（macs / disks），
    // 它们是设备重装/克隆识别的实时数据源，不是资产副本。
    let it_ledger_tables: Vec<String> = ["terminal_macs", "terminal_disks"]
        .iter()
        .filter(|t| main_tables.contains(&t.to_string()))
        .map(|t| t.to_string())
        .collect();
    let info_tables = table_names("info")?;
    let chain_tables = table_names("chain")?;
    let flow_tables = table_names("flow")?;

    let mut schema_view = Vec::new();
    for (table, expected) in EXPECTED_IDENTITY_SCHEMA {
        // 流程单在独立流程库 flow.flows（批次3），其余表在中心库 main。
        let schema = if matches!(*table, "flows" | "flow_targets" | "flow_returns") { "flow" } else { "main" };
        let actual: Vec<String> = {
            let mut stmt = db.prepare(&format!("PRAGMA {schema}.table_info({table})"))?;
            stmt.query_map([], |r| r.get::<_, String>(1))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        // 废弃列清单只针对 users：id_card_i64 是旧版 users 的残留列，
        // 当前结构已无 id_cards 表，不再单独核对。
        let legacy: Vec<String> = if *table == "users" {
            actual
                .iter()
                .filter(|c| LEGACY_USER_COLS.contains(&c.as_str()))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let missing: Vec<String> = expected
            .iter()
            .filter(|c| !actual.iter().any(|a| a.as_str() == **c))
            .map(|s| s.to_string())
            .collect();
        let rows: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {schema}.{table}"), [], |r| r.get(0))
            .unwrap_or(0);
        let present = if matches!(*table, "flows" | "flow_targets" | "flow_returns") {
            flow_tables.iter().any(|t| t == *table)
        } else {
            main_tables.iter().any(|t| t == *table)
        };
        let ok = present && missing.is_empty() && legacy.is_empty();
        schema_view.push(json!({
            "table": table,
            "expected": expected,
            "actual": actual,
            "missing": missing,
            "legacy": legacy,
            "rows": rows,
            "ok": ok,
        }));
    }

    let pangu_seed: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM users WHERE id=?1",
            params![a11::db::PANGU_ID],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let audit_path = st.app.config.audit_log.clone();
    let audit_bytes = std::fs::metadata(&audit_path).map(|m| m.len()).unwrap_or(0);
    let tables: Vec<Value> = READABLE_TABLE_NAMES
        .iter()
        .map(|name| {
            let spec = identity_table_spec(name).unwrap();
            json!({ "name": name, "label": spec.label, "group": table_group(name) })
        })
        .collect();

    Ok(json!({
        "identity": {
            "db": db_path,
        "message_db": msg_path,  // 已废除，仅保留字段兼容前端
        "info_db": info_path,
            "chain_db": chain_path,
            "flow_db": flow_path,
            "db_exists": std::path::Path::new(&db_path).exists(),
            "message_exists": std::path::Path::new(&msg_path).exists(),
            "info_exists": std::path::Path::new(&info_path).exists(),
            "chain_exists": std::path::Path::new(&chain_path).exists(),
            "flow_exists": std::path::Path::new(&flow_path).exists(),
            "audit_log": audit_path,
            "audit_bytes": audit_bytes,
            "pangu_seed": pangu_seed >= 1,
        },
        "schema": schema_view,
        "main_tables": main_tables,
        "principal_tables": principal_tables,
        "resource_tables": it_ledger_tables,
        "info_tables": info_tables,
        "chain_tables": chain_tables,
        "flow_tables": flow_tables,
        "tables": tables,
    }))
}

#[derive(Deserialize)]
struct TableQuery {
    name: String,
}

/// 单表只读：表名必须在白名单内，列全部显式列出（绝无 password）。
async fn identity_table(
    State(st): State<ManageState>,
    headers: HeaderMap,
    Query(q): Query<TableQuery>,
) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    let Some(spec) = identity_table_spec(&q.name) else {
        return json_err(StatusCode::BAD_REQUEST, "未知表名（仅可阅读资源调度中心白名单表）");
    };
    let (headers, rows) = {
        let db = st.app.db.lock().unwrap();
        match read_identity_table(&db, &spec) {
            Ok(v) => v,
            Err(e) => return json_err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        }
    };
    st.app.audit(
        "mgmt_identity_read",
        &mgmt_subject(),
        &format!("资源调度中心阅读：表 {}（{} 行）", q.name, rows.len()),
    );
    json_ok(json!({
        "ok": true,
        "name": q.name,
        "label": spec.label,
        "headers": headers,
        "rows": rows,
    }))
}

fn db_cell(v: rusqlite::types::ValueRef<'_>) -> Value {
    match v {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(i) => json!(i),
        rusqlite::types::ValueRef::Real(f) => json!(f),
        rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
        rusqlite::types::ValueRef::Blob(_) => json!("<blob>"),
    }
}

fn read_identity_table(db: &Connection, spec: &IdentityTable) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
    let mut stmt = db.prepare(spec.sql)?;
    let headers: Vec<String> = spec.headers.iter().map(|s| s.to_string()).collect();
    let ncols = spec.headers.len();
    let mut mapped = stmt.query_map([], |row| {
        (0..ncols)
            .map(|i| {
                if spec.guid_cols.contains(&i) {
                    // UUID 以 BLOB(16) 存储，显示时还原成小写连字符文本（旧 TEXT 行兼容）。
                    let raw: rusqlite::types::Value = row.get(i)?;
                    Ok(json!(a11::util::guid_hex_from_value(&raw)))
                } else {
                    Ok(db_cell(row.get_ref(i)?))
                }
            })
            .collect::<std::result::Result<Vec<Value>, rusqlite::Error>>()
    })?;
    let mut rows = Vec::new();
    while let Some(row) = mapped.next().transpose()? {
        let mut cells = row;
        // 时间列存的是内部 i64，页面只展示换算后的可读时间（旧 TEXT 行兼容）。
        for &i in spec.time_cols {
            if let Some(v) = cells.get_mut(i) {
                *v = json!(match v {
                    Value::Number(n) => n.as_i64().map(datetime_text).unwrap_or_default(),
                    Value::String(s) => datetime_text(datetime_i64_from_text(s)),
                    _ => String::new(),
                });
            }
        }
        // 时间编码在领域 id 的低 48 位：从 id 还原可读时间（app_log 用）。
        for &i in spec.id_time_cols {
            if let Some(v) = cells.get_mut(i) {
                *v = json!(match v {
                    Value::Number(n) => n.as_i64().map(datetime_of_id).unwrap_or_default(),
                    _ => String::new(),
                });
            }
        }
        // 领域 id 一律转字符串，避免 JS Number 精度丢失。
        for &i in spec.wire_cols {
            if let Some(v) = cells.get_mut(i) {
                if let Some(n) = v.as_i64() {
                    *v = json!(to_wire(n));
                }
            }
        }
        // 终端形态存 SMBIOS ChassisTypes 数字，阅读页展示中文设备名。
        if spec.headers.get(6).map(|s| s.as_ref()) == Some("terminal_kind") {
            if let Some(v) = cells.get_mut(6) {
                if let Some(n) = v.as_i64() {
                    *v = json!(a11::terminal::terminal_kind_text(n));
                }
            }
        }
        // CPU 指纹按 I64 统一线上口径下发 base64 不透明串，网页统一格式显示（旧 TEXT 兼容）。
        for &i in spec.cpu_cols {
            if let Some(v) = cells.get_mut(i) {
                *v = json!(match v {
                    Value::Number(n) => n
                        .as_i64()
                        .map(|x| a11::I64::from_i64(x).to_wire())
                        .unwrap_or_default(),
                    Value::String(s) => a11::I64::from_wire(s)
                        .map(|x| x.to_wire())
                        .unwrap_or_else(|| s.clone()),
                    _ => String::new(),
                });
            }
        }
        // MAC 以 48 位 i64 压缩存储，显示时还原成 AA-BB-CC-DD-EE-FF（旧 TEXT 行原样保留）。
        for &i in spec.mac_cols {
            if let Some(v) = cells.get_mut(i) {
                *v = json!(match v {
                    Value::Number(n) => n.as_i64().map(a11::util::mac_i64_to_text).unwrap_or_default(),
                    Value::String(s) => s.clone(),
                    _ => String::new(),
                });
            }
        }
        if let Some(i) = spec.decode_card_col {
            if let Some(v) = cells.get_mut(i) {
                if let Some(n) = v.as_i64() {
                    *v = json!(if n == 0 {
                        String::new()
                    } else {
                        a11::model::IdCard::from_i64(n).to_string()
                    });
                }
            }
        }
        rows.push(cells);
    }
    Ok((headers, rows))
}

#[derive(Deserialize)]
struct AuditQuery {
    #[serde(default = "default_audit_lines")]
    lines: usize,
}

fn default_audit_lines() -> usize {
    100
}

/// 审计日志尾部：验证「阅读资源调度中心会留痕」这一实行情况本身。
async fn identity_audit(
    State(st): State<ManageState>,
    headers: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    let n = q.lines.clamp(1, 500);
    st.app.audit(
        "mgmt_identity_read",
        &mgmt_subject(),
        &format!("资源调度中心阅读：审计日志尾部（{n} 行）"),
    );
    let path = st.app.config.audit_log.clone();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    let tail: Vec<&str> = all[all.len().saturating_sub(n)..].to_vec();
    json_ok(json!({
        "ok": true,
        "path": path,
        "total": all.len(),
        "lines": tail,
    }))
}

// ============================================================
// 小工具
// ============================================================

fn mgmt_cookie(headers: &HeaderMap) -> Option<String> {
    let prefix = format!("{MGMT_COOKIE}=");
    for value in headers.get_all(COOKIE) {
        if let Ok(s) = value.to_str() {
            for pair in s.split(';') {
                if let Some(v) = pair.trim().strip_prefix(&prefix) {
                    if !v.is_empty() {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn json_ok(v: Value) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

fn json_err(code: StatusCode, msg: &str) -> Response {
    (code, Json(json!({"ok": false, "error": msg}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 守护：管理口审计主体必须随 PANGU_ID 走，任何调用点都不得写死工号。
    ///
    /// 2026-12-18 事故：`8e6a5f0` 把 PANGU 从 0 改成 11 时漏改审计参数，
    /// 管理口 8 处 subject 仍是 `"0"`，按工号 11 检索不到管理口操作。
    /// needle 用拼接构造，避免测试源码自身被计数。
    #[test]
    fn mgmt_audit_subject_always_uses_pangu_id() {
        let src = include_str!("manage.rs");
        let call = ["st", ".app", ".audit("].concat();
        let subject = ["&mgmt_subject", "()"].concat();
        let calls = src.matches(&call).count();
        let pangu = src.matches(&subject).count();
        // 唯一例外：非 PANGU 工号尝试登录，身份未知记 "?"。
        assert_eq!(
            calls,
            pangu + 1,
            "管理口审计 subject 必须统一取 mgmt_subject()，仅非 PANGU 尝试可用 \"?\""
        );
        assert_eq!(mgmt_subject(), a11::db::PANGU_ID.to_string());
    }

    /// 守护：可读表的 SQL 必须能在**盘古按现行口径建出的库**上跑通。
    ///
    /// 2026-12-07 的事故：三库拆分把 `main.terminals` 瘦到 10 列、`monitors` 外迁 res，
    /// 阅读页却仍按 25 列拼 SQL，点「终端表」直接报 `no such column`、表头都出不来。
    /// 这条测试把「schema 常量」和「阅读页 SQL」钉在一起，改结构必须同步改阅读页。
    #[test]
    fn every_readable_spec_runs_on_pangu_schema() {
        use a11::model::SystemTimeId;

        let dir = std::env::temp_dir().join(format!("a11_mgmt_spec_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("a11_center.db");
        let mut ids = SystemTimeId::new(0);
        let conn = a11::db::create_db_at_slim(db_path.to_str().unwrap(), &mut ids).unwrap();

        for name in READABLE_TABLE_NAMES {
            let spec = identity_table_spec(name).unwrap();
            let (headers, _rows) = read_identity_table(&conn, &spec)
                .unwrap_or_else(|e| panic!("可读表 {name} 的 SQL 跑不通：{e}"));
            assert_eq!(headers.len(), spec.headers.len(), "{name} 表头与 SQL 列数不符");
        }
        // 结构核对清单也必须与实库一致（否则总览会一直标红）。
        for (table, expected) in EXPECTED_IDENTITY_SCHEMA {
            let schema = if matches!(*table, "flows" | "flow_targets" | "flow_returns") { "flow" } else { "main" };
            let actual: Vec<String> = conn
                .prepare(&format!("PRAGMA {schema}.table_info({table})"))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            for col in *expected {
                assert!(actual.iter().any(|a| a == col), "{table} 缺列 {col}");
            }
        }

        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pangu_id_recognized() {
        let pangu = a11::db::PANGU_ID as u64;
        assert_eq!(a11::db::parse_login_number("11"), Some(pangu));
        assert_eq!(a11::db::parse_login_number("0011"), Some(pangu));
        assert_ne!(a11::db::parse_login_number("8501"), Some(pangu));
    }

    #[test]
    fn identity_whitelist_never_reads_password() {
        for name in READABLE_TABLE_NAMES {
            let spec = identity_table_spec(name).unwrap();
            assert!(!spec.sql.contains("password"), "{name} 不得读取 password");
            assert!(!spec.headers.is_empty(), "{name} 缺少表头");
        }
        // 白名单外一律拒绝（含系统表与变体拼写）。
        for bad in ["sqlite_master", "users_password", "", "id_cards", "id_cards;DROP TABLE users"] {
            assert!(identity_table_spec(bad).is_none(), "{bad} 不应可读");
        }
        // 身份证已归人事库，可读表不再需要解压身份证列。
        for name in READABLE_TABLE_NAMES {
            let spec = identity_table_spec(name).unwrap();
            assert!(spec.decode_card_col.is_none(), "{name} 不应读取身份证");
        }
    }

    #[test]
    fn expected_schema_covers_all_readable_tables() {
        for (name, _) in EXPECTED_IDENTITY_SCHEMA {
            assert!(
                READABLE_TABLE_NAMES.contains(name),
                "身份表 {name} 必须可阅读"
            );
        }
        // app_log 是运行日志（真源在信息中心），可读但不属于中心结构核对清单，属预期例外。
        assert_eq!(
            READABLE_TABLE_NAMES.len(),
            EXPECTED_IDENTITY_SCHEMA.len() + 1
        );
    }

    #[test]
    fn terminals_guid_blobs_decode_to_text_in_display() {
        use rusqlite::params;
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE terminals (\
             id INTEGER PRIMARY KEY, machine_guid BLOB, system_uuid BLOB, \
             cpu INTEGER, owner INTEGER, owner_suffix TEXT, \
             state INTEGER, edit_mask INTEGER, last_hello INTEGER, audit TEXT)",
        )
        .unwrap();
        let guid = "0ea3ea04-b02a-4155-a749-0e34802eca66";
        let uuid = "abcdef01-2222-3333-4444-555566667777";
        let owner_id = 850123456789i64;
        db.execute(
            "INSERT INTO terminals (id, machine_guid, system_uuid, owner) \
             VALUES (1, ?1, ?2, ?3)",
            params![
                a11::util::guid_text_to_blob(guid),
                a11::util::guid_text_to_blob(uuid),
                owner_id
            ],
        )
        .unwrap();
        let spec = identity_table_spec("terminals").unwrap();
        let (_, rows) = read_identity_table(&db, &spec).unwrap();
        assert_eq!(rows.len(), 1);
        // 第 1/2 列应还原成小写连字符文本，而不是 "<blob>"。
        assert_eq!(rows[0][1], json!(guid));
        assert_eq!(rows[0][2], json!(uuid));
        // 设备 SN 已取消，不应出现在管理口表头。
        assert!(!spec.headers.iter().any(|h| *h == "terminal_sn"));
        // 责任人存 i64 领域 id，页面按线上十进制串展示，避免 JS 精度丢失；部门已删列。
        assert_eq!(rows[0][4], json!(to_wire(owner_id)));
        assert!(!spec.headers.iter().any(|h| *h == "department"));
    }
}
