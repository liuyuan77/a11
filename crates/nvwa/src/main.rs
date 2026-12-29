//! a11：本地桌面客户端。
//!
//! # 定位（2026-12-02 用户定调：设备验证是否决权，不是准入证）
//!
//! 两态由「离线约定时间」决定，方向是反过来的：
//!
//! - **约定时间内**（本地有未过期凭据）：**直接起 APP 端**（内部页面，离线模式），
//!   不等服务器验证；凭据来自上一次在线认证，落盘 `a11_grant.json`。
//! - **超过约定时间 / 无凭据**：退回网页版（外链壳——`WebviewUrl::External`
//!   直连服务器，浏览器管 cookie，登录与主界面复用服务器网页）。
//! - **心跳保此**：APP 端后台定时探测服务器；在线即重新获取认证、续期凭据；失联
//!   不算否决，约定时间内继续用 APP 端；服务器明确否决设备或凭据超时则切断，
//!   退回网页版。
//!
//! 设备验证的分水岭语义保留，但用途改为「否决」：confirmed 才有资格签发/续期
//! 离线凭据，pending / builtin 一律不签发。内部页面加载本地打包的前端
//! （`dist/internal/`），此后 `invoke` / `takeEvents` 走 Tauri command → Rust 桥
//! 直连服务器，cookie 由 Rust cookie jar 维护。
//!
//! 设置窗口始终是本地页面，服务器网址保存在 exe 同目录的 `a11_settings.json`。
//!
//! # 两种通讯通道
//!
//! - 外链壳：前端 fetch → 服务器（浏览器 cookie）；
//! - 内部页面：前端 `window.__A11_INTERNAL__` → Tauri `bridge_cmd` / `bridge_events`
//!   → Rust reqwest + cookie jar → 服务器。前端一份代码两用，按标记分流。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bridge;
mod contacts_db;
mod content_db;
mod device_id;
mod hr_actions;
mod health;
mod it_flow;
mod llm;
mod md;
mod offline;
mod plugin;
mod plugin_sync;

use bridge::{AppRuntime, Bridge, DeviceVerdict};
use offline::{days_to_ms, decide_beat, decide_start, BeatAction, OfflineGrant, Probe, StartMode, DEFAULT_VALID_DAYS};
use a11_terminal::CollectedData;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// 本机指纹只采集一次（PowerShell 有成本），壳与后续握手共用同一份结果。
static LOCAL_TERMINAL: OnceLock<CollectedData> = OnceLock::new();

/// 心跳只允许一条：start / recheck 都可能触发进 APP 端，避免重复探测。
static HEARTBEAT_RUNNING: AtomicBool = AtomicBool::new(false);
fn local_terminal() -> &'static CollectedData {
    LOCAL_TERMINAL.get_or_init(a11_terminal::collect)
}

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// 本地设置：服务器网址 + 自签证书信任开关 + 离线约定时间（天）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    #[serde(default = "default_server_url")]
    server_url: String,
    trust_self_signed: bool,
    /// 离线凭据约定有效期（天）：这段时间内可直接起 APP 端。
    /// 旧配置文件没有该字段，反序列化时用默认值兜底。
    #[serde(default = "default_valid_days")]
    offline_valid_days: i64,
    /// 语义模型（单选：Qwen3 1.7B 默认 / Qwen3.5-4B 可选）；选即保存为插件。
    #[serde(default = "default_semantic_model")]
    semantic_model: String,
}

fn default_valid_days() -> i64 {
    DEFAULT_VALID_DAYS
}

fn default_semantic_model() -> String {
    a11::semantic_model::DEFAULT_SEMANTIC_MODEL.to_string()
}

/// 服务器已固定（2026-12-14 用户定调）：新装与旧配置空值都走同一地址。
fn default_server_url() -> String {
    a11::DEFAULT_SERVER_URL.to_string()
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            server_url: default_server_url(),
            trust_self_signed: true,
            offline_valid_days: DEFAULT_VALID_DAYS,
            semantic_model: default_semantic_model(),
        }
    }
}

impl Settings {
    /// 设置文件路径：与 exe 同目录（绿色便携）。
    fn path() -> Result<PathBuf, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(exe
            .parent()
            .ok_or_else(|| "无法定位程序目录".to_string())?
            .join("a11_settings.json"))
    }

    fn load() -> Self {
        let Ok(path) = Self::path() else { return Self::default() };
        let mut s: Self = fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // 旧配置里留空的服务器地址：服务器已固定，直接补默认，不再逼用户重填。
        if s.server_url.trim().is_empty() {
            s.server_url = default_server_url();
        }
        // 旧代号 qwen_17b 统一归一化为 qwen3_1_7b（实际模型一直是 1.7B）。
        s.semantic_model = a11::semantic_model::normalize_model_code(&s.semantic_model).to_string();
        if !a11::semantic_model::valid_model(&s.semantic_model) {
            s.semantic_model = default_semantic_model();
        }
        s
    }

    fn save(&self) -> Result<(), String> {
        let path = Self::path()?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }
}

/// 规范化服务器地址：补协议、校验格式、去尾部斜杠。
fn normalize_url(input: &str) -> Result<String, String> {
    let mut url = input.trim().to_string();
    if url.is_empty() {
        return Err("请填写服务器地址".to_string());
    }
    if !url.contains("://") {
        url = format!("https://{url}");
    }
    let parsed = Url::parse(&url).map_err(|_| format!("地址格式不正确：{url}"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => return Err(format!("仅支持 http/https，当前为 {other}")),
    }
    if parsed.host_str().unwrap_or_default().is_empty() {
        return Err("地址缺少主机名".to_string());
    }
    let mut url = url.trim_end_matches('/').to_string();
    // 保留路径部分（极少用），仅去掉末尾多余斜杠
    if url.ends_with('/') {
        url.pop();
    }
    Ok(url)
}

/// 主窗（internal / main 两态）建窗串行锁：防止托盘连点并发建出两个主窗。
static MAIN_WINDOW_LOCK: Mutex<()> = Mutex::new(());

/// 任一主窗已存在则只显示聚焦，绝不另建新窗（托盘「打开 A11」的单窗口径）。
fn focus_existing_main(app: &AppHandle) -> bool {
    for label in ["internal", "main"] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.show();
            let _ = w.set_focus();
            return true;
        }
    }
    false
}

/// 打开（或聚焦）主窗口：WebView 直连服务器，前端完全复用（用当前设置）。
fn open_main(app: &AppHandle) -> Result<(), String> {
    open_main_url(app, &Settings::load())
}

/// 打开（或聚焦）外链网页壳，明确使用传入的设置（心跳回退时避免重读磁盘）。
fn open_main_url(app: &AppHandle, s: &Settings) -> Result<(), String> {
    let _guard = MAIN_WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if focus_existing_main(app) {
        return Ok(());
    }
    if s.server_url.is_empty() {
        open_settings_window(app);
        return Ok(());
    }
    let url = Url::parse(&s.server_url)
        .map_err(|e| format!("设置的地址无效（{}）：{e}", s.server_url))?;
    // 网页版也要有设备身份：每次页面加载/导航都补注入（eval 不跨导航保留），
    // 否则登录会被A11服务当成「浏览器直连」直接拒绝。
    let guid = local_terminal().machine_guid.clone();
    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("A11 合一")
        .inner_size(1180.0, 780.0)
        .min_inner_size(900.0, 600.0)
        .on_page_load(move |w, _payload| {
            let lit = serde_json::to_string(&guid).unwrap_or_else(|_| "\"\"".to_string());
            let _ = w.eval(&format!("window.__A11_MACHINE_GUID__ = {lit};"));
        });
    if s.trust_self_signed {
        // WebView2 启动参数放行自签证书；默认参数一并保留（关闭部分系统 UI 接管）
        builder = builder.additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --ignore-certificate-errors --no-sandbox",
        );
    }
    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

