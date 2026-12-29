//! 启动健康检测与自愈（针对 WebView2 渲染进程未起的白屏失败模式）。
//!
//! 背景（见《A11桌面.md》第二部分 · 二、问题台账 #7）：窗口框架建好、标题正常、Responding=True，
//! 但 `msedgewebview2.exe` 渲染子进程数为 0，页面全白。此时 `with_webview_retry`
//! 覆盖不到（建窗本身成功了），是唯一没有代码层防护的失败模式。
//!
//! 检测口径：**只数属于本进程的 WebView2 子孙进程**，不能数全局
//! （机器上可能有别的 WebView2 应用，会误判为健康）。按父子关系建表后从本 PID 向下遍历。
//!
//! 自愈：采样两次仍无渲染进程 → 由调用方关闭并重建窗口（最多 3 次）；
//! 全程写 `a11_lifecycle.log`，不再静默白屏。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// 生命周期日志：与 exe 同级的 a11_lifecycle.log（追加写，便于事后诊断）。
pub fn log(line: &str) {
    let path = lifecycle_log_path();
    let stamp = a11::util::datetime_iso(a11::util::datetime_i64());
    let text = format!("[{stamp}] {line}\n");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = f.write_all(text.as_bytes());
    }
    eprintln!("[a11-lifecycle] {line}");
}

fn lifecycle_log_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("a11_lifecycle.log")))
        .unwrap_or_else(|| PathBuf::from("a11_lifecycle.log"))
}

#[cfg(windows)]
mod win {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };

    /// (pid, parent_pid, exe_name_lowercase) 三元组快照。
    pub fn process_table() -> Vec<(u32, u32, String)> {
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snap == INVALID_HANDLE_VALUE {
                return Vec::new();
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
            let mut out = Vec::new();
            if Process32FirstW(snap, &mut entry) != 0 {
                loop {
                    let name: String = entry.szExeFile
                        .iter()
                        .take_while(|&&c| c != 0)
                        .map(|&c| char::from_u32(c as u32).unwrap_or('?'))
                        .collect::<String>()
                        .to_lowercase();
                    out.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
                    if Process32NextW(snap, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snap);
            out
        }
    }
}

/// 是否存在属于本进程（root_pid）的 WebView2 渲染子进程。
/// WebView2 进程树可能是多层（browser → renderer），故按父子关系向下遍历子孙。
pub fn has_webview_children(root_pid: u32) -> bool {
    #[cfg(windows)]
    {
        let table = win::process_table();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut is_webview: HashSet<u32> = HashSet::new();
        for (pid, parent, name) in table {
            children.entry(parent).or_default().push(pid);
            if name.contains("msedgewebview2") {
                is_webview.insert(pid);
            }
        }
        // 从本进程向下 BFS，遇到任一 WebView2 子孙即为健康。
        let mut queue = vec![root_pid];
        let mut seen: HashSet<u32> = HashSet::new();
        while let Some(p) = queue.pop() {
            if !seen.insert(p) {
                continue;
            }
            if is_webview.contains(&p) {
                return true;
            }
            if let Some(kids) = children.get(&p) {
                queue.extend(kids.iter().copied());
            }
        }
        false
    }
    #[cfg(not(windows))]
    {
        let _ = root_pid;
        true // 非 Windows 不做检测，避免误伤
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_webview_children_does_not_panic() {
        // 真机环境差异大，这里只保证调用安全；真值由集成验证覆盖。
        let _ = has_webview_children(std::process::id());
    }
}
