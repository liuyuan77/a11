//! 设备大模型聊天插件后端（本机 127.0.0.1 回环，不上A11服务）。
//!
//! # 口径（《A11本地模型聊天落地方案.md》§13）
//!
//! - 快速通道直接绑定当前登录设备 `device_id` 派生的 `service_res_id`
//!   （`TimeId::from_id(device_id).to_id(IdKind::Resource)`，低位时间取自设备 ID）。
//! - 推理进程 `llama-server.exe` 无状态；全部记忆由聊天侧持有，落本机
//!   `a11_llm.db`，按「发问人 `user_id` + `service_res_id`」分区，换模型不丢。
//! - `llama-server.exe` 与 GGUF 缺失时状态 `unavailable`，失败后冷却，不逐条反复 spawn。

use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use a11::model::id::{Id, IdKind, TimeId};
use a11::rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::device_id;

const DB_FILE: &str = "a11_llm.db";
const DEFAULT_PORT: u16 = 42123;
/// 同机 A11 服务管理口：可达即视为服务端在跑，客户端关闭大模型载入通道。
const SERVER_MANAGE_PORT: u16 = 42025;
const MANAGE_PROBE_TIMEOUT_MS: u64 = 300;
const HEALTH_TIMEOUT_MS: u64 = 1200;
// 纯 CPU 机器首次加载 4B GGUF 可能耗时 80 秒以上，60 秒会误判超时并杀掉正在加载的进程。
const START_WAIT_SECS: u64 = 180;
const FAIL_COOLDOWN_SECS: u64 = 30;
// 纯 CPU 推理：历史过长会让 prompt 评估与生成双双超时，必须限制上下文与单次输出。
const HISTORY_MAX_MSGS: usize = 6;
const HISTORY_MAX_CHARS: usize = 1600;
const MAX_TOKENS: u32 = 384;
const CHAT_TIMEOUT_MS: u64 = 240_000;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// 固定身份锚定：1.7B 小模型无 system 角色时易把上一轮话题主语误当成"我"，
/// 或复述旧模型历史里的参数幻觉；每轮请求前置此消息收口身份与事实边界。
const SYSTEM_PROMPT: &str = "你是 A11 桌面的本地 AI 助手，基于通义千问 Qwen3 1.7B（Q4_K_M）模型，运行在用户本机设备上，不联网。请简明、准确地回答用户问题；不要误把上一轮对话中的普通名词当成自己的身份，也不要编造模型参数或能力。";
const TEMPERATURE: f32 = 0.4;

static LLM_CHILD: Mutex<Option<Child>> = Mutex::new(None);
static LAST_FAIL: Mutex<Option<Instant>> = Mutex::new(None);
const YIELD_HINT: &str = "本机 A11 服务在运行（管理口 42025 可达），客户端大模型载入通道已关闭（安装保留、停用不卸载）；请到「大模型」界面与 A11服务大模型 对话（人↔终端，不进通讯录），关闭 A11 服务后自动恢复。";

/// 同机唯一性判据：直接 TCP 探测 127.0.0.1:42025（A11 服务管理口）。
/// 可达即关闭客户端大模型载入通道；远端设备探测自己的 42025 不通，天然不触发。
pub fn yielded() -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], SERVER_MANAGE_PORT));
    let on = TcpStream::connect_timeout(&addr, Duration::from_millis(MANAGE_PROBE_TIMEOUT_MS)).is_ok();
    if on {
        // 关闭载入通道：若本机 42123 推理进程仍在，立即收掉（安装文件保留）。
        stop_service();
    }
    on
}

/// 插件状态与身份（工具列插件面板回显）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmStatus {
    pub state: String,
    pub endpoint: String,
    pub model_code: String,
    pub model_name: String,
    pub device_id: Option<i64>,
    pub service_res_id: Option<i64>,
    pub plugin_installed: bool,
    pub hint: String,
}

/// 本地记忆中的一条消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMessage {
    pub seq: i64,
    pub role: String,
    pub content: String,
    pub model: String,
    pub created_at: i64,
    /// 已按系统时区格式化好的可读时间，前端直接显示（不换算 const-time i64）。
    pub time_text: String,
}

fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法定位程序目录".to_string())
}

fn db_path() -> Result<PathBuf, String> {
    Ok(install_dir()?.join(DB_FILE))
}

fn open_db() -> Result<Connection, String> {
    let conn = Connection::open(db_path()?).map_err(|e| format!("打开本地模型记忆库失败：{e}"))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS messages (
             seq INTEGER PRIMARY KEY AUTOINCREMENT,
             user_id INTEGER NOT NULL DEFAULT 0,
             service_res_id INTEGER NOT NULL DEFAULT 0,
             model TEXT NOT NULL DEFAULT '',
             role TEXT NOT NULL,
             content TEXT NOT NULL,
             created_at INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_llm_thread
             ON messages(user_id, service_res_id, seq);",
    )
    .map_err(|e| format!("初始化本地模型记忆库失败：{e}"))?;
    Ok(conn)
}