/// 进入内部页面模式（越过设备验证后的"另一个时间"）：
/// 先建/显示内部窗，再关外链壳。顺序很重要——先建内部窗，
/// 关外链 main 时 `internal_exists == true`，关闭事件才不会误判为退出。
fn enter_internal_mode(app: &AppHandle) -> Result<(), String> {
    let _guard = MAIN_WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = app.get_webview_window("internal") {
        let _ = w.show();
        let _ = w.set_focus();
    } else {
        let s = Settings::load();
        // 注入标记 + 本机 MachineGuid：前端 core.js 据此切代码端通道，
        // 登录、设备确认与资源绑定都用同一个 machine_guid（浏览器直连没有这个值，
        // A11服务会直接拒绝登录）。
        let dev = local_terminal().machine_guid.clone();
        let init = format!(
            "window.__A11_INTERNAL__ = true; window.__A11_MACHINE_GUID__ = {};",
            serde_json::to_string(&dev).unwrap_or_else(|_| "\"\"".to_string())
        );
        let mut builder = WebviewWindowBuilder::new(
            app,
            "internal",
            WebviewUrl::App("internal/index.html".into()),
        )
        .title("A11 合一")
        .inner_size(1180.0, 780.0)
        .min_inner_size(900.0, 600.0)
        // 注入标记：前端 core.js 据此把 invoke/takeEvents 切到代码端通道。
        .initialization_script(&init);
        if s.trust_self_signed {
            builder = builder.additional_browser_args(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --ignore-certificate-errors --no-sandbox",
            );
        }
        builder.build().map_err(|e| e.to_string())?;
    }
    // 内部窗已就位，关掉外链网页壳。
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.close();
    }
    Ok(())
}

/// WebView2 冷启动偶发 COM 激活失败（0x80080005「服务器运行失败」）：
/// 进程在、托盘在，但窗口建不出来——开天装机后首次拉起最容易触发。
/// 建窗失败后短暂等待再试，避免"起了没窗口"。手动启动本就正常，重试只在失败时生效。
fn with_webview_retry<F: Fn() -> Result<(), String>>(what: &str, f: F) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 1..=5 {
        match f() {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = e;
                eprintln!("[a11] {what} 第 {attempt} 次失败：{last}");
                std::thread::sleep(std::time::Duration::from_millis(700));
            }
        }
    }
    Err(last)
}

/// 正在自愈重建窗口时为 true：让 on_window_event 的 close 判断放行，
/// 否则重建 main 窗会被 should_exit_on_close 误判为「关最后一个窗 = 退出」。
static SELF_HEALING: AtomicBool = AtomicBool::new(false);

/// 运行期新建 WebView2 窗口一律走后台线程：
/// Tauri 命令/托盘回调在主线程执行，若在其中直接建第二个 WebView2，
/// controller 初始化要等主线程泵消息，形成死锁——只建出窗口空壳（白屏），
/// 并且连累其它已开窗口的 invoke 全部无响应。主线程只负责关窗与派发。
fn spawn_window_build<F: FnOnce() + Send + 'static>(what: &'static str, f: F) {
    std::thread::spawn(move || {
        health::log(&format!("后台建窗开始：{what}"));
        f();
        health::log(&format!("后台建窗返回：{what}"));
    });
}

/// 启动后健康检测 + 自愈（P0，针对白屏 #7）：
/// 建窗成功后延时采样渲染进程，未起则关窗重建，最多 3 次；仍失败弹提示，不再静默。
/// 在后台线程运行，不占 setup 路径；rebuild 用 run_on_main_thread 回到主线程操作窗口。
fn spawn_health_watch(app: AppHandle, label: String) {
    // 设置窗是纯本地页、不依赖服务器/离线凭据；它的 WebView2 冷启动偶发慢，
    // 但重建无意义且会打断用户填地址，故不纳入自愈监控。
    if label == "settings" {
        return;
    }
    std::thread::spawn(move || {
        // 第一阶段：只观察不干预。WebView2 冷启动实测可能 >3s（RDP/COM 激活更慢），
        // 观察 4 轮 × 2s = 8s，绝大多数正常启动在这期间就绪。绝不误杀冷启动中的窗口。
        for i in 1..=4 {
            std::thread::sleep(std::time::Duration::from_millis(2000));
            if health::has_webview_children(std::process::id()) {
                health::log(&format!("健康检测通过：窗口 {label} 渲染进程就绪（观察第 {i} 次）"));
                return;
            }
        }
        health::log(&format!("窗口 {label} 观察 8s 渲染进程仍未起，尝试重建一次"));

        // 第二阶段：只在确认长期未起后才重建一次；重建仍走原入口保证注入一致。
        let app2 = app.clone();
        let lbl = label.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if app.run_on_main_thread(move || {
            SELF_HEALING.store(true, Ordering::SeqCst);
            if let Some(w) = app2.get_webview_window(&lbl) {
                let _ = w.close();
            }
            let app3 = app2.clone();
            spawn_window_build("健康自愈重建主窗", move || {
                let res = match lbl.as_str() {
                    "internal" => enter_internal_mode(&app3),
                    "main" => open_main(&app3),
                    _ => Ok(()),
                };
                SELF_HEALING.store(false, Ordering::SeqCst);
                let _ = tx.send(res);
            });
        }).is_err() {
            health::log("自愈重建派发到主线程失败");
            return;
        }
        let _ = rx.recv();

        // 第三阶段：重建后再给 8s 观察；仍失败才提示，不再静默白屏。
        for i in 1..=4 {
            std::thread::sleep(std::time::Duration::from_millis(2000));
            if health::has_webview_children(std::process::id()) {
                health::log(&format!("自愈成功：窗口 {label} 重建后渲染进程就绪（第 {i} 次）"));
                return;
            }
        }
        health::log(&format!("窗口 {label} 重建后仍无渲染进程，弹出提示"));
        show_render_error_dialog();
    });
}

/// WebView2 渲染引擎未就绪的最终兜底提示（Windows MessageBox，非静默）。
#[cfg(windows)]
fn show_render_error_dialog() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    let text: Vec<u16> = "渲染引擎未能启动，界面可能为空白。\n请退出 A11 后重新打开；若反复出现请查看 a11_lifecycle.log。"
        .encode_utf16().chain(std::iter::once(0)).collect();
    let cap: Vec<u16> = "A11 · 启动异常".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), cap.as_ptr(), MB_ICONWARNING | MB_OK); }
}

#[cfg(not(windows))]
fn show_render_error_dialog() {}

/// 后台握手：异步采指纹 → 发 `terminal_hello` → 在线认可才签发离线凭据。
/// 用于网页版首次取得离线资格（约定时间从零开始）。失败静默留在网页壳。
/// 指纹采集有成本（PowerShell/WMI），放在本后台线程里做；OnceLock 保证只采一次。
/// 网页版期间的设备线程：**后台提交 + 等 IT 确认**（用户 2026-12-06 定调）。
///
/// 一轮循环做两件事：
/// 1. `terminal_hello` —— 未确认时服务器只把本机放进待确认暂存并回 `pending`；
/// 2. 未确认就把采集增量**从页面里发出去**（`fetch` 由 webview 执行，自带登录
///    cookie）——等价于「第一登录人在后台提交终端数据给 IT 拥有者」。
///    未登录时A11服务拒绝，脚本静默，下一轮再试；登录后自然成功。
///
/// 一旦拿到 `confirmed`（IT 确认入库）→ 签发离线凭据（约定时长来自设置页）
/// → 切到离线版（APP 端）并启动心跳。约定时间过了仍会退回网页版重新认证。
fn spawn_device_check(app: AppHandle, s: Settings) {
    std::thread::spawn(move || {
        let fp = local_terminal();
        eprintln!(
            "[a11] 本机设备指纹：{}",
            if fp.machine_guid.is_zero() {
                "无 MachineGuid，握手将回落 Terminal:0"
            } else {
                "MachineGuid 已就绪"
            }
        );
        // 提交节奏：首次立即，其后每 6 轮（约 60s）重提一次——换人登录后A11服务
        // 会把「提交人」更新成新的第一登录人，IT 看到的默认归属跟着变。
        let mut tick: u32 = 0;
        loop {
            tick = tick.wrapping_add(1);
            let bridge = match Bridge::new(&s.server_url, s.trust_self_signed) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("[a11] 建桥失败（留在网页版）：{e}");
                    return;
                }
            };
            let verdict = match bridge.verify_device(&fp.client_msg()) {
                Ok(v) => v,
                Err(e) => {
                    // 网络抖动不算否决：留在网页版，稍后重试。
                    eprintln!("[a11] 设备验证失败（稍后重试）：{e}");
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    continue;
                }
            };
            if verdict.approved {
                // IT 已确认：签发离线凭据（约定时间起算），切离线版。
                let now = a11::util::datetime_i64();
                let grant =
                    OfflineGrant::issue(&verdict, &s.server_url, days_to_ms(s.offline_valid_days), now);
                if let Err(e) = grant.save() {
                    eprintln!("[a11] 保存离线凭据失败：{e}");
                    return;
                }
                eprintln!(
                    "[a11] IT 已确认（terminal={}），按约定 {} 天切离线版",
                    verdict.terminal_id, s.offline_valid_days
                );
                grant_ready(&app, bridge, verdict, s);
                return;
            }
            // 网页版里也要知道本机设备 id：IT 在网页版确认设备、用户勾选资源绑定
            // 都要用它（页面导航会丢全局变量，所以每轮补一次）。
            inject_machine_guid(&app, &fp.machine_guid.to_wire());
            // 未确认：后台提交（pending / builtin 都提交，兜底设备A11服务会拒）。
            if tick == 1 || tick % 6 == 0 {
                submit_device_via_page(&app, fp, &verdict.terminal_id);
            }
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
    });
}

