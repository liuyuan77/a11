//! nvwa 代码端通讯桥（方案 A）。
//!
//! # 分水岭
//!
//! 设备验证是分水岭：越过的设备（`TerminalAck.status == confirmed`）不再走外链网页壳，
//! 而是加载本地打包的内部页面（`dist/app`），此后所有 API 由本模块用 Rust 直连服务器：
//!
//! - 会话 cookie（`a11_sid`）由 reqwest 的 cookie store 维护，语义与浏览器一致；
//! - 前端 `invoke` / `takeEvents` 经 Tauri command 转到这里，原样转发 `ClientMsg`；
//! - 自签证书按设置放行。
//!
//! 未越过的设备仍在网页壳里走浏览器 fetch，与本模块无关。
//!
//! # 线程模型
//!
//! `reqwest::blocking::Client` 只用于同步 Tauri command（Tauri 把它们放在 blocking 线程池），
//! 不在 async runtime 里调用，避免 `blocking` 在 tokio 上 panic。

use a11::model::ClientMsg;
use a11::terminal::STATUS_CONFIRMED;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 设备验证结论：由服务器 `TerminalAck` 派生，是"分水岭"的判定结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceVerdict {
    /// 是否越过设备验证（status == confirmed）。review 只标记、不衰减权限。
    pub approved: bool,
    /// 原始状态串：builtin / pending / confirmed。
    pub status: String,
    /// 服务器认定的设备 id（兜底 Terminal:0）。
    pub terminal_id: String,
    /// A11服务是否允许离线。
    pub offline_allowed: bool,
    /// 同机待核实（MachineGuid 变了但硬件锚点吻合）。
    pub review: bool,
}

impl DeviceVerdict {
    /// 从 `/api/cmd` 的响应 JSON 里提取 `terminal_ack`，构造结论。
    pub fn from_cmd_response(resp: &serde_json::Value) -> Result<Self, String> {
        if resp.get("ok") == Some(&serde_json::Value::Bool(false)) {
            let e = resp
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误");
            return Err(format!("设备验证失败：{e}"));
        }
        let responses = resp
            .get("responses")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "响应缺少 responses 数组".to_string())?;
        for r in responses {
            if r.get("evt").and_then(|v| v.as_str()) != Some("terminal_ack") {
                continue;
            }
            let status = r
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let terminal_id = r
                .get("terminal_id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let offline_allowed = r
                .get("offline_allowed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let review = r
                .get("review")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            // 用户定调：review 只是标记，confirmed 权限不衰减。
            let approved = status == STATUS_CONFIRMED;
            return Ok(Self {
                approved,
                status,
                terminal_id,
                offline_allowed,
                review,
            });
        }
        Err("服务器未返回设备确认（terminal_ack）".to_string())
    }
}

/// Rust 侧 HTTP 桥：持有带 cookie jar 的 blocking client，跨 command 共享同一会话。
/// Clone 只克隆请求入口（client 内部是 Arc），共享同一 cookie jar。
#[derive(Clone)]
pub struct Bridge {
    client: Client,
    server_url: String,
    trust_self_signed: bool,
    /// 最近一次响应下发的会话 Cookie，供长超时客户端复用同一登录态。
    cookie: Arc<Mutex<Option<String>>>,
}

impl Bridge {
    pub fn new(server_url: &str, trust_self_signed: bool) -> Result<Self, String> {
        // 超时从 15s 收到 6s：内部页面每 150ms 轮询一次，单次请求挂太久会
        // 在 Tauri 线程池里堆积，表现就是界面假死。6s 足够局域网内网调用。
        let mut builder = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(6));
        if trust_self_signed {
            builder = builder.danger_accept_invalid_certs(true);
        }
        let client = builder
            .build()
            .map_err(|e| format!("HTTP 客户端初始化失败：{e}"))?;
        Ok(Self {
            client,
            server_url: server_url.trim_end_matches('/').to_string(),
            trust_self_signed,
            cookie: Arc::new(Mutex::new(None)),
        })
    }

    /// 记录服务器下发的 `a11_sid` 会话 Cookie（长超时请求复用）。
    fn capture_cookie(&self, resp: &reqwest::blocking::Response) {
        for v in resp.headers().get_all(reqwest::header::SET_COOKIE) {
            if let Ok(s) = v.to_str() {
                let pair = s.split(';').next().unwrap_or("").trim();
                if pair.starts_with("a11_sid=") {
                    if let Ok(mut g) = self.cookie.lock() {
                        *g = Some(pair.to_string());
                    }
                }
            }
        }
    }

    /// 设备验证：免登录直连服务器发 `terminal_hello` 并解读结论。
    pub fn verify_device(&self, msg: &ClientMsg) -> Result<DeviceVerdict, String> {
        let body = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        let resp = self.post("/api/cmd", &body)?;
        let json: serde_json::Value =
            serde_json::from_str(&resp).map_err(|e| format!("响应格式错误：{e}"))?;
        DeviceVerdict::from_cmd_response(&json)
    }

