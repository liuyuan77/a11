//! 启动诊断日志（落盘）。
//!
//! GUI 子系统下没有控制台，原来的 `println!` / `eprintln!` 全部不可见，
//! 一旦启动失败（端口占用、库打不开、证书生成失败）用户只会看到"双击没反应"。
//! 这里把启动/关停/错误的关键信息追加写入 exe 同目录的 `server.log`，
//! 控制台构建下同时 `println!`，方便开发期调试。

use std::io::Write;
use std::sync::Mutex;

use crate::util::now;

/// 进程内串行化写日志，避免多处输出交错。
static LOG: Mutex<()> = Mutex::new(());

/// 日志文件路径：exe 同目录 `server.log`；取不到 exe 路径时退回当前目录。
fn log_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("server.log")))
        .unwrap_or_else(|| std::path::PathBuf::from("server.log"))
}

/// 追加一行带时间戳的日志；控制台构建下同时打印。写文件失败时静默，绝不影响主流程。
pub(crate) fn log_line(line: &str) {
    // debug/console 构建仍保留控制台输出；release GUI 子系统下这句不会显示，但无害。
    println!("{line}");
    let _guard = match LOG.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(), // 持有锁的线程 panic 时仍继续写
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = writeln!(f, "[{}] {line}", now());
        let _ = f.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_path_is_server_log() {
        let p = log_path();
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("server.log"));
    }
}