/// 把本机 MachineGuid 注入网页版上下文（页面导航后需要重注入）。
///
/// 注入的是 **GUID** 而不是终端 id：登录、设备确认、资源绑定用的是同一个
/// `machine_guid`（机器身份），三者必须同口径（用户 2026-12-07 定调）。
fn inject_machine_guid(app: &AppHandle, machine_guid: &str) {
    let Some(w) = app.get_webview_window("main") else { return };
    let lit = serde_json::to_string(machine_guid).unwrap_or_else(|_| "\"\"".to_string());
    let _ = w.eval(&format!("window.__A11_MACHINE_GUID__ = {lit};"));
}

/// 在网页版窗口里执行一次提交（页面自带会话 cookie，身份就是当前登录人）。
///
/// 不在页面里改任何 UI：未登录时 `/api/cmd` 直接拒绝，脚本静默吞掉错误，
/// 下一轮再试。这样「后台收集、后台发送」对用户完全无感。
fn submit_device_via_page(app: &AppHandle, fp: &CollectedData, terminal_id: &str) {
    let Ok(tid) = terminal_id.parse::<i64>() else { return };
    let Some(w) = app.get_webview_window("main") else { return };
    let block = fp.asset_block(tid, a11::util::datetime_i64());
    let body = serde_json::json!({
        "cmd": "submit_flow",
        "machine_guid": fp.machine_guid,
        "delta": block,
    });
    let js = format!(
        "try{{fetch('/api/cmd',{{method:'POST',credentials:'include',\
         headers:{{'Content-Type':'application/json'}},body:JSON.stringify({})}})\
         .catch(function(){{}});}}catch(e){{}}",
        body
    );
    if let Err(e) = w.eval(&js) {
        eprintln!("[a11] 注入提交脚本失败：{e}");
    }
}

/// 设备确认后把服务器配发的 i64 设备 id 落盘到资源区（与离线凭据分离，不随凭据清除）。
/// 只认 confirmed；pending/builtin 的预分配 id 不算真正身份，不写。失败只记日志，不影响登录。
fn persist_device_id(verdict: &DeviceVerdict) {
    if !verdict.approved {
        return;
    }
    match device_id::save(&verdict.terminal_id) {
        Ok(p) => eprintln!("[a11] 设备 id 已落本地：{}", p.display()),
        Err(e) => eprintln!("[a11] 设备 id 落盘失败（不影响登录）：{e}"),
    }
}

/// 凭据就位：把桥/结论装进运行时，切到 APP 端并启动心跳。
fn grant_ready(app: &AppHandle, bridge: Bridge, verdict: DeviceVerdict, s: Settings) {
    persist_device_id(&verdict);
    let runtime = app.state::<AppRuntime>();
    runtime.set_bridge(bridge);
    runtime.set_verdict(verdict);
    let app2 = app.clone();
    spawn_window_build("凭据就位 → APP 端内部页", move || {
        if let Err(e) = enter_internal_mode(&app2) {
            eprintln!("[a11] 切换 APP 端失败：{e}");
            health::log(&format!("切换 APP 端失败：{e}"));
            return;
        }
        spawn_heartbeat(app2, s);
    });
}

/// 正常心跳起步间隔：60000ms（1 分钟）。连续正常认可逐次翻倍，
/// 上限取离线凭据期限的一半（严格不超过凭据期限，并留出失联恢复窗口），
/// 任何异常立刻复位到起步值——避免正常 hello 每分钟刷爆 terminals.audit 的 50 条上限。
const HEARTBEAT_BASE_MS: u64 = 60_000;

/// 计算下一轮心跳间隔（纯函数，便于单测）。
/// `healthy` 仅在设备 confirmed、非 review、允许离线且终端 id 未变时为真。
fn next_heartbeat_interval(current_ms: u64, healthy: bool, offline_valid_days: i64) -> u64 {
    if !healthy {
        return HEARTBEAT_BASE_MS;
    }
    let cap = (days_to_ms(offline_valid_days) / 2).max(HEARTBEAT_BASE_MS as i64) as u64;
    current_ms.saturating_mul(2).min(cap)
}

/// APP 端心跳（后台线程，全程不阻塞 UI）：定时探测服务器维持离线资格。
/// - 在线认可 → 重新获取认证、续期凭据（Reset 约定时间），间隔翻倍；
/// - 服务器明确否决 → 清凭据、切回网页版；
/// - 失联 → 不算否决，约定时间内保持 APP 端，超时才切断，间隔复位 60000ms。
/// 起步 60000ms；首次探测前先休眠一个起步间隔，之后按健康度退避/复位。
fn spawn_heartbeat(app: AppHandle, s: Settings) {
    if HEARTBEAT_RUNNING.swap(true, Ordering::SeqCst) {
        return; // 已有一条心跳在跑
    }
    std::thread::spawn(move || {
        let mut interval_ms = HEARTBEAT_BASE_MS;
        let mut last_terminal_id: Option<String> = None;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));

            let now = a11::util::datetime_i64();
            let grant = OfflineGrant::load();
            // 一次握手拿到三态：失联(Err) / 被否(Ok 但 !approved) / 认可(Ok 且 approved)。
            // 认可时把结论带出来供续期复用，避免第二次握手。
            let probe_result = Bridge::new(&s.server_url, s.trust_self_signed)
                .and_then(|b| b.verify_device(&local_terminal().client_msg()));
            let approved: Option<DeviceVerdict> = match &probe_result {
                Ok(v) if v.approved => Some(v.clone()),
                Ok(v) => {
                    eprintln!("[a11] 心跳：设备未认可（status={}）", v.status);
                    None
                }
                Err(e) => {
                    eprintln!("[a11] 心跳失联（不切断）：{e}");
                    None
                }
            };
            let probe = match (&probe_result, &approved) {
                (_, Some(_)) => Probe::Approved,
                (Ok(_), None) => Probe::Denied,
                (Err(_), None) => Probe::Offline,
            };
            let action = decide_beat(grant.as_ref(), probe, &s.server_url, now);
            // 仅 confirmed、非 review、允许离线且终端 id 未变算「正常」：间隔翻倍；
            // 失联 / 被否 / 待核实 / 终端变更立刻复位 60000ms 高频探测。
            let healthy = match &approved {
                Some(v) => {
                    let same_terminal = last_terminal_id
                        .as_deref()
                        .map_or(true, |id| id == v.terminal_id);
                    last_terminal_id = Some(v.terminal_id.clone());
                    !v.review && v.offline_allowed && same_terminal
                }
                None => false,
            };
            interval_ms = next_heartbeat_interval(interval_ms, healthy, s.offline_valid_days);
            eprintln!(
                "[a11] 心跳下次间隔 {}ms（healthy={}）",
                interval_ms, healthy
            );
            match action {
                BeatAction::Keep => {}
                BeatAction::Renew => {
                    // 在线重新获取认证：用刚拿到的结论续期，重置约定时间。
                    if let Some(v) = approved {
                        persist_device_id(&v);
                        let g = OfflineGrant::issue(
                            &v,
                            &s.server_url,
                            days_to_ms(s.offline_valid_days),
                            now,
                        );
                        if let Err(e) = g.save() {
                            eprintln!("[a11] 心跳续期失败：{e}");
                        }
                        app.state::<AppRuntime>().set_verdict(v);
                    }
                }
                BeatAction::Cut => {
                    eprintln!("[a11] 心跳切断：设备被否或凭据超时，退回网页版");
                    OfflineGrant::clear();
                    app.state::<AppRuntime>().clear_verdict();
                    let app2 = app.clone();
                    let s2 = s.clone();
                    spawn_window_build("心跳切断 → 退回网页版", move || enter_web_mode(&app2, &s2));
                    HEARTBEAT_RUNNING.store(false, Ordering::SeqCst);
                    return;
                }
            }
        }
    });
}