/// 当前设备 ID（资源区 terminal.id 的十进制 wire 串）。
pub fn local_device_id() -> Option<i64> {
    device_id::load()?.parse::<i64>().ok().filter(|v| *v > 0)
}

/// 由设备 ID 派生本机服务资源 ID（§3.1 / §13.6）。
pub fn local_service_res_id() -> Option<i64> {
    let raw = local_device_id()?;
    Some(TimeId::from_id(Id::from_raw(raw)).to_id(IdKind::Resource).as_i64())
}

fn port() -> u16 {
    std::env::var("A11_LLM_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or(DEFAULT_PORT)
}

fn endpoint() -> String {
    format!("127.0.0.1:{}", port())
}

fn server_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("A11_LLM_SERVER_EXE") {
        let p = PathBuf::from(p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let dir = install_dir().ok()?;
    let local = dir.join("llama-server.exe");
    if local.is_file() {
        return Some(local);
    }
    None
}

fn model_file() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("A11_LLM_MODEL") {
        let p = PathBuf::from(p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let file = a11::semantic_model::model_file_name(&selected_model().0);
    let dir = install_dir().ok()?;
    for candidate in [
        dir.join("model").join(file),
        dir.join(file),
        PathBuf::from(r"D:\Program Files\a11\model").join(file),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn selected_model() -> (String, String, bool) {
    let dir = install_dir().unwrap_or_default();
    match a11::semantic_model::load_plugin(&dir) {
        Ok(Some(view)) => (view.model_code, view.model_name, true),
        _ => {
            let spec = a11::semantic_model::model_spec(a11::semantic_model::DEFAULT_SEMANTIC_MODEL)
                .expect("默认语义模型必存在");
            (spec.code.to_string(), spec.name.to_string(), false)
        }
    }
}

fn client(timeout_ms: u64) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

/// `/health` 探活：llama-server 返回 `{"status":"ok"}` 才算就绪。
fn health_ok() -> bool {
    let url = format!("http://{}/health", endpoint());
    match client(HEALTH_TIMEOUT_MS).get(&url).send() {
        Ok(resp) if resp.status().is_success() => resp
            .text()
            .unwrap_or_default()
            .contains("\"ok\""),
        _ => false,
    }
}

fn state_of(ready: bool) -> LlmStatus {
    let (model_code, model_name, plugin_installed) = selected_model();
    let mut hint = String::new();
    if !ready {
        let exe = server_exe();
        let gguf = model_file();
        hint = match (exe, gguf) {
            (None, _) => "本机未部署 llama-server.exe；请先在设备上安装推理程序".to_string(),
            (_, None) => format!(
                "本机未找到 GGUF 模型文件（{}）；请部署所选模型权重",
                a11::semantic_model::model_file_name(&model_code)
            ),
            (Some(_), Some(_)) => "本机模型服务未启动；发一条消息将按需拉起".to_string(),
        };
    }
    LlmStatus {
        state: if ready { "ready" } else { "stopped" }.to_string(),
        endpoint: endpoint(),
        model_code,
        model_name,
        device_id: local_device_id(),
        service_res_id: local_service_res_id(),
        plugin_installed,
        hint,
    }
}

/// 状态查询：不拉起进程。缺 exe/GGUF 时标 `unavailable`；本机 42025 可达时标 `yielded`。
pub fn status() -> LlmStatus {
    let mut s = state_of(false);
    if yielded() {
        s.state = "yielded".into();
        s.hint = YIELD_HINT.to_string();
        return s;
    }
    if health_ok() {
        s.state = "ready".into();
        s.hint = "本机回环服务就绪，可直接对话".into();
        return s;
    }
    if server_exe().is_none() || model_file().is_none() {
        s.state = "unavailable".into();
    }
    s
}

/// 按需拉起 llama-server.exe，并轮询 `/health` 直到就绪或超时。
fn ensure_service() -> Result<(), String> {
    if yielded() {
        return Err(YIELD_HINT.to_string());
    }
    if health_ok() {
        return Ok(());
    }
    {
        if let Ok(fail) = LAST_FAIL.lock() {
            if let Some(t) = *fail {
                if t.elapsed() < Duration::from_secs(FAIL_COOLDOWN_SECS) {
                    return Err(status().hint);
                }
            }
        }
    }
    let exe = server_exe().ok_or_else(|| {
        set_fail();
        "本机未部署 llama-server.exe，无法与设备大模型聊天".to_string()
    })?;
    let gguf = model_file().ok_or_else(|| {
        set_fail();
        "本机未找到 GGUF 模型文件，请先部署所选模型权重".to_string()
    })?;
    // 已有子进程在加载中：只轮询，不重复 spawn。
    {
        let mut guard = LLM_CHILD.lock().ok();
        let running = guard
            .as_mut()
            .and_then(|g| g.as_mut())
            .map(|c| c.try_wait().ok().flatten().is_none())
            .unwrap_or(false);
        if !running {
            let mut cmd = Command::new(&exe);
            cmd.arg("-m")
                .arg(&gguf)
                .arg("--host")
                .arg("127.0.0.1")
                .arg("--port")
                .arg(port().to_string())
                .arg("-c")
                .arg("4096")
                .arg("-b")
                .arg("64")
                .arg("-t")
                .arg(
                    std::thread::available_parallelism()
                        .map(|n| n.get().clamp(1, 8))
                        .unwrap_or(4)
                        .to_string(),
                )
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let child = cmd.spawn().map_err(|e| {
                set_fail();
                format!("拉起 llama-server.exe 失败：{e}")
            })?;
            if let Some(mut g) = guard {
                *g = Some(child);
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(START_WAIT_SECS);
    while Instant::now() < deadline {
        if health_ok() {
            if let Ok(mut fail) = LAST_FAIL.lock() {
                *fail = None;
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
    set_fail();
    stop_service();
    Err(format!("本机模型服务启动超时（{} 秒）：{}，请检查模型与内存", START_WAIT_SECS, gguf.display()))
}

fn set_fail() {
    if let Ok(mut g) = LAST_FAIL.lock() {
        *g = Some(Instant::now());
    }
}

/// 退出时清理本机推理子进程。
pub fn stop_service() {
    if let Ok(mut g) = LLM_CHILD.lock() {
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// 读取「发问人 + service_res_id」的本地记忆（时间正序）。
pub fn history(user_id: i64, service_res_id: i64, limit: usize) -> Result<Vec<LlmMessage>, String> {
    let conn = open_db()?;
    let mut stmt = conn
        .prepare(
            "SELECT seq, role, content, model, created_at FROM messages
             WHERE user_id = ?1 AND service_res_id = ?2 ORDER BY seq DESC LIMIT ?3",
        )
        .map_err(|e| format!("查询本地模型记忆失败：{e}"))?;
    let rows = stmt
        .query_map(params![user_id, service_res_id, limit as i64], |row| {
            let created_at: i64 = row.get(4)?;
            Ok(LlmMessage {
                seq: row.get(0)?,
                role: row.get(1)?,
                content: row.get(2)?,
                model: row.get(3)?,
                created_at,
                time_text: a11::util::datetime_text(created_at),
            })
        })
        .map_err(|e| format!("读取本地模型记忆失败：{e}"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| format!("解析本地模型记忆失败：{e}"))?);
    }
    out.reverse();
    Ok(out)
}

pub(crate) fn append_message(
    user_id: i64,
    service_res_id: i64,
    model: &str,
    role: &str,
    content: &str,
) -> Result<LlmMessage, String> {
    let conn = open_db()?;
    let now = a11::util::datetime_i64();
    conn.execute(
        "INSERT INTO messages(user_id, service_res_id, model, role, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![user_id, service_res_id, model, role, content, now],
    )
    .map_err(|e| format!("保存本地模型消息失败：{e}"))?;
    Ok(LlmMessage {
        seq: conn.last_insert_rowid(),
        role: role.to_string(),
        content: content.to_string(),
        model: model.to_string(),
        created_at: now,
        time_text: a11::util::datetime_text(now),
    })
}

/// 取最近有界的上下文（从新往旧累计，超条数或字符预算即止），避免纯 CPU 推理被长历史拖超时。
fn bounded_history(user_id: i64, service_res_id: i64) -> Result<Vec<LlmMessage>, String> {
    let mut rows = history(user_id, service_res_id, 20)?;
    // 过滤掉历次失败留下的孤立提问（紧邻下一条仍是 user），保留最新这条提问。
    while rows.len() >= 2 {
        let n = rows.len();
        if rows[n - 1].role == "user" && rows[n - 2].role == "user" {
            rows.remove(n - 2);
        } else {
            break;
        }
    }
    let mut picked: Vec<LlmMessage> = Vec::new();
    let mut chars = 0usize;
    for m in rows.into_iter().rev() {
        if picked.len() >= HISTORY_MAX_MSGS {
            break;
        }
        let len = m.content.chars().count();
        if !picked.is_empty() && chars + len > HISTORY_MAX_CHARS {
            break;
        }
        chars += len;
        picked.push(m);
    }
    picked.reverse();
    Ok(picked)
}

pub(crate) fn delete_message(seq: i64) {
    if let Ok(conn) = open_db() {
        let _ = conn.execute("DELETE FROM messages WHERE seq = ?1", params![seq]);
    }
}

/// 构造推理请求体：固定身份锚定 + 有界历史 + 低温度，抑制小模型身份漂移与事实幻觉。
fn chat_body(model_name: &str, history: Vec<LlmMessage>) -> serde_json::Value {
    let mut payload_msgs = Vec::with_capacity(history.len() + 1);
    payload_msgs.push(serde_json::json!({"role": "system", "content": SYSTEM_PROMPT}));
    for m in history {
        payload_msgs.push(serde_json::json!({"role": m.role, "content": m.content}));
    }
    serde_json::json!({
        "model": model_name,
        "messages": payload_msgs,
        "stream": false,
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        // Qwen3.5 模板默认开启思考链，content 会长时间为空；关闭后直接输出正文。
        "chat_template_kwargs": { "enable_thinking": false }
    })
}

/// 一次本机对话：先落提问（防丢）→ 按需拉起 → 有界历史请求 → 回复落盘；失败回滚该提问。
pub fn chat(user_id: Option<i64>, content: &str) -> Result<LlmMessage, String> {
    if yielded() {
        return Err(YIELD_HINT.to_string());
    }
    let text = content.trim();
    if text.is_empty() {
        return Err("消息不能为空".to_string());
    }
    let user_id = user_id.unwrap_or(0);
    let service_res_id = local_service_res_id().unwrap_or(0);
    let (model_code, model_name, _) = selected_model();
    // 1) 先落本地消息表（归属发问人、来源标 service_res_id + model）
    let asked = append_message(user_id, service_res_id, &model_code, "user", text)?;
    // 2) 确保本机推理服务就绪
    let reply = (|| -> Result<String, String> {
        ensure_service()?;
        // 3) 拼有界历史（模型服务无状态；含刚落盘的这条提问）
        let history = bounded_history(user_id, service_res_id)?;
        let body = chat_body(&model_name, history);
        let url = format!("http://{}/v1/chat/completions", endpoint());
        let resp = client(CHAT_TIMEOUT_MS)
            .post(&url)
            .json(&body)
            .send()
            .map_err(|e| format!("请求本机模型失败（{e}）：上下文或输出过长，请重试或精简问题"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let detail = resp.text().unwrap_or_default();
            return Err(format!("本机模型返回错误（{status}）：{}", detail.chars().take(300).collect::<String>()));
        }
        let val: serde_json::Value = resp.json().map_err(|e| format!("解析本机模型响应失败：{e}"))?;
        let reply = val["choices"][0]["message"]["content"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| val["choices"][0]["message"]["reasoning_content"].as_str())
            .or_else(|| val["choices"][0]["text"].as_str())
            .unwrap_or("")
            .trim();
        if reply.is_empty() {
            return Err("本机模型返回了空回复".to_string());
        }
        Ok(reply.to_string())
    })();
    let reply = match reply {
        Ok(r) => r,
        Err(e) => {
            delete_message(asked.seq);
            return Err(e);
        }
    };
    // 4) 回复归发问人，同样落本机记忆表
    append_message(user_id, service_res_id, &model_code, "assistant", &reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_res_id_derives_from_device_time_bits() {
        let device = Id::from_raw(0x0001_0000_0000_1234);
        let res = TimeId::from_id(device).to_id(IdKind::Resource);
        assert_eq!(res.kind(), Some(IdKind::Resource));
        assert_eq!(res.time_bits(), device.time_bits());
    }

    #[test]
    fn default_endpoint_is_loopback_42123() {
        assert_eq!(DEFAULT_PORT, 42123);
        assert_eq!(SERVER_MANAGE_PORT, 42025);
        assert_eq!(endpoint(), "127.0.0.1:42123");
    }

    #[test]
    fn chat_plugin_status_fields_are_consistent() {
        let s = status();
        assert_eq!(s.endpoint, "127.0.0.1:42123");
        assert!(["ready", "stopped", "unavailable", "yielded"].contains(&s.state.as_str()));
    }

    #[test]
    fn chat_body_anchors_identity_before_history() {
        let history = vec![LlmMessage {
            seq: 1,
            role: "user".into(),
            content: "你是谁".into(),
            model: "qwen3_1_7b".into(),
            created_at: 0,
            time_text: String::new(),
        }];
        let body = chat_body("Qwen3-1.7B-Q4_K_M.gguf", history);
        assert_eq!(body["model"], "Qwen3-1.7B-Q4_K_M.gguf");
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Qwen3 1.7B"));
        assert_eq!(body["messages"][1]["content"], "你是谁");
        assert_eq!(body["temperature"], TEMPERATURE);
        assert_eq!(body["max_tokens"], MAX_TOKENS);
    }
}
