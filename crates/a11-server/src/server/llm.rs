//! 服务器定制大模型插件后端（A11服务所在设备的本机回环，按需拉起、无状态）。
//!
//! # 口径（2026-12-28 定调）
//!
//! - 与客户端 `nvwa/src/llm.rs` 完全分开：独立插件文件 `a11_server_llm.json`、
//!   独立锚点 ID `RESOURCE_ID_SERVER_LLM(5)`、独立回环端口（默认 8081）、
//!   独立 `llama-server.exe` 子进程。权重可与客户端同款（Qwen3-1.7B-Q4_K_M）。
//! - 推理进程无状态，不建任何服务器侧记忆库；问答正文走 `chat_message` 流程单
//!   在途流转、回程由发件人默认终端签收，长期记忆归客户端 `a11_llm.db`。
//! - 仅当会话目标就是锚点 5 时服务器才读取流程单正文用于推理，
//!   其余业务流程仍遵守「服务器不读 payload」口径。

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use a11::semantic_model::ServerLlmPluginView;
use serde::{Deserialize, Serialize};

const HEALTH_TIMEOUT_MS: u64 = 1200;
const START_WAIT_SECS: u64 = 180;
const FAIL_COOLDOWN_SECS: u64 = 30;
const MAX_TOKENS: u32 = 384;
const CHAT_TIMEOUT_MS: u64 = 240_000;
const IDLE_EXIT_SECS: u64 = 600;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TEMPERATURE: f32 = 0.4;
/// 服务端模型身份锚定：与客户端「A11桌面本地助手」区分，也抑制小模型身份漂移。
const SYSTEM_PROMPT: &str = "你是 A11服务大模型，运行在 A11服务所在设备的本地推理实例，基于通义千问 Qwen3 1.7B（Q4_K_M）模型，不联网。请简明、准确地回答用户问题；不要误把上一轮对话中的普通名词当成自己的身份，也不要编造模型参数或能力。";

static LLM_CHILD: Mutex<Option<Child>> = Mutex::new(None);
static LAST_FAIL: Mutex<Option<Instant>> = Mutex::new(None);
static LAST_USED: Mutex<Option<Instant>> = Mutex::new(None);
static IDLE_WATCHER_STARTED: Mutex<bool> = Mutex::new(false);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerLlmStatus {
    pub state: String,
    pub endpoint: String,
    pub model_code: String,
    pub model_name: String,
    pub resource_id: String,
    pub hint: String,
}

/// 服务端安装目录（server.exe 同级），插件文件与模型目录都在这里。
fn install_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    exe.parent()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| "无法定位服务端程序目录".to_string())
}

fn plugin() -> ServerLlmPluginView {
    let dir = install_dir().unwrap_or_default();
    a11::semantic_model::load_server_llm_plugin(&dir).unwrap_or_else(|_| {
        a11::semantic_model::default_server_llm_plugin()
    })
}

fn port() -> u16 {
    std::env::var("A11_SERVER_LLM_PORT")
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|p| *p > 0)
        .unwrap_or_else(|| plugin().port)
}

fn endpoint() -> String {
    format!("127.0.0.1:{}", port())
}

fn server_exe() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("A11_SERVER_LLM_EXE") {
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
    if let Ok(p) = std::env::var("A11_SERVER_LLM_MODEL") {
        let p = PathBuf::from(p.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let file = plugin().gguf_file;
    let dir = install_dir().ok()?;
    for candidate in [
        dir.join("model").join(&file),
        dir.join(&file),
        PathBuf::from(r"D:\Program Files\a11\model").join(&file),
    ] {
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn client(timeout_ms: u64) -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .unwrap_or_else(|_| reqwest::blocking::Client::new())
}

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

/// 状态查询：只读，不拉起推理进程。
/// `/api/cmd` 运行在 tokio runtime 上，reqwest::blocking 必须在独立系统线程中调用。
pub fn status() -> ServerLlmStatus {
    std::thread::spawn(status_blocking)
        .join()
        .unwrap_or_else(|_| ServerLlmStatus {
            state: "unavailable".into(),
            endpoint: endpoint(),
            model_code: a11::semantic_model::SERVER_LLM_MODEL_CODE.into(),
            model_name: a11::semantic_model::SERVER_LLM_MODEL_NAME.into(),
            resource_id: a11::util::to_wire(
                a11::model::resource::RESOURCE_ID_SERVER_LLM.as_i64(),
            ),
            hint: "服务器大模型状态检查线程异常".into(),
        })
}

fn status_blocking() -> ServerLlmStatus {
    let p = plugin();
    let ep = endpoint();
    if health_ok() {
        return ServerLlmStatus {
            state: "ready".into(),
            endpoint: ep,
            model_code: p.model_code,
            model_name: p.model_name,
            resource_id: p.resource_id,
            hint: "服务器定制大模型已就绪".into(),
        };
    }
    let hint = match (server_exe(), model_file()) {
        (None, _) => "服务端未部署 llama-server.exe；请先在服务端安装推理程序".to_string(),
        (_, None) => format!("服务端未找到 GGUF 权重（{}）", p.gguf_file),
        (Some(_), Some(_)) => "服务器大模型未启动；收到提问时将按需拉起".to_string(),
    };
    let unavailable = server_exe().is_none() || model_file().is_none();
    ServerLlmStatus {
        state: if unavailable { "unavailable" } else { "stopped" }.into(),
        endpoint: ep,
        model_code: p.model_code,
        model_name: p.model_name,
        resource_id: p.resource_id,
        hint,
    }
}

fn set_fail() {
    if let Ok(mut g) = LAST_FAIL.lock() {
        *g = Some(Instant::now());
    }
}

fn touch() {
    if let Ok(mut g) = LAST_USED.lock() {
        *g = Some(Instant::now());
    }
}

/// 首次使用时起一个空闲回收看护线程：超过 IDLE_EXIT_SECS 无请求则收掉子进程。
fn ensure_idle_watcher() {
    if let Ok(mut started) = IDLE_WATCHER_STARTED.lock() {
        if *started {
            return;
        }
        *started = true;
    }
    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_secs(60));
        let idle = LAST_USED
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|t| t.elapsed() >= Duration::from_secs(IDLE_EXIT_SECS))
            .unwrap_or(false);
        if idle {
            stop_service();
        }
    });
}