/// 退回网页版：先关内部页，再开外链壳（顺序避免把两个主窗都关掉误判退出）。
fn enter_web_mode(app: &AppHandle, s: &Settings) {
    if let Some(w) = app.get_webview_window("internal") {
        let _ = w.close();
    }
    if let Err(e) = open_main_url(app, s) {
        eprintln!("[a11] 退回网页版失败：{e}");
    }
}

/// 设置页 JS 加载完成后的回报标记，用于判定设置窗是否真渲染（非白屏）。
static SETTINGS_RENDERED: AtomicBool = AtomicBool::new(false);

/// 打开（或聚焦）设置窗口：本地页面 `dist/settings/index.html`。
/// 设置窗同样可能出现「窗口框架在、WebView2 渲染进程未起」的白屏（见 health.rs #7），
/// 故建窗后挂渲染回报检测，超时自动关窗重建。
fn open_settings_window(app: &AppHandle) {
    health::log("open_settings_window 进入");
    if let Some(w) = app.get_webview_window("settings") {
        health::log("open_settings_window 命中已有窗口，show/focus");
        let _ = w.show();
        let _ = w.set_focus();
        if !SETTINGS_RENDERED.load(Ordering::SeqCst) {
            spawn_settings_watch(app.clone(), 2);
        }
        return;
    }
    let a = app.clone();
    spawn_window_build("打开设置窗", move || build_settings_window(&a, 2));
}

fn build_settings_window(app: &AppHandle, rebuild_left: usize) {
    health::log("build_settings_window 开始建窗");
    SETTINGS_RENDERED.store(false, Ordering::SeqCst);
    let mut builder = WebviewWindowBuilder::new(
        app,
        "settings",
        WebviewUrl::App("settings/index.html".into()),
    )
    .title("A11 · 设置")
    .inner_size(480.0, 565.0)
    .resizable(false);
    if Settings::load().trust_self_signed {
        builder = builder.additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --ignore-certificate-errors --no-sandbox",
        );
    }
    match builder.build() {
        Ok(w) => {
            health::log(&format!(
                "设置窗已建：{}",
                w.url().map(|u| u.to_string()).unwrap_or_default()
            ));
            spawn_settings_watch(app.clone(), rebuild_left);
        }
        Err(e) => health::log(&format!("设置窗创建失败：{e}")),
    }
}

fn spawn_settings_watch(app: AppHandle, rebuild_left: usize) {
    std::thread::spawn(move || {
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            if SETTINGS_RENDERED.load(Ordering::SeqCst) {
                return;
            }
        }
        if rebuild_left == 0 {
            health::log("设置窗连续重建仍白屏，请改用主界面菜单的「设置」弹窗");
            return;
        }
        health::log("设置窗 4.5s 未渲染，关闭重建");
        let app2 = app.clone();
        let left = rebuild_left - 1;
        let _ = app.run_on_main_thread(move || {
            SELF_HEALING.store(true, Ordering::SeqCst);
            if let Some(w) = app2.get_webview_window("settings") {
                let _ = w.close();
            }
            spawn_window_build("设置窗自愈重建", move || {
                build_settings_window(&app2, left);
                SELF_HEALING.store(false, Ordering::SeqCst);
            });
        });
    });
}

/// 打开（或聚焦）Markdown 编辑器窗口：本地页面 dist/md/index.html。
/// 与设置窗一样是独立工具窗，不属于两态主窗，关闭它不影响退出判定。
fn open_md_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("md") {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(app, "md", WebviewUrl::App("md/index.html".into()))
        .title("A11 · Markdown 编辑器")
        .inner_size(1024.0, 720.0)
        .min_inner_size(720.0, 480.0)
        .build();
}

#[tauri::command]
fn open_markdown(app: AppHandle) -> Result<(), String> {
    spawn_window_build("打开 Markdown 编辑器", move || open_md_window(&app));
    Ok(())
}

// ---- Markdown 编辑器命令：全部委托 md 模块，Rust 原生渲染与文件读写 ----

#[tauri::command]
fn md_render(src: String) -> md::Rendered {
    md::render_markdown(&src)
}

#[tauri::command]
fn md_open() -> Result<Option<md::OpenedDoc>, String> {
    md::open_dialog()
}

#[tauri::command]
fn md_save(path: String, content: String) -> Result<(), String> {
    md::save_to(&path, &content)
}

#[tauri::command]
fn md_save_as(content: String, default_name: String) -> Result<Option<String>, String> {
    md::save_as_dialog(&content, &default_name)
}

#[tauri::command]
fn md_file_name(path: String) -> String {
    md::file_name_of(&path)
}

// ---- 内容本地库命令：接收盘古定向下发的人事 / IT 内容 ----

#[tauri::command]
fn content_cursor(resource_id: i64) -> Result<String, String> {
    content_db::cursor(resource_id)
}

#[tauri::command]
fn save_content_blocks(
    resource_id: i64,
    blocks: Vec<serde_json::Value>,
    cursor: String,
) -> Result<usize, String> {
    content_db::save_blocks(resource_id, &blocks, &cursor)
}

#[tauri::command]
fn load_content(resource_id: i64) -> Result<Vec<serde_json::Value>, String> {
    content_db::load_content(resource_id)
}

#[tauri::command]
fn content_stats() -> Result<serde_json::Value, String> {
    content_db::stats()
}

/// 托盘图标：蓝圆 + 小写 a，与 pangu/collector/server 的 a11 图标统一。
/// 与 scripts/gen_icons.py 用同一套 5x7 点阵，程序化生成免去 PNG 解码依赖。
fn solid_icon() -> Image<'static> {
    const SIZE: usize = 64;
    const A: [&str; 7] = [
        ".....", ".###.", "....#", ".####", "#...#", "#..##", ".##.#",
    ];
    let mut rgba = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = x as f64 + 0.5 - 32.0;
            let dy = y as f64 + 0.5 - 32.0;
            let in_circle = dx * dx + dy * dy <= 29.4 * 29.4;
            // 字模缩放：5*6=30 宽、7*5=35 高，居中
            let lx = x as i32 - (SIZE as i32 - 30) / 2;
            let ly = y as i32 - (SIZE as i32 - 35) / 2;
            let is_letter = lx >= 0
                && ly >= 0
                && lx < 30
                && ly < 35
                && A.as_slice()[ly as usize / 5].as_bytes()[(lx / 6) as usize] == b'#';
            if in_circle {
                if is_letter {
                    rgba.extend_from_slice(&[255, 255, 255, 255]); // 白字
                } else {
                    rgba.extend_from_slice(&[25, 118, 210, 255]); // 蓝底 #1976D2
                }
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    Image::new_owned(rgba, SIZE as u32, SIZE as u32)
}

// ============ Tauri 命令（设置页通过 invoke 调用） ============

#[tauri::command]
fn load_settings() -> Settings {
    Settings::load()
}

/// 保存设置并立即连接：旧凭据作废（地址/约定时间可能变了），回网页版重新握手取资格。
#[tauri::command]
fn save_settings(
    app: AppHandle,
    server_url: String,
    trust_self_signed: bool,
    offline_valid_days: Option<i64>,
) -> Result<(), String> {
    let url = normalize_url(&server_url)?;
    let settings = Settings {
        server_url: url,
        trust_self_signed,
        offline_valid_days: offline_valid_days
            .unwrap_or(DEFAULT_VALID_DAYS)
            .max(1),
        semantic_model: Settings::load().semantic_model,
    };
    settings.save()?;
    // 配置变了：旧凭据与新地址/约定时间不再匹配，清掉并回网页版重新取认证。
    OfflineGrant::clear();
    app.state::<AppRuntime>().clear_verdict();
    // 同步 Tauri 命令里直接建主窗会在主线程卡死 WebView2，故整段切窗走后台线程；
    // 本命令立即返回，设置窗的 invoke 不会悬着。
    spawn_window_build("保存并连接 → 外链主窗", move || {
        SELF_HEALING.store(true, Ordering::SeqCst);
        for label in ["internal", "main"] {
            if let Some(w) = app.get_webview_window(label) {
                let _ = w.close();
            }
        }
        let opened = open_main(&app);
        SELF_HEALING.store(false, Ordering::SeqCst);
        if let Err(e) = opened {
            eprintln!("[a11] 保存并连接打开主窗失败：{e}");
            health::log(&format!("保存并连接打开主窗失败：{e}"));
            return; // 保留设置窗，便于改地址重试
        }
        spawn_health_watch(app.clone(), "main".into());
        spawn_device_check(app.clone(), settings);
        if let Some(w) = app.get_webview_window("settings") {
            let _ = w.close();
        }
    });
    Ok(())
}

