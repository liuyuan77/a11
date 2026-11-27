//! HTTP 层（手写最小实现）：静态文件 + `/api/cmd` + `/api/events` + `/api/import_excel`。
//!
//! 只做协议解析与路由，不含业务逻辑；业务在 `api*` 模块。
//! 会话用 HttpOnly Cookie `a11_sid` 标识，首次访问自动签发匿名会话，
//! 登录成功后同一 token 绑定到用户。

use anyhow::{anyhow, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use a11::model::ClientMsg;

use crate::api;
use crate::api_admin;
use crate::state::AppState;

pub(crate) const COOKIE_NAME: &str = "a11_sid";
const MAX_HEAD: usize = 32 * 1024;
/// xlsx 上传需要更大的请求体上限（花名册文件通常几十 KB ~ 几 MB）
const MAX_BODY: usize = 32 * 1024 * 1024;
const FRONTEND_DIR: &str = "frontend";

pub(crate) struct Request {
    method: String,
    path: String,
    cookie_token: Option<String>,
    body: Vec<u8>,
}

pub(crate) struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    set_cookie: Option<String>,
}

impl Response {
    fn json(body: String) -> Self {
        Response {
            status: 200,
            content_type: "application/json; charset=utf-8",
            body: body.into_bytes(),
            set_cookie: None,
        }
    }
    fn text(status: u16, body: &str) -> Self {
        Response {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
            set_cookie: None,
        }
    }
}

fn status_text(code: u16) -> &'static str {
    match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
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

/// 读取并解析一个 HTTP 请求（支持 GET/POST + Content-Length body）。
async fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let (mut reader, _) = stream.split();
    let mut reader = BufReader::new(&mut reader);

    // 读头部（逐行，直到空行）
    let mut head = String::new();
    let mut total = 0usize;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(anyhow!("连接已关闭"));
        }
        total += n;
        if total > MAX_HEAD {
            return Err(anyhow!("请求头过大"));
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        head.push_str(trimmed);
        head.push('\n');
    }

    let mut lines = head.lines();
    let request_line = lines.next().ok_or_else(|| anyhow!("空请求"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let path = parts.next().unwrap_or("/").to_string();

    let mut content_length = 0usize;
    let mut cookie = None;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            match k.as_str() {
                "content-length" => {
                    content_length = v.parse().map_err(|_| anyhow!("Content-Length 非法"))?
                }
                "cookie" => cookie = parse_cookie(v),
                _ => {}
            }
        }
    }
    if content_length > MAX_BODY {
        return Err(anyhow!("请求体过大"));
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).await?;
    }

    // 去掉 query string
    let path = path.split('?').next().unwrap_or("/").to_string();
    Ok(Request { method, path, cookie_token: cookie, body })
}

/// 静态文件：路径安全检查 + 读文件。
async fn serve_static(path: &str) -> Response {
    let rel = if path == "/" { "/index.html" } else { path };
    if rel.contains("..") {
        return Response::text(400, "非法路径");
    }
    let fs_path = format!("{FRONTEND_DIR}{}", rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    match tokio::fs::read(&fs_path).await {
        Ok(bytes) => Response {
            status: 200,
            content_type: mime_of(rel),
            body: bytes,
            set_cookie: None,
        },
        Err(_) => Response::text(404, "404 Not Found"),
    }
}

/// 首次访问时把会话 cookie 写回响应（登录态复用同一 token）。
fn cookie_for(token: &str) -> String {
    format!("{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax")
}

/// 处理一个 HTTP 请求并生成响应。
async fn handle_request(state: &AppState, req: Request) -> Response {
    // 动态 API
    if req.path == "/api/cmd" {
        if req.method != "POST" {
            return Response::text(405, "仅支持 POST");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let mut resp = match serde_json::from_slice::<ClientMsg>(&req.body) {
            Ok(msg) => match api::handle_msg(state, &token, &session, msg) {
                Ok(responses) => Response::json(format!(
                    "{}",
                    serde_json::json!({ "ok": true, "responses": responses })
                )),
                Err(e) => Response::json(format!(
                    "{}",
                    serde_json::json!({ "ok": false, "error": e.to_string() })
                )),
            },
            Err(e) => Response::json(format!(
                "{}",
                serde_json::json!({ "ok": false, "error": format!("协议格式错误: {e}") })
            )),
        };
        if fresh {
            resp.set_cookie = Some(cookie_for(&token));
        }
        return resp;
    }
    if req.path == "/api/events" {
        if req.method != "GET" {
            return Response::text(405, "仅支持 GET");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let events = session.drain();
        let mut resp = Response::json(format!(
            "{}",
            serde_json::json!({ "ok": true, "events": events })
        ));
        if fresh {
            resp.set_cookie = Some(cookie_for(&token));
        }
        return resp;
    }
    if req.path == "/api/import_excel" {
        if req.method != "POST" {
            return Response::text(405, "仅支持 POST");
        }
        let (token, session, fresh) = state.session_for(req.cookie_token.as_deref());
        let mut resp = match api_admin::import_preview(state, &session, &req.body) {
            Ok(v) => Response::json(v.to_string()),
            Err(e) => Response::json(
                serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            ),
        };
        if fresh {
            resp.set_cookie = Some(cookie_for(&token));
        }
        return resp;
    }

    // 其余路径一律按静态文件处理（仅 GET）
    if req.method != "GET" && req.method != "HEAD" {
        return Response::text(405, "仅支持 GET");
    }
    serve_static(&req.path).await
}

async fn write_response(stream: &mut TcpStream, resp: Response) -> Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n",
        resp.status,
        status_text(resp.status),
        resp.content_type,
        resp.body.len()
    );
    if let Some(cookie) = &resp.set_cookie {
        head.push_str(&format!("Set-Cookie: {cookie}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    let _ = stream.write_all(&resp.body).await; // 客户端提前断开属正常
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
    Ok(())
}

/// 接收一条连接：读请求 → 路由 → 写响应。
pub(crate) async fn handle_conn(mut stream: TcpStream, state: AppState) -> Result<()> {
    let req = match read_request(&mut stream).await {
        Ok(r) => r,
        Err(_) => return Ok(()), // 解析失败/连接关闭：直接结束
    };
    let resp = handle_request(&state, req).await;
    let _ = write_response(&mut stream, resp).await;
    Ok(())
}
