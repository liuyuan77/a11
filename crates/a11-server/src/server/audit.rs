//! 审计日志：把关键操作以追加方式写入本地文件，便于事后追溯。
//!
//! 只用标准库（不引 tracing / log）：每行一条，格式
//! `时间 | 事件 | 主体 | 详情`。时间戳复用项目自有 `now()`（北京时间），
//! 文件句柄用 Mutex 保护，避免并发请求交错写入。
//!
//! 记录范围：登录成功/失败、登出、改角色、花名册导入、改密（第二批）。
//! 不记录密码明文、会话 token 等敏感值。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Arc, Mutex};

use crate::util::now;

#[derive(Clone)]
pub(crate) struct AuditLog {
    file: Arc<Mutex<File>>,
}

impl AuditLog {
    /// 打开（不存在则创建）审计日志文件；失败时返回错误，由调用方决定是否忽略。
    pub(crate) fn open(path: &str) -> std::io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(AuditLog { file: Arc::new(Mutex::new(file)) })
    }

    /// 追加一条审计记录。写失败只打印警告，不影响主流程。
    pub(crate) fn record(&self, event: &str, subject: &str, detail: &str) {
        let line = format!("{} | {} | {} | {}\n", now(), event, subject, detail);
        let mut file = self.file.lock().unwrap();
        if let Err(e) = file.write_all(line.as_bytes()).and_then(|_| file.flush()) {
            crate::bootlog::log_line(&format!("[警告] 审计日志写入失败: {e}"));
        }
    }
}