    /// 转发前端命令：POST /api/cmd，原样返回响应 JSON 字符串。
    pub fn cmd(&self, body: &str) -> Result<String, String> {
        self.post("/api/cmd", body)
    }

    /// 长超时转发：供服务器定制大模型问答（首次按需拉起 + CPU 推理可达 240s）。
    /// 复用主桥 cookie jar 中的会话 Cookie，不另起登录。
    pub fn cmd_long(&self, body: &str, timeout_secs: u64) -> Result<String, String> {
        let url = format!("{}/api/cmd", self.server_url);
        let mut builder = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(timeout_secs));
        if self.trust_self_signed {
            builder = builder.danger_accept_invalid_certs(true);
        }
        let client = builder
            .build()
            .map_err(|e| format!("HTTP 长超时客户端初始化失败：{e}"))?;
        let mut req = client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(body.to_string());
        if let Ok(g) = self.cookie.lock() {
            if let Some(c) = g.as_ref() {
                req = req.header(reqwest::header::COOKIE, c.clone());
            }
        }
        let resp = req
            .send()
            .map_err(|e| format!("无法连接服务器（{}）：{e}", self.server_url))?;
        if !resp.status().is_success() {
            return Err(format!("服务器返回 HTTP {}", resp.status()));
        }
        self.capture_cookie(&resp);
        resp.text().map_err(|e| e.to_string())
    }

    /// 转发事件轮询：GET /api/events。
    pub fn events(&self) -> Result<String, String> {
        self.get("/api/events")
    }

    /// 拉取A11服务资源类型清单（A11桌面据此按 resource_types.id 装载插件）。
    ///
    /// 走登录态会话（cookie jar）；返回响应里的 `resource_types` 事件负载。
    pub fn list_resource_types(&self) -> Result<Vec<a11::model::ResourceTypeView>, String> {
        let body = r#"{"cmd":"list_resource_types"}"#;
        let resp = self.cmd(body)?;
        let json: serde_json::Value =
            serde_json::from_str(&resp).map_err(|e| format!("响应格式错误：{e}"))?;
        let responses = json
            .get("responses")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "响应缺少 responses 数组".to_string())?;
        for r in responses {
            if r.get("evt").and_then(|v| v.as_str()) != Some("resource_types") {
                continue;
            }
            let items = r
                .get("items")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "resource_types 响应缺少 items".to_string())?;
            return items
                .iter()
                .map(|item| {
                    serde_json::from_value(item.clone())
                        .map_err(|e| format!("资源类型项解析失败：{e}"))
                })
                .collect();
        }
        Err("服务器未返回资源类型清单".to_string())
    }

    /// 拉取需更新的插件包（按登录态权限过滤，只回本地版本落后的）。
    ///
    /// `local` 为各插件号当前已激活版本；首次为空时A11服务下发全部可见包。
    /// 返回 `PluginPackages` 事件里的 items。
    pub fn pull_plugin_packages(
        &self,
        local: Vec<a11_plugin::PluginVersion>,
    ) -> Result<Vec<a11_plugin::PluginPackageView>, String> {
        let msg = a11::model::ClientMsg::PullPluginPackages { local };
        let body = serde_json::to_string(&msg).map_err(|e| e.to_string())?;
        let resp = self.cmd(&body)?;
        let json: serde_json::Value =
            serde_json::from_str(&resp).map_err(|e| format!("响应格式错误：{e}"))?;
        let responses = json
            .get("responses")
            .and_then(|v| v.as_array())
            .ok_or_else(|| "响应缺少 responses 数组".to_string())?;
        for r in responses {
            if r.get("evt").and_then(|v| v.as_str()) != Some("plugin_packages") {
                continue;
            }
            let items = r
                .get("items")
                .and_then(|v| v.as_array())
                .ok_or_else(|| "plugin_packages 响应缺少 items".to_string())?;
            return items
                .iter()
                .map(|item| {
                    serde_json::from_value(item.clone())
                        .map_err(|e| format!("插件包解析失败：{e}"))
                })
                .collect();
        }
        Err("服务器未返回插件包清单".to_string())
    }

    fn post(&self, path: &str, body: &str) -> Result<String, String> {
        let url = format!("{}{}", self.server_url, path);
        let resp = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(|e| format!("无法连接服务器（{}）：{e}", self.server_url))?;
        if !resp.status().is_success() {
            return Err(format!("服务器返回 HTTP {}", resp.status()));
        }
        self.capture_cookie(&resp);
        resp.text().map_err(|e| e.to_string())
    }

    fn get(&self, path: &str) -> Result<String, String> {
        let url = format!("{}{}", self.server_url, path);
        let resp = self
            .client
            .get(&url)
            .send()
            .map_err(|e| format!("无法连接服务器（{}）：{e}", self.server_url))?;
        if !resp.status().is_success() {
            return Err(format!("服务器返回 HTTP {}", resp.status()));
        }
        self.capture_cookie(&resp);
        resp.text().map_err(|e| e.to_string())
    }
}

