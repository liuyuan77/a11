//! 回环管理口：运行状态、配置查看/落盘、优雅关停。
//!
//! # 为什么单独开一个端口
//!
//! 业务口（默认 42024，端口可配）对局域网开放，任何操作都带业务会话；
//! 管理动作（尤其关停与改配置）不能混在里面。管理口只绑 `127.0.0.1`
//! （默认 42025，端口可配），局域网设备连不上，且必须用 **PANGU 工号 0 + 密码**
//! 登录，与管理会话完全隔离。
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

use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rand::rngs::OsRng;
use rand::RngCore;
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::config::{addr_port, valid_addr, ConfigFile, SecurityConfig};
use crate::db::find_login;
use crate::state::AppState;
use crate::util::verify_password;

/// 管理会话 cookie（与业务 `a11_sid` 完全隔离；本机回环，不加 Secure）。
const MGMT_COOKIE: &str = "a11_mgmt";

#[derive(Clone)]
pub(crate) struct ManageState {
    pub(crate) app: AppState,
    /// 已签发的管理会话 token（单管理员：PANGU）；重启即失效，须重新登录。
    tokens: Arc<Mutex<HashSet<String>>>,
    /// 关停信号：管理 handler 发 true，main 收后优雅关停。
    shutdown_tx: watch::Sender<bool>,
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
        shutdown_tx: watch::Sender<bool>,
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

/// 组装管理口路由：管理页 + 登录 + 状态 + 配置 + 关停 + 工具下载。
pub(crate) fn build_router(state: ManageState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/login", post(login))
        .route("/api/logout", post(logout))
        .route("/api/status", get(status))
        .route("/api/config", post(save_config))
        .route("/api/shutdown", post(shutdown_now))
        .with_state(state)
        .layer(axum::middleware::from_fn(security_mw))
}

async fn security_mw(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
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

async fn index() -> Html<&'static str> {
    Html(include_str!("manage.html"))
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
    // 只认工号 0：把 "0" / "0000" 这类输入统一按 parse_login_number 后的 0 处理
    let is_pangu = matches!(a11::db::parse_login_number(id), Some(0));
    if !is_pangu {
        st.app.audit("mgmt_login_fail", "?", "非 PANGU 工号尝试登录管理口");
        return json_err(StatusCode::FORBIDDEN, "管理口仅 PANGU（工号 0）可登录");
    }
    let verified = {
        let db = st.app.db.lock().unwrap();
        match find_login(&db, id) {
            Ok((_, hash, ..)) => verify_password(password, &hash),
            Err(_) => false,
        }
    };
    if !verified {
        st.app.audit("mgmt_login_fail", "0", "PANGU 管理口密码错误");
        return json_err(StatusCode::UNAUTHORIZED, "密码错误");
    }
    let token = ManageState::new_token();
    st.tokens.lock().unwrap().insert(token.clone());
    st.app.audit("mgmt_login_ok", "0", "管理口登录成功");
    let mut res = json_ok(json!({"ok": true})).into_response();
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{MGMT_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict"
    )) {
        res.headers_mut().insert(SET_COOKIE, v);
    }
    res
}

async fn logout(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    if let Some(token) = mgmt_cookie(&headers) {
        st.tokens.lock().unwrap().remove(&token);
        st.app.audit("mgmt_logout", "0", "管理口退出");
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
    st.app.audit("mgmt_config_save", "0", "保存 server.json（下次重启生效）");
    json_ok(json!({
        "ok": true,
        "message": "配置已写入 server.json，下次启动服务生效",
    }))
}

/// 优雅关停：先回确认，再通知 main（延迟 200ms 让响应发出，宽限 5s 等在途请求收尾）。
async fn shutdown_now(State(st): State<ManageState>, headers: HeaderMap) -> Response {
    if !st.authed(&headers) {
        return json_err(StatusCode::UNAUTHORIZED, "未登录管理口");
    }
    st.app.audit("mgmt_shutdown", "0", "通过管理口发起优雅关停");
    let tx = st.shutdown_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = tx.send(true);
    });
    json_ok(json!({
        "ok": true,
        "message": "正在优雅关停：停止接收新请求，等在途请求与数据库写入收尾后退出。",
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

    #[test]
    fn pangu_id_recognized() {
        assert!(matches!(a11::db::parse_login_number("0"), Some(0)));
        assert!(matches!(a11::db::parse_login_number("0000"), Some(0)));
        assert!(!matches!(a11::db::parse_login_number("8501"), Some(0)));
    }
}