#[tauri::command]
fn open_settings(app: AppHandle) -> Result<(), String> {
    // open_settings_window 内部已把建窗派到后台线程，主线程命令立即返回。
    open_settings_window(&app);
    Ok(())
}

/// 设置页 JS 就绪回报（供白屏自愈判定）。
#[tauri::command]
fn settings_ready() {
    if !SETTINGS_RENDERED.swap(true, Ordering::SeqCst) {
        health::log("设置页渲染就绪");
    }
}

// ---- 工具列「设备大模型聊天」插件（本机 127.0.0.1 回环，不上A11服务） ----

#[tauri::command]
fn llm_status() -> llm::LlmStatus {
    llm::status()
}

#[tauri::command]
fn llm_history(
    user_id: Option<i64>,
    service_res_id: Option<i64>,
) -> Result<Vec<llm::LlmMessage>, String> {
    let res = service_res_id.or_else(llm::local_service_res_id).unwrap_or(0);
    llm::history(user_id.unwrap_or(0), res, 100)
}

#[tauri::command]
fn llm_chat(user_id: Option<i64>, content: String) -> Result<llm::LlmMessage, String> {
    llm::chat(user_id, &content)
}

#[tauri::command]
fn llm_stop() -> llm::LlmStatus {
    llm::stop_service();
    llm::status()
}

/// 设置窗读取当前语义模型插件（无插件文件时回显默认 Qwen3 1.7B，不擅自写盘）。
#[tauri::command]
fn load_semantic_plugin() -> Result<a11::semantic_model::SemanticPluginView, String> {
    let dir = exe_dir()?;
    match a11::semantic_model::load_plugin(&dir)? {
        Some(view) => Ok(view),
        None => {
            let spec = a11::semantic_model::model_spec(a11::semantic_model::DEFAULT_SEMANTIC_MODEL)
                .expect("默认语义模型必存在");
            Ok(a11::semantic_model::SemanticPluginView {
                type_id: a11::semantic_model::RESOURCE_TYPE_LLM,
                code: a11::semantic_model::LOCAL_LLM_CODE.to_string(),
                name: a11::semantic_model::LOCAL_LLM_NAME.to_string(),
                model_code: spec.code.to_string(),
                model_name: spec.name.to_string(),
                saved_at: 0,
            })
        }
    }
}

/// 本机大模型选项已上报标记（登录 ready 后自动补报一次，服务重建后列值自动补齐）。
static LLM_OPTION_REPORTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 设置窗/面板读取当前避让策略：直接探 127.0.0.1:42025（不依赖登录态）。
#[tauri::command]
fn llm_policy() -> serde_json::Value {
    serde_json::json!({ "yielded": llm::yielded() })
}

/// 按本机运行态上报中心库 `terminals.llm_option`：
/// 42025 可达（本机避让）= 锚点 5；否则有插件配置 = 锚点 6、无配置 = `0`。
fn report_local_llm_option(app: &AppHandle) {
    let option = if llm::yielded() {
        a11::model::RESOURCE_ID_SERVER_LLM.as_i64().to_string()
    } else {
        let configured = exe_dir()
            .ok()
            .and_then(|d| a11::semantic_model::load_plugin(&d).ok().flatten())
            .is_some();
        if configured {
            a11::model::RESOURCE_ID_LOCAL_LLM.as_i64().to_string()
        } else {
            "0".to_string()
        }
    };
    let body = serde_json::json!({"cmd":"report_llm_option","option":option}).to_string();
    if let Err(e) = app.state::<AppRuntime>().with_bridge(|b| b.cmd(&body)) {
        eprintln!("[a11] 上报本机大模型选项失败（不影响本机配置）：{e}");
    }
}

/// 语义模型单选：选一个即把该模型保存为本机插件，并上报中心库 `llm_option`。
#[tauri::command]
fn save_semantic_plugin(
    model: String,
    app: AppHandle,
) -> Result<a11::semantic_model::SemanticPluginView, String> {
    let dir = exe_dir()?;
    let view = a11::semantic_model::save_plugin(&dir, &model)?;
    health::log(&format!("语义模型插件已保存：{}（{}）", view.model_name, view.model_code));
    report_local_llm_option(&app);
    Ok(view)
}

/// 大模型按钮下「设备」组的数据源：中心库已配置大模型的设备清单 + 本机避让态。
#[tauri::command]
fn llm_devices(app: AppHandle) -> Result<serde_json::Value, String> {
    let raw = app
        .state::<AppRuntime>()
        .with_bridge(|b| b.cmd(r#"{"cmd":"list_llm_devices"}"#))?;
    let json: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("服务器响应格式错误：{e}"))?;
    if json.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return Err(json
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("读取大模型设备清单失败")
            .to_string());
    }
    let evt = json["responses"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["evt"] == "llm_devices"));
    let devices = evt
        .and_then(|r| r.get("devices"))
        .cloned()
        .unwrap_or(serde_json::Value::Array(Vec::new()));
    let yielded = llm::yielded();
    Ok(serde_json::json!({
        "devices": devices,
        "yielded": yielded,
    }))
}

fn exe_dir() -> Result<std::path::PathBuf, String> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .ok_or_else(|| "无法定位程序目录".to_string())
}

/// 设置窗「检测网络」：只探服务器主机端口是否可达，不改配置、不写凭据。
#[tauri::command]
async fn probe_server(host: String, port: u16) -> Result<String, String> {
    let addr = format!("{host}:{port}");
    let start = std::time::Instant::now();
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::TcpStream::connect(addr.clone()),
    )
    .await;
    let ms = start.elapsed().as_millis();
    match res {
        Ok(Ok(_)) => Ok(format!("网络可达：{addr}（{ms} ms）")),
        Ok(Err(e)) => Err(format!("无法连接 {addr}：{e}（检查地址、端口与防火墙）")),
        Err(_) => Err(format!("连接 {addr} 超时（3 秒）：检查服务器是否开机与目标端口")),
    }
}

/// 本机设备指纹（采集核心在 a11-terminal）：供桌面暗线 terminal_hello 上报使用。
#[tauri::command]
fn terminal_fingerprint() -> CollectedData {
    local_terminal().clone()
}

/// 查询当前设备验证结论（前端内部页面启动时确认自己是否越过分水岭）。
#[tauri::command]
fn device_verdict(app: AppHandle) -> Option<DeviceVerdict> {
    app.state::<AppRuntime>().verdict()
}

/// 手动重新获取认证（IT 处置后重试）：认可则签发/续期凭据并进 APP 端，被否则切断。
#[tauri::command]
fn recheck_device(app: AppHandle) -> Result<Option<DeviceVerdict>, String> {
    let s = Settings::load();
    if s.server_url.is_empty() {
        return Err("尚未设置服务器地址".to_string());
    }
    let bridge = Bridge::new(&s.server_url, s.trust_self_signed)?;
    let verdict = bridge.verify_device(&local_terminal().client_msg())?;
    if !verdict.approved {
        // 明确被否：切断离线模式。
        OfflineGrant::clear();
        app.state::<AppRuntime>().clear_verdict();
        let app2 = app.clone();
        let s2 = s.clone();
        spawn_window_build("设备被否 → 退回网页版", move || enter_web_mode(&app2, &s2));
        return Ok(Some(verdict));
    }
    // 认可：续期凭据，装桥/结论，进 APP 端。
    let now = a11::util::datetime_i64();
    let g = OfflineGrant::issue(&verdict, &s.server_url, days_to_ms(s.offline_valid_days), now);
    g.save()?;
    grant_ready(&app, bridge, verdict.clone(), s);
    Ok(Some(verdict))
}

// ---- 代码端通讯（内部页面经此转发，外链壳不走这里） ----

