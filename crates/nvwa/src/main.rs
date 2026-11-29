//! nvwa：a11 的本地桌面套壳。
//!
//! # 定位
//!
//! 只做壳，不做业务：读本地设置里的服务器地址 → 用系统 WebView2 打开
//! 服务器吐出的完整网页前端（登录、改密、主界面 100% 复用，零打包零改动）
//! → 提供改地址的设置入口。服务器网址保存在 exe 同目录的
//! `nvwa_settings.json`，绿色便携，拷目录即迁移。
//!
//! # 复用方案
//!
//! - 主窗口直接 `WebviewUrl::External` 指向服务器地址，Cookie（HttpOnly +
//!   Secure）由 WebView2 管理，语义与普通浏览器一致；
//! - 自签证书（内网 HTTPS）可在设置中开启「信任自签证书」，
//!   通过 WebView2 启动参数 `--ignore-certificate-errors` 放行；
//! - 设置窗口是 nvwa 唯一的本地页面（dist/），其余全部来自服务器。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use a11_terminal::LocalTerminal;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::OnceLock;

/// 本机指纹只采集一次（PowerShell 有成本），壳与后续握手共用同一份结果。
static LOCAL_TERMINAL: OnceLock<LocalTerminal> = OnceLock::new();
fn local_terminal() -> &'static LocalTerminal {
    LOCAL_TERMINAL.get_or_init(a11_terminal::collect)
}

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder, WindowEvent};

/// 本地设置：服务器网址 + 自签证书信任开关。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    server_url: String,
    trust_self_signed: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { server_url: String::new(), trust_self_signed: true }
    }
}

impl Settings {
    /// 设置文件路径：与 exe 同目录（绿色便携）。
    fn path() -> Result<PathBuf, String> {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        Ok(exe
            .parent()
            .ok_or_else(|| "无法定位程序目录".to_string())?
            .join("nvwa_settings.json"))
    }

    fn load() -> Self {
        let Ok(path) = Self::path() else { return Self::default() };
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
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

/// 打开（或聚焦）主窗口：WebView 直连服务器，前端完全复用。
fn open_main(app: &AppHandle) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let s = Settings::load();
    if s.server_url.is_empty() {
        open_settings_window(app);
        return Ok(());
    }
    let url = Url::parse(&s.server_url)
        .map_err(|e| format!("设置的地址无效（{}）：{e}", s.server_url))?;
    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url))
        .title("nvwa · A11 综合通讯平台")
        .inner_size(1180.0, 780.0)
        .min_inner_size(900.0, 600.0);
    if s.trust_self_signed {
        // WebView2 启动参数放行自签证书；默认参数一并保留（关闭部分系统 UI 接管）
        builder = builder.additional_browser_args(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --ignore-certificate-errors",
        );
    }
    builder.build().map_err(|e| e.to_string())?;
    Ok(())
}

/// 打开（或聚焦）设置窗口：nvwa 唯一的本地页面。
fn open_settings_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let _ = WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("index.html".into()))
        .title("nvwa · 服务器设置")
        .inner_size(440.0, 320.0)
        .resizable(false)
        .build();
}

/// 托盘图标：蓝圆 + 小写 a，与 pangu/asset/server 的 a11 图标统一。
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

/// 保存设置并立即连接：打开主窗口、关闭设置窗口。
#[tauri::command]
fn save_settings(
    app: AppHandle,
    server_url: String,
    trust_self_signed: bool,
) -> Result<(), String> {
    let url = normalize_url(&server_url)?;
    let settings = Settings { server_url: url, trust_self_signed };
    settings.save()?;
    open_main(&app)?;
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.close();
    }
    Ok(())
}

#[tauri::command]
fn open_settings(app: AppHandle) -> Result<(), String> {
    open_settings_window(&app);
    Ok(())
}

/// 本机设备指纹（采集核心在 a11-terminal）：供桌面暗线 terminal_hello 上报使用。
#[tauri::command]
fn terminal_fingerprint() -> LocalTerminal {
    local_terminal().clone()
}