/// 按需拉起服务端 llama-server.exe（仅监听 127.0.0.1，不对外开端口）。
fn ensure_service() -> Result<(), String> {
    ensure_idle_watcher();
    if health_ok() {
        touch();
        return Ok(());
    }
    if let Ok(fail) = LAST_FAIL.lock() {
        if let Some(t) = *fail {
            if t.elapsed() < Duration::from_secs(FAIL_COOLDOWN_SECS) {
                return Err(status().hint);
            }
        }
    }
    let exe = server_exe().ok_or_else(|| {
        set_fail();
        "服务端未部署 llama-server.exe，无法使用服务器大模型".to_string()
    })?;
    let gguf = model_file().ok_or_else(|| {
        set_fail();
        "服务端未找到 GGUF 模型权重，请先部署服务器定制模型".to_string()
    })?;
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
                format!("拉起服务器大模型失败：{e}")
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
            touch();
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(1000));
    }
    set_fail();
    stop_service();
    Err(format!(
        "服务器大模型启动超时（{START_WAIT_SECS} 秒）：{}，请检查模型与内存",
        gguf.display()
    ))
}

/// 退出时清理服务端推理子进程。
pub fn stop_service() {
    if let Ok(mut g) = LLM_CHILD.lock() {
        if let Some(mut child) = g.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// 构造推理请求体（调用方已拼好有界历史，本函数前置固定身份锚定）。
pub fn chat_body(messages: Vec<serde_json::Value>) -> serde_json::Value {
    let mut payload_msgs = Vec::with_capacity(messages.len() + 1);
    payload_msgs.push(serde_json::json!({"role": "system", "content": SYSTEM_PROMPT}));
    payload_msgs.extend(messages);
    serde_json::json!({
        "model": plugin().gguf_file,
        "messages": payload_msgs,
        "stream": false,
        "temperature": TEMPERATURE,
        "max_tokens": MAX_TOKENS,
        "chat_template_kwargs": { "enable_thinking": false }
    })
}

/// 一次无状态推理：确保服务就绪 → POST → 提取正文；不保存任何历史。
/// 在独立系统线程执行，避免在 tokio runtime 内嵌套 reqwest::blocking。
pub fn chat(messages: Vec<serde_json::Value>) -> Result<String, String> {
    std::thread::spawn(move || chat_blocking(messages))
        .join()
        .map_err(|_| "服务器大模型工作线程异常".to_string())?
}

fn chat_blocking(messages: Vec<serde_json::Value>) -> Result<String, String> {
    ensure_service()?;
    let body = chat_body(messages);
    let url = format!("http://{}/v1/chat/completions", endpoint());
    let resp = client(CHAT_TIMEOUT_MS)
        .post(&url)
        .json(&body)
        .send()
        .map_err(|e| format!("请求服务器大模型失败（{e}）：请重试或精简问题"))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let detail = resp.text().unwrap_or_default();
        return Err(format!(
            "服务器大模型返回错误（{status}）：{}",
            detail.chars().take(300).collect::<String>()
        ));
    }
    let val: serde_json::Value = resp
        .json()
        .map_err(|e| format!("解析服务器大模型响应失败：{e}"))?;
    let reply = val["choices"][0]["message"]["content"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| val["choices"][0]["message"]["reasoning_content"].as_str())
        .or_else(|| val["choices"][0]["text"].as_str())
        .unwrap_or("")
        .trim();
    if reply.is_empty() {
        return Err("服务器大模型返回了空回复".to_string());
    }
    touch();
    Ok(reply.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_llm_default_endpoint_is_8081() {
        assert_eq!(a11::semantic_model::SERVER_LLM_DEFAULT_PORT, 8081);
        assert_eq!(endpoint(), "127.0.0.1:8081");
        assert_eq!(
            status().resource_id,
            a11::util::to_wire(a11::model::resource::RESOURCE_ID_SERVER_LLM.as_i64())
        );
    }

    #[test]
    fn chat_body_anchors_server_identity() {
        let body = chat_body(vec![serde_json::json!({"role":"user","content":"你好"})]);
        assert_eq!(body["messages"][0]["role"], "system");
        assert!(body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("A11服务大模型"));
        assert_eq!(body["messages"][1]["content"], "你好");
        assert_eq!(body["max_tokens"], MAX_TOKENS);
    }
}
