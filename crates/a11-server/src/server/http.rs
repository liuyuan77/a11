//! HTTP 层（axum 实现）：静态文件 + `/api/cmd` + `/api/events`。
//!
//! 业务逻辑仍在 `api*` 模块；本文件只做路由、CORS、安全响应头与会话 Cookie。
//! 与手写版语义对齐：
//! - Cookie `a11_sid`：HttpOnly + SameSite=Lax（HTTPS 下追加 Secure），首次访问签发；
//! - CORS：同源放行、白名单回显、其余拒绝；预检回 204；
//! - 安全头：nosniff / DENY / no-referrer / CSP，HTTPS 下加 HSTS；
//! - 请求体上限 32MB。
//!
//! 相比手写版的差异：连接默认 keep-alive（不再每请求一关），
//! 其余对前端不可见。

use std::net::SocketAddr;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, COOKIE, SET_COOKIE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::extract::Request as HttpRequest;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use tower_http::services::ServeDir;

use a11::model::ClientMsg;

use crate::api;
use crate::state::AppState;

pub(crate) const COOKIE_NAME: &str = "a11_sid";
/// 请求体上限（聊天消息等 JSON 负载足够）
const MAX_BODY: usize = 32 * 1024 * 1024;
const FRONTEND_DIR: &str = "frontend";

/// 组装路由：API（带 CORS 中间件）+ 静态文件 + 安全响应头中间件。
pub(crate) fn build_router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/cmd", post(api_cmd))
        .route("/api/events", get(api_events))
        .layer(middleware::from_fn_with_state(state.clone(), cors_mw));
    Router::new()
        .merge(api)
        .fallback_service(ServeDir::new(FRONTEND_DIR).append_index_html_on_directories(true))
        .layer(middleware::from_fn_with_state(state.clone(), security_mw))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .with_state(state)
}

// ============================================================
// 处理器
// ============================================================

/// POST /api/cmd：请求体即一条 ClientMsg（JSON）。
async fn api_cmd(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // 登录限流按客户端 IP 计数；局域网直连时 TCP 对端即真实 IP
    let peer_ip = addr.ip().to_string();
    let (token, session, fresh) = state.session_for(cookie_token_of(&headers).as_deref());
    let mut data = match serde_json::from_slice::<ClientMsg>(&body) {
        Ok(msg) => match api::handle_msg(&state, &token, &session, msg, &peer_ip) {
            Ok(responses) => serde_json::json!({ "ok": true, "responses": responses }),
            Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }),
        },
        Err(e) => serde_json::json!({ "ok": false, "error": format!("协议格式错误: {e}") }),
    };
    let payload = with_server_time(&state, &mut data);
    finish_with_session(payload.into_response(), &state, &token, fresh)
}

/// GET /api/events：返回该会话积压的 [ServerMsg...] 与服务器权威时间。
async fn api_events(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (token, session, fresh) = state.session_for(cookie_token_of(&headers).as_deref());
    let events = session.drain();
    let mut data = serde_json::json!({ "ok": true, "events": events });
    let payload = with_server_time(&state, &mut data);
    finish_with_session(payload.into_response(), &state, &token, fresh)
}

/// 所有 API 响应都附带服务器权威内部时间（北京毫秒），供四端对齐时钟。
fn with_server_time(state: &AppState, data: &mut serde_json::Value) -> String {
    data["server_now_ms"] = serde_json::json!(state.now_ms());
    data.to_string()
}

/// fresh 会话时把 cookie 写回响应（登录态复用同一 token）。
fn finish_with_session(mut res: Response, state: &AppState, token: &str, fresh: bool) -> Response {
    if fresh {
        if let Ok(v) = HeaderValue::from_str(&cookie_for(token, state.config.public_https)) {
            res.headers_mut().insert(SET_COOKIE, v);
        }
    }
    res
}

// ============================================================
// 中间件
// ============================================================