/// 运行时状态：跨 Tauri command 共享。桥惰性创建（设置改动可重建），
/// 验证结论由启动握手写入，供前端查询当前是否越过分水岭。
pub struct AppRuntime {
    bridge: Mutex<Option<Bridge>>,
    verdict: Mutex<Option<DeviceVerdict>>,
    /// 资源类型插件宿主（按 resource_types.id 装载）。
    plugin_host: crate::plugin::PluginHost,
}

impl AppRuntime {
    pub fn new() -> Self {
        let host = crate::plugin::PluginHost::new();
        // 开天登记 res_it(id=2) 的进程外插件：it_owner 信息设备台账工具。
        // exe 默认取同目录 it_owner.exe，可用 A11_IT_OWNER_EXE 覆盖（测试/自定义部署）。
        let exe = std::env::var("A11_IT_OWNER_EXE").unwrap_or_else(|_| "it_owner.exe".into());
        if let Err(e) = host.register(std::sync::Arc::new(a11_plugin::ExternalPlugin::it_owner(exe))) {
            eprintln!("[a11] 注册 it_owner 插件失败：{e}");
        }
        Self {
            bridge: Mutex::new(None),
            verdict: Mutex::new(None),
            plugin_host: host,
        }
    }

    /// 插件宿主（供 Tauri command 装载 / 查询）。
    pub fn plugin_host(&self) -> &crate::plugin::PluginHost {
        &self.plugin_host
    }

    pub fn set_bridge(&self, bridge: Bridge) {
        if let Ok(mut guard) = self.bridge.lock() {
            *guard = Some(bridge);
        }
    }

    pub fn with_bridge<R>(
        &self,
        f: impl FnOnce(&Bridge) -> Result<R, String>,
    ) -> Result<R, String> {
        // 只持锁取出 clone 就释放：原实现持锁做阻塞 HTTP，前端每 150ms 的
        // bridge_events 会把锁占住，set_bridge / set_verdict 只能排队等待，
        // 表现为设备验证通过后界面卡住。clone 共享同一 cookie jar，语义不变。
        let bridge = {
            let guard = self
                .bridge
                .lock()
                .map_err(|_| "桥接状态锁被污染".to_string())?;
            guard
                .as_ref()
                .cloned()
                .ok_or_else(|| "服务器桥尚未就绪".to_string())?
        };
        f(&bridge)
    }

    pub fn set_verdict(&self, verdict: DeviceVerdict) {
        if let Ok(mut guard) = self.verdict.lock() {
            *guard = Some(verdict);
        }
    }

    /// 切断离线模式时清掉结论：内部页面再查 device_verdict 会拿到 None。
    pub fn clear_verdict(&self) {
        if let Ok(mut guard) = self.verdict.lock() {
            *guard = None;
        }
    }

    pub fn verdict(&self) -> Option<DeviceVerdict> {
        self.verdict.lock().ok().and_then(|g| g.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verdict_confirmed_approved() {
        let resp = json!({
            "ok": true,
            "responses": [{
                "evt": "terminal_ack",
                "terminal_id": "123",
                "status": "confirmed",
                "review": false,
                "offline_allowed": true
            }]
        });
        let v = DeviceVerdict::from_cmd_response(&resp).unwrap();
        assert!(v.approved);
        assert_eq!(v.status, "confirmed");
        assert!(v.offline_allowed);
        assert!(!v.review);
    }

    #[test]
    fn verdict_review_does_not_revoke_approval() {
        let resp = json!({
            "ok": true,
            "responses": [{
                "evt": "terminal_ack",
                "terminal_id": "123",
                "status": "confirmed",
                "review": true,
                "offline_allowed": true
            }]
        });
        let v = DeviceVerdict::from_cmd_response(&resp).unwrap();
        assert!(v.approved, "review 只标记、不衰减 confirmed 权限");
        assert!(v.review);
    }

    #[test]
    fn verdict_pending_not_approved() {
        let resp = json!({
            "ok": true,
            "responses": [{
                "evt": "terminal_ack",
                "terminal_id": "0",
                "status": "pending",
                "review": false
            }]
        });
        let v = DeviceVerdict::from_cmd_response(&resp).unwrap();
        assert!(!v.approved);
        assert_eq!(v.status, "pending");
    }

    #[test]
    fn verdict_ok_false_is_error() {
        let resp = json!({ "ok": false, "error": "协议格式错误" });
        assert!(DeviceVerdict::from_cmd_response(&resp).is_err());
    }

    #[test]
    fn verdict_missing_ack_is_error() {
        let resp = json!({ "ok": true, "responses": [{ "evt": "ok", "message": "hi" }] });
        assert!(DeviceVerdict::from_cmd_response(&resp).is_err());
    }
}