/// 退出登录：让主窗口页面自己调后端 logout，再刷新回登录页。
/// 主窗口是外部 URL（服务器网页），Tauri 命令用不了，所以注入 JS 走 /api/cmd。
fn logout_via_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.eval(concat!(
            "fetch('/api/cmd',{method:'POST',headers:{'Content-Type':'application/json'},",
            "body:JSON.stringify({cmd:'logout'})}).then(()=>location.reload())"
        ));
    }
}

/// 关闭某个窗口时是否应真正退出进程（可单测的纯判定）。
///
/// - `main`：主窗口关闭一律退出，避免登录后只隐藏成「幽灵进程」；
/// - `settings`：仅当没有主窗口（首次配置 / 未连接）时退出；
///   否则只是保存设置后关闭设置窗，放行；
/// - 其它窗口：放行。
fn should_exit_on_close(label: &str, main_exists: bool) -> bool {
    match label {
        "main" => true,
        "settings" => !main_exists,
        _ => false,
    }
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            load_settings,
            save_settings,
            open_settings,
            terminal_fingerprint
        ])
        // 关闭窗口 = 真正退出，不留在托盘里当“幽灵进程”。
        // - 主窗口（登录后的网页）：点 X 直接退出 nvwa；
        // - 设置窗口：仅当主窗口不存在（首次配置、未连接）时退出，
        //   否则是「保存设置后关闭设置窗口」，正常放行。
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let main_exists = app.get_webview_window("main").is_some();
                if should_exit_on_close(window.label(), main_exists) {
                    api.prevent_close();
                    app.exit(0);
                }
            }
        })
        .setup(|app| {
            // 启动即采集本机指纹（核心在 a11-terminal），后续 terminal_hello 直接复用。
            let fp = local_terminal();
            eprintln!(
                "[nvwa] 本机设备指纹：{}",
                if fp.machine_guid.is_empty() {
                    "无 MachineGuid，握手将回落 Terminal:0"
                } else {
                    "MachineGuid 已就绪"
                }
            );
            // 启动即按设置开窗：有地址连服务器，没地址先进设置
            let settings = Settings::load();
            if settings.server_url.is_empty() {
                open_settings_window(app.handle());
            } else if let Err(e) = open_main(app.handle()) {
                eprintln!("[nvwa] 打开主窗口失败：{e}");
                open_settings_window(app.handle());
            }

            // 托盘：随时改服务器地址 / 重新打开 / 退出登录 / 退出程序
            let open_item =
                MenuItem::with_id(app, "open-main", "打开 nvwa", true, None::<&str>)?;
            let settings_item =
                MenuItem::with_id(app, "open-settings", "服务器设置…", true, None::<&str>)?;
            let logout_item =
                MenuItem::with_id(app, "logout", "退出登录", true, None::<&str>)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "退出 nvwa", true, None::<&str>)?;
            let menu = Menu::with_items(
                app,
                &[&open_item, &settings_item, &logout_item, &quit_item],
            )?;
            TrayIconBuilder::with_id("nvwa-tray")
                .icon(solid_icon())
                .tooltip("nvwa · A11")
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open-main" => {
                        if let Err(e) = open_main(app) {
                            eprintln!("[nvwa] {e}");
                        }
                    }
                    "open-settings" => open_settings_window(app),
                    "logout" => logout_via_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .build(app)?;

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("nvwa 启动失败");
}

#[cfg(test)]
mod tests {
    use super::should_exit_on_close;

    /// 退出案例 1：主窗口点 X 必须退出（无论主窗口对象是否仍在枚举里）。
    #[test]
    fn close_main_always_exits() {
        assert!(should_exit_on_close("main", true));
        assert!(should_exit_on_close("main", false));
    }

    /// 退出案例 2：设置窗 + 主窗口存在 → 放行（保存设置后关设置窗是正常操作，不能误杀）。
    #[test]
    fn close_settings_with_main_keeps_running() {
        assert!(!should_exit_on_close("settings", true));
    }

    /// 退出案例 3：设置窗 + 无主窗口（首次配置 / 未连接）→ 退出。
    #[test]
    fn close_settings_without_main_exits() {
        assert!(should_exit_on_close("settings", false));
    }

    /// 退出案例 4：未知窗口放行，不误伤。
    #[test]
    fn close_unknown_label_keeps_running() {
        assert!(!should_exit_on_close("other", true));
        assert!(!should_exit_on_close("other", false));
    }
}