/// 安全响应头：防点击劫持、MIME 嗅探、信息泄露；HTTPS 下加 HSTS。
async fn security_mw(
    State(state): State<AppState>,
    req: HttpRequest,
    next: Next,
) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    // WebView2 有头模式配合 nosniff 时按响应头 charset 解码；ServeDir 默认的
    // text/html 不带 charset，中文 Windows 会回退 GBK 导致 UTF-8 页面乱码。
    // 这里只给 HTML 响应补 charset=utf-8，不动下载类二进制的 content-type。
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
    h.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'",
        ),
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    if state.config.public_https {
        h.insert(
            "Strict-Transport-Security",
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}

/// CORS 校验（仅 API 路由）：同源放行；跨源在白名单内回显放行；否则拒绝。
/// 预检请求（OPTIONS）直接回 204 + CORS 头，不进入业务逻辑。
async fn cors_mw(
    State(state): State<AppState>,
    req: HttpRequest,
    next: Next,
) -> Response {
    let origin = header_str(req.headers(), "origin");
    let host = header_str(req.headers(), "host");
    let headers = match cors_headers(origin.as_deref(), host.as_deref(), &state.config.allowed_origins)
    {
        Some(h) => h,
        None => return (StatusCode::FORBIDDEN, "跨源请求未被允许").into_response(),
    };
    if req.method() == axum::http::Method::OPTIONS {
        return with_extra_headers(StatusCode::NO_CONTENT.into_response(), &headers);
    }
    let res = next.run(req).await;
    with_extra_headers(res, &headers)
}

fn with_extra_headers(mut res: Response, headers: &[(String, String)]) -> Response {
    for (k, v) in headers {
        if let (Ok(name), Ok(value)) = (k.parse::<HeaderName>(), HeaderValue::from_str(v)) {
            res.headers_mut().insert(name, value);
        }
    }
    res
}

fn header_str(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(|s| s.to_string())
}

// ============================================================
// 会话 Cookie / CORS（与手写版相同的语义）
// ============================================================

/// 从多个 Cookie 头里提取会话 token。
fn cookie_token_of(headers: &HeaderMap) -> Option<String> {
    let mut joined = String::new();
    for value in headers.get_all(COOKIE) {
        if let Ok(s) = value.to_str() {
            if !joined.is_empty() {
                joined.push_str("; ");
            }
            joined.push_str(s);
        }
    }
    parse_cookie(&joined)
}

/// 首次访问时把会话 cookie 写回响应（登录态复用同一 token）。
/// 对外为 HTTPS 时追加 `Secure`，防止明文链路泄露会话凭证。
fn cookie_for(token: &str, public_https: bool) -> String {
    let secure = if public_https { "; Secure" } else { "" };
    format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax{secure}")
}

/// 从 Cookie 头提取 token。
fn parse_cookie(header: &str) -> Option<String> {
    let prefix = format!("{COOKIE_NAME}=");
    for pair in header.split(';') {
        let pair = pair.trim();
        if let Some(v) = pair.strip_prefix(&prefix) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 判断 Origin 是否与 Host 同源（同源 POST 会自带 Origin 头，不能误伤）。
fn is_same_origin(origin: &str, host: Option<&str>) -> bool {
    let host = match host {
        Some(h) if !h.is_empty() => h,
        _ => return false,
    };
    // Origin 形如 http://host:port，取 scheme 之后的部分与 Host 比较
    let authority = origin.split_once("://").map(|(_, r)| r).unwrap_or(origin);
    authority.trim_end_matches('/').eq_ignore_ascii_case(host)
}

/// CORS 校验：同源直接放行；跨源仅在白名单内回显并放行，否则拒绝。
/// 返回 Some(headers) 表示放行，None 表示拒绝。
fn cors_headers(
    origin: Option<&str>,
    host: Option<&str>,
    allowed: &[String],
) -> Option<Vec<(String, String)>> {
    let origin = match origin {
        Some(o) if !o.is_empty() => o,
        _ => return Some(Vec::new()), // 无 Origin 头（普通同源 GET）无需 CORS
    };
    if is_same_origin(origin, host) {
        return Some(Vec::new()); // 同源，无需 CORS 头
    }
    if allowed.iter().any(|a| a.eq_ignore_ascii_case(origin)) {
        Some(vec![
            ("Access-Control-Allow-Origin".to_string(), origin.to_string()),
            ("Access-Control-Allow-Credentials".to_string(), "true".to_string()),
            ("Access-Control-Allow-Methods".to_string(), "GET, POST, OPTIONS".to_string()),
            ("Access-Control-Allow-Headers".to_string(), "Content-Type".to_string()),
            ("Vary".to_string(), "Origin".to_string()),
        ])
    } else {
        None // 跨源且不在白名单：拒绝
    }
}