/// 前端 invoke 的代码端通道：body 为 ClientMsg JSON 字符串，原样转发。
/// 响应若含 `ready`（login/resume 成功），顺手把通讯录快照落到本地副本库，
/// 供断网时离线查看。缓存失败只记日志，绝不影响在线响应。
#[tauri::command]
fn bridge_cmd(body: String, app: AppHandle) -> Result<String, String> {
    // 服务号会话的推理耗时可能超过通用桥 6s 超时，单独走长超时通道。
    let svc_wire = a11::util::to_wire(a11::model::resource::RESOURCE_ID_SERVER_LLM.as_i64());
    let is_service_llm = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .map(|v| {
            v.get("cmd").and_then(|c| c.as_str()) == Some("send_message")
                && v.get("conv_id").and_then(|c| c.as_str()) == Some(svc_wire.as_str())
        })
        .unwrap_or(false);
    let raw = app.state::<AppRuntime>().with_bridge(|b| {
        if is_service_llm {
            b.cmd_long(&body, 240)
        } else {
            b.cmd(&body)
        }
    })?;
    if is_service_llm {
        cache_service_llm_memory(&raw, &svc_wire);
    }
    let s = Settings::load();
    if let Err(e) = cache_ready_if_any(&raw, &s.server_url) {
        eprintln!("[a11] 通讯录本地缓存失败（不影响在线）：{e}");
    }
    // 登录 ready 后补报一次本机大模型选项：服务重建/换新库时自动把 11 号设备的列补齐。
    if raw.contains("\"evt\":\"ready\"")
        && !LLM_OPTION_REPORTED.swap(true, std::sync::atomic::Ordering::Relaxed)
    {
        report_local_llm_option(&app);
    }
    Ok(raw)
}

/// 服务号会话走标准聊天通道；把返回的提问/答复镜像到客户端本机记忆库，
/// 保持「记忆归客户端」的定调（服务端只有流程单，不建模型记忆库）。
fn cache_service_llm_memory(raw: &str, svc_wire: &str) {
    let json: serde_json::Value = match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(v) if v.get("ok").and_then(|b| b.as_bool()) == Some(true) => v,
        _ => return,
    };
    let res_id = a11::model::resource::RESOURCE_ID_SERVER_LLM.as_i64();
    let model = a11::semantic_model::SERVER_LLM_MODEL_CODE;
    let mut me_wire: Option<String> = None;
    let mut me_uid: i64 = 0;
    for r in json["responses"].as_array().into_iter().flatten() {
        if r.get("evt").and_then(|v| v.as_str()) != Some("message") {
            continue;
        }
        let m = &r["message"];
        if m.get("conv_id").and_then(|v| v.as_str()) != Some(svc_wire) {
            continue;
        }
        let sender = m.get("sender_id").and_then(|v| v.as_str()).unwrap_or("");
        let content = m.get("content").and_then(|v| v.as_str()).unwrap_or("");
        if content.trim().is_empty() {
            continue;
        }
        let role = if me_wire.as_deref() == Some(sender) {
            "assistant"
        } else {
            me_wire = Some(sender.to_string());
            me_uid = a11::util::to_raw(sender).unwrap_or(0);
            "user"
        };
        if me_uid == 0 {
            continue;
        }
        if let Err(e) = llm::append_message(me_uid, res_id, model, role, content) {
            eprintln!("[a11] 服务号会话本地记忆落库失败（不影响聊天）：{e}");
        }
    }
}

/// 从响应串嗅探 ready 并落本地副本；无 ready 是 no-op。
fn cache_ready_if_any(raw: &str, server_url: &str) -> Result<(), String> {
    if contacts_db::cache_response(raw, server_url)? {
        eprintln!("[a11] 通讯录已同步到本地副本库");
    }
    Ok(())
}

/// 断网时前端回退：读本地通讯录副本，还原成 ready 响应串。
/// 无副本 / 换过服务器 / 库损坏都返回 Err，前端据此留在登录页。
#[tauri::command]
fn offline_ready() -> Result<String, String> {
    let s = Settings::load();
    if s.server_url.is_empty() {
        return Err("尚未设置服务器地址".to_string());
    }
    let path = contacts_db::path()?;
    if !path.exists() {
        return Err("本地无通讯录副本（需在线登录一次）".to_string());
    }
    let conn = a11::rusqlite::Connection::open(&path).map_err(|e| e.to_string())?;
    match contacts_db::load(&conn, &s.server_url).map_err(|e| e.to_string())? {
        Some(snap) => Ok(contacts_db::to_ready_json(&snap)),
        None => Err("本地副本与当前服务器不匹配，请在线重新登录".to_string()),
    }
}

/// 前端 takeEvents 的代码端通道：返回 /api/events 的 JSON 字符串。
#[tauri::command]
fn bridge_events(app: AppHandle) -> Result<String, String> {
    app.state::<AppRuntime>().with_bridge(|b| b.events())
}

// ---- 资源类型插件（A11 客户端按 resource_types.id 装载，内置 kind 无插件） ----

/// 刷新资源类型清单：从A11服务拉取，存进插件宿主，返回已装载插件列表。
/// 资源类型是数据（id 即插件号），内置 IdKind 不在此清单、无插件。
#[tauri::command]
fn refresh_resource_types(app: AppHandle) -> Result<Vec<plugin::LoadedPluginView>, String> {
    let rt = app.state::<AppRuntime>();
    let types = rt.with_bridge(|b| b.list_resource_types())?;
    rt.plugin_host().set_types(types);

    // J1：登录后随资源类型刷新自动跑一次插件两阶段同步。
    // 失败不阻断——同步函数内部把失败插件标 stale，这里只记录、不影响清单返回。
    sync_plugins_once(&rt);

    Ok(rt.plugin_host().loaded_plugins())
}

/// 跑一次插件同步：拉A11服务差量包 → spawn 外挂 → Prepare/Activate → 存状态 → 关外挂。
///
/// 完全不抛错（决策 3A：不阻断登录）；任一步失败由 plugin_sync 标 stale。
fn sync_plugins_once(rt: &AppRuntime) {
    let local = rt.plugin_host().plugin_status().into_iter()
        .filter(|s| !s.stale)
        .map(|s| a11_plugin::PluginVersion {
            type_id: s.type_id,
            version: s.version,
        })
        .collect();
    let packages = match rt.with_bridge(|b| b.pull_plugin_packages(local)) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[a11] 拉取插件包失败（不阻断）：{e}");
            return;
        }
    };
    if packages.is_empty() {
        return;
    }

    // 与 IPC 导出共用同一路径真源（A11_IT_OWNER_EXE → IT 资源目录 → 当前 exe 同级）。
    let exe_path = it_flow::it_owner_exe_path();
    let model_dir = exe_path
        .parent()
        .and_then(|d| {
            let local = d.join("model");
            if local.is_dir() {
                Some(local)
            } else {
                std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|x| x.join("model")))
            }
        })
        .unwrap_or_else(|| std::path::PathBuf::from("model"));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let exe_str = exe_path.to_string_lossy().to_string();
    let model_str = model_dir.to_string_lossy().to_string();

    let status = plugin_sync::sync_all(&exe_str, &model_str, packages, now);
    if !status.is_empty() {
        rt.plugin_host().set_status(status);
    }
}

/// 查询插件同步状态（只读，不联网）。
#[tauri::command]
fn plugin_status(app: AppHandle) -> Vec<plugin_sync::PluginStatusView> {
    app.state::<AppRuntime>().plugin_host().plugin_status()
}

/// 读取资源 id 目录下的插件图标（统一文件名 icon.svg）。
/// 只在本机文件存在时返回内容；不存在返回 None —— 前端「有就显示、没有就不显示」。
/// 这是本地命令，不走A11服务桥；HR id=3 / IT id=4 十进制目录由前端按锚点传入。
#[tauri::command]
fn plugin_icon(resource_id: i64) -> Option<String> {
    it_flow::plugin_icon(resource_id)
}

/// 查询当前已装载的插件（不联网，读本地清单快照）。
#[tauri::command]
fn loaded_plugins(app: AppHandle) -> Result<Vec<plugin::LoadedPluginView>, String> {
    Ok(app.state::<AppRuntime>().plugin_host().loaded_plugins())
}

/// 查询资源类型清单本身（不联网，读本地快照）。内置 IdKind 不在此清单。
#[tauri::command]
fn resource_type_list(app: AppHandle) -> Result<Vec<a11::model::ResourceTypeView>, String> {
    Ok(app.state::<AppRuntime>().plugin_host().resource_types())
}

// ---- 人事增量：编辑动作暂存 → 点保存压缩上传 ----

/// 暂存一条人事编辑动作（编辑时调用，不联网）。
/// op: 1 增 / 2 改 / 3 删 / 4 标记；resource 为资源 id 十进制串；fields 为整行 JSON 对象串。
#[tauri::command]
fn hr_stage_action(op: u8, resource: String, fields: String) -> Result<(), String> {
    hr_actions::stage(op, &resource, &fields)
}

/// 待上传动作数（前端显示"N 条未保存"）。
#[tauri::command]
fn hr_pending_count() -> Result<usize, String> {
    hr_actions::pending_count()
}

/// 点保存：把这段时间的所有编辑动作压缩成一条增量，经桥上传；成功后清空队列。
/// machine_guid 为空时回落本机 machine_guid（写权绑唯一设备 id）。
#[tauri::command]
fn hr_save(app: AppHandle, machine_guid: Option<String>) -> Result<usize, String> {
    let (block, count) = hr_actions::compress_pending()?;
    let did = machine_guid
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| local_terminal().machine_guid.to_wire());
    let body = serde_json::json!({
        "cmd": "push_hr_delta",
        "machine_guid": did,
        "delta": block,
    })
    .to_string();
    let raw = app.state::<AppRuntime>().with_bridge(|b| b.cmd(&body))?;
    let resp: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("上传响应格式错误：{e}"))?;
    if resp.get("ok") == Some(&serde_json::Value::Bool(false)) {
        let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("上传失败");
        return Err(err.to_string());
    }
    hr_actions::clear()?;
    Ok(count)
}

// ---- collector 流程：IT 编辑插件本地保存 → 点上传才发服务器 ----

/// 网页版编辑：把流程单解析成 24 列字段，交给第三列表单渲染（只读无副作用）。
#[tauri::command]
fn it_draft_load(flow: serde_json::Value) -> Result<serde_json::Value, String> {
    it_flow::load_draft(&flow)
}

/// 网页版保存：用表单字段覆盖草稿，写本机 24 列库 + 暂存 Delta（不上传）。
#[tauri::command]
fn it_draft_save(flow: serde_json::Value, fields: Vec<serde_json::Value>) -> Result<String, String> {
    it_flow::save_draft(&flow, &fields)
}

/// 品牌预判（只读）：一段原始「品牌及型号」串 → 标准品牌预选 + 拆出的型号 + 背景色档位。
/// 判例库与词典均在 a11-core 轻量实现，不加载模型。
#[tauri::command]
fn it_brand_preview(raw: String) -> Result<serde_json::Value, String> {
    it_flow::brand_preview(&raw)
}

/// CPU 型号简化预判（只读）：采集长串 → 简化建议 + 背景色档位。
#[tauri::command]
fn it_cpu_preview(raw: String) -> Result<serde_json::Value, String> {
    it_flow::cpu_preview(&raw)
}

/// GPU 型号简化预判（只读）：采集原始串 → 简化建议 + 背景色档位（采集层不碰）。
#[tauri::command]
fn it_gpu_preview(raw: String) -> Result<serde_json::Value, String> {
    it_flow::gpu_preview(&raw)
}

/// 操作系统预判（只读）：采集原文 → Win10/Win11 二选一建议 + 背景色档位。
#[tauri::command]
fn it_os_preview(raw: String) -> Result<serde_json::Value, String> {
    it_flow::os_preview(&raw)
}

/// 点"上传 Delta"：把插件暂存的增量经 ResolveFlow 发服务器（同一接口负责入链+关单）。
#[tauri::command]
fn it_flow_upload(app: AppHandle, flow_id: String, owner: String) -> Result<String, String> {
    let pending = it_flow::pending()?;
    let saved_id = pending
        .get("flow_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    if saved_id != flow_id {
        return Err(format!(
            "暂存的 Delta 属于流程 {saved_id}，与当前流程 {flow_id} 不一致"
        ));
    }
    let machine_guid = pending
        .get("machine_guid")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if machine_guid.trim().is_empty() {
        return Err("暂存 Delta 缺设备身份，无法上传".into());
    }
    let body = serde_json::json!({
        "cmd": "resolve_flow",
        "flow_id": flow_id,
        "machine_guid": machine_guid,
        "delta": pending.get("delta").cloned().unwrap_or(serde_json::Value::Null),
        "owner": owner,
    })
    .to_string();
    let raw = app.state::<AppRuntime>().with_bridge(|b| b.cmd(&body))?;
    let resp: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("上传响应格式错误：{e}"))?;
    if resp.get("ok") == Some(&serde_json::Value::Bool(false)) {
        let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("上传失败");
        return Err(err.to_string());
    }
    it_flow::clear_pending()?;
    Ok("Delta 已上传服务器，流程关单".to_string())
}

/// IT 本地库（a11_it.db）显示全部设备：只读列出全部 24 列展示值 + MAC/硬盘锚点。
#[tauri::command]
fn it_list_devices() -> Result<serde_json::Value, String> {
    it_flow::list_devices()
}

/// IT 本地库「导出信息设备」：按采集工具 21 列登记表格式写 xlsx（弹保存对话框）。
#[tauri::command]
fn it_export_devices_xlsx() -> Result<Option<String>, String> {
    it_flow::export_devices_xlsx()
}

/// 退出登录：内部页面走桥、外链壳注入 JS。
fn logout_via_main(app: &AppHandle) {
    // 内部页面：直接经桥发 logout，再让前端刷新回登录页。
    if app.get_webview_window("internal").is_some() {
        let ok = app.state::<AppRuntime>().with_bridge(|b| {
            b.cmd(r#"{"cmd":"logout"}"#).map(|_| ())
        });
        if ok.is_ok() {
            if let Some(w) = app.get_webview_window("internal") {
                let _ = w.eval("location.reload()");
            }
        }
        return;
    }
    // 外链壳：Tauri 命令用不了，注入 JS 走服务器网页的 /api/cmd。
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval(concat!(
            "fetch('/api/cmd',{method:'POST',headers:{'Content-Type':'application/json'},",
            "body:JSON.stringify({cmd:'logout'})}).then(()=>location.reload())"
        ));
    }
}

/// 关闭某个窗口时是否应真正退出进程（可单测的纯判定）。
///
/// - `main`（外链壳）/ `internal`（内部页）：只要还有任一主窗就不退出——
///   两态切换时会短暂共存，关掉其一不能误杀进程；两个都关了才退出；
/// - `settings`：仅当两个主窗都不存在（首次配置 / 未连接）时退出；
/// - 其它窗口：放行。
fn should_exit_on_close(label: &str, main_exists: bool, internal_exists: bool) -> bool {
    match label {
        // 关掉的窗口本身此刻仍算 exists，故判据是「另一个主窗是否还在」。
        "main" => !internal_exists,
        "internal" => !main_exists,
        "settings" => !main_exists && !internal_exists,
        _ => false,
    }
}

/// 单实例守卫（Windows 命名互斥体）：true = 本进程抢到唯一实例。
/// 句柄不主动关闭、随进程退出由系统释放；第二个实例会拿到 ERROR_ALREADY_EXISTS。
#[cfg(windows)]
fn acquire_single_instance() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    const NAME: &str = "Local\\A11_NVWA_SINGLE_INSTANCE";
    let wide: Vec<u16> = NAME.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, wide.as_ptr());
        if handle.is_null() {
            return true; // 创建失败不拦截，避免误挡正常启动
        }
        GetLastError() != ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn acquire_single_instance() -> bool { true }

fn main() {
    // 已有实例：静默退出（计划任务/自动拉起场景不会卡在弹窗上）
    if !acquire_single_instance() {
        return;
    }
    tauri::Builder::default()
        .manage(AppRuntime::new())
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            open_settings,
            settings_ready,
            probe_server,
            load_semantic_plugin,
            save_semantic_plugin,
            llm_devices,
            llm_policy,
            llm_status,
            llm_history,
            llm_chat,
            llm_stop,
            terminal_fingerprint,
            device_verdict,
            recheck_device,
            bridge_cmd,
            bridge_events,
            refresh_resource_types,
            loaded_plugins,
            plugin_status,
            plugin_icon,
            resource_type_list,
            offline_ready,
            hr_stage_action,
            hr_pending_count,
            hr_save,
            it_draft_load,
            it_draft_save,
            it_brand_preview,
            it_cpu_preview,
            it_gpu_preview,
            it_os_preview,
            it_flow_upload,
            it_list_devices,
            it_export_devices_xlsx,
            open_markdown,
            md_render,
            md_open,
            md_save,
            md_save_as,
            md_file_name,
            content_cursor,
            save_content_blocks,
            load_content,
            content_stats
        ])
        // 关闭窗口 = 真正退出，不留在托盘里当“幽灵进程”。
        // 外链壳 / 内部页两态切换时会短暂共存，关掉其一不误杀进程。
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // 自愈重建时关窗是内部行为，不触发退出。
                if SELF_HEALING.load(Ordering::SeqCst) {
                    return;
                }
                let app = window.app_handle();
                let main_exists = app.get_webview_window("main").is_some();
                let internal_exists = app.get_webview_window("internal").is_some();
                if should_exit_on_close(window.label(), main_exists, internal_exists) {
                    api.prevent_close();
                    llm::stop_service();
                    app.exit(0);
                }
            }
        })
        .setup(|app| {
            // 启动决策（用户定调，方向反过来）：
            // 有服务器地址时先看本地离线凭据——约定时间内直接起 APP 端（不等验证），
            // 超时 / 无凭据才开外链网页版，并后台握手争取离线资格。
            // 没地址进设置窗。指纹采集与握手都在后台线程，绝不占 setup/UI 路径。
            let settings = Settings::load();
            // 健康检测要盯的主窗口 label（P0 自愈）；建窗成功后记下，统一挂 watcher。
            // App 端与回落均失败时保持 None（不挂检测，交给托盘重试）。
            let mut watch_label: Option<String> = None;
            if settings.server_url.is_empty() {
                open_settings_window(app.handle());
                watch_label = Some("settings".into());
            } else {
                let now = a11::util::datetime_i64();
                let grant = OfflineGrant::load();
                match decide_start(grant.as_ref(), &settings.server_url, now) {
                    StartMode::App => {
                        // 约定时间内：直接用凭据起 APP 端，不碰服务器。
                        let g = grant.expect("App 模式必有有效凭据");
                        let runtime = app.state::<AppRuntime>();
                        if let Ok(bridge) = Bridge::new(&settings.server_url, settings.trust_self_signed) {
                            runtime.set_bridge(bridge);
                        }
                        runtime.set_verdict(g.to_verdict());
                        if let Err(e) = with_webview_retry("起 APP 端", || {
                            enter_internal_mode(app.handle())
                        }) {
                            eprintln!("[a11] 起 APP 端失败，回落网页版：{e}");
                            if let Err(e2) =
                                with_webview_retry("回落网页版", || open_main(app.handle()))
                            {
                                // 回落也失败：不要擅自切设置窗（用户本来在 APP 模式，
                                // 冷启动失败时切到设置页只会让人以为"界面坏了"）。
                                // with_webview_retry 已尽力，交给托盘"打开 A11"再试。
                                eprintln!("[a11] 回落网页版也失败：{e2}");
                                health::log("APP 端与回落网页版建窗均失败，等待托盘手动重试");
                            } else {
                                watch_label = Some("main".into());
                            }
                        } else {
                            watch_label = Some("internal".into());
                            spawn_heartbeat(app.handle().clone(), settings);
                        }
                    }
                    StartMode::Web => {
                        if let Err(e) = with_webview_retry("打开网页版", || open_main(app.handle())) {
                            eprintln!("[a11] 打开网页版失败：{e}");
                            open_settings_window(app.handle());
                            watch_label = Some("settings".into());
                        } else {
                            watch_label = Some("main".into());
                            // 过期 / 无凭据：后台握手取得在线认可后签发新凭据。
                            spawn_device_check(app.handle().clone(), settings);
                        }
                    }
                }
            }
            if let Some(label) = watch_label {
                health::log(&format!("启动建窗完成，挂健康检测：{label}"));
                spawn_health_watch(app.handle().clone(), label);
            }

            // 托盘：随时改服务器地址 / 重新打开 / 退出登录 / 退出程序
            let open_item =
                MenuItem::with_id(app, "open-main", "打开 A11", true, None::<&str>)?;
            let settings_item =
                MenuItem::with_id(app, "open-settings", "设置…", true, None::<&str>)?;
            let md_item =
                MenuItem::with_id(app, "open-md", "Markdown 编辑器…", true, None::<&str>)?;
            let logout_item =
                MenuItem::with_id(app, "logout", "退出登录", true, None::<&str>)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "退出 A11", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&open_item, &settings_item, &md_item, &logout_item, &quit_item],
            )?;
            TrayIconBuilder::with_id("a11-tray")
                .icon(solid_icon())
                .tooltip("A11")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open-main" => {
                        // 主窗始终唯一：已存在就只聚焦，不另起后台建窗（否则 APP 模式
                        // 下 internal 已在，open_main 只认 main 会多开一个外链网页窗）。
                        if focus_existing_main(app) {
                            health::log("托盘打开 A11：已有主窗，仅聚焦");
                        } else {
                            let a = app.clone();
                            spawn_window_build("托盘打开 A11", move || {
                                if let Err(e) = open_main(&a) {
                                    eprintln!("[a11] {e}");
                                }
                            });
                        }
                    }
                    "open-settings" => {
                        let a = app.clone();
                        spawn_window_build("托盘打开设置窗", move || open_settings_window(&a));
                    }
                    "open-md" => {
                        let a = app.clone();
                        spawn_window_build("托盘打开 Markdown 编辑器", move || open_md_window(&a));
                    }
                    "logout" => logout_via_main(app),
                    "quit" => {
                        llm::stop_service();
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("A11 启动失败");
}

#[cfg(test)]
mod tests {
    use super::{next_heartbeat_interval, should_exit_on_close, HEARTBEAT_BASE_MS};

    /// 外链壳是唯一主窗 → 点 X 退出。
    #[test]
    fn close_main_alone_exits() {
        assert!(should_exit_on_close("main", true, false));
    }

    /// 切内部页时两窗短暂共存，关外链壳不误杀。
    #[test]
    fn close_main_with_internal_keeps_running() {
        assert!(!should_exit_on_close("main", true, true));
    }

    /// 内部页是唯一主窗 → 点 X 退出。
    #[test]
    fn close_internal_alone_exits() {
        assert!(should_exit_on_close("internal", false, true));
    }

    /// 切换中共存时关内部页也不误杀。
    #[test]
    fn close_internal_with_main_keeps_running() {
        assert!(!should_exit_on_close("internal", true, true));
    }

    /// 设置窗 + 有主窗 → 放行（保存设置后关设置窗是正常操作）。
    #[test]
    fn close_settings_with_main_keeps_running() {
        assert!(!should_exit_on_close("settings", true, false));
        assert!(!should_exit_on_close("settings", false, true));
    }

    /// 设置窗 + 无任何主窗（首次配置 / 未连接）→ 退出。
    #[test]
    fn close_settings_without_main_exits() {
        assert!(should_exit_on_close("settings", false, false));
    }

    /// 未知窗口放行，不误伤。
    #[test]
    fn close_unknown_label_keeps_running() {
        assert!(!should_exit_on_close("other", true, false));
        assert!(!should_exit_on_close("other", false, false));
    }

    /// 正常心跳从 60000ms 起步逐次翻倍，封顶在离线凭据期限的一半（严格低于期限）。
    #[test]
    fn heartbeat_backoff_doubles_and_caps_below_grant() {
        let days = 7;
        let cap = 7 * 24 * 3600 * 1000 / 2;
        assert_eq!(next_heartbeat_interval(HEARTBEAT_BASE_MS, true, days), 120_000);
        assert_eq!(next_heartbeat_interval(120_000, true, days), 240_000);
        assert_eq!(next_heartbeat_interval(cap, true, days), cap);
        assert_eq!(next_heartbeat_interval(cap * 4, true, days), cap);
        assert!(cap < 7 * 24 * 3600 * 1000, "上限须严格小于离线凭据期限");
        // 凭据期限为 0 / 极短时也不把间隔压到起步值以下。
        assert_eq!(next_heartbeat_interval(HEARTBEAT_BASE_MS, true, 0), HEARTBEAT_BASE_MS);
    }

    /// 任何异常立刻复位到 60000ms。
    #[test]
    fn heartbeat_backoff_resets_on_abnormal() {
        assert_eq!(next_heartbeat_interval(3600_000, false, 7), HEARTBEAT_BASE_MS);
        assert_eq!(next_heartbeat_interval(HEARTBEAT_BASE_MS, false, 7), HEARTBEAT_BASE_MS);
    }
}
