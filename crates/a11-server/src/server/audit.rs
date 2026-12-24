//! 审计日志：把关键操作写入 a11_audit.log（文本）+ 资源调度中心 main.app_log（结构化）。
//!
//! 文本格式 `时间 | 事件 | 主体 | 详情` 保留给人工 grep 与旧阅读页；
//! 结构化行写入 `app_log`（level=AUDIT, source=audit），供管理口按列检索，
//! 解决「纯文本列单一」的问题。结构化记录的时间编码在 `app_log.id` 低 48 位
//! （领域 Id，kind=Log），文本侧仍用 `now()`；不记录密码明文、会话 token。
//!
//! 两条写路径彼此独立：库未注册（启动早期）或写入失败都不影响文本文件与审计主流程。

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

    /// 追加一条审计记录：文本文件 + 结构化库表。
    pub(crate) fn record(&self, event: &str, subject: &str, detail: &str) {
        let line = format!("{} | {} | {} | {}\n", now(), event, subject, detail);
        let mut file = self.file.lock().unwrap();
        if let Err(e) = file.write_all(line.as_bytes()).and_then(|_| file.flush()) {
            // 文本写失败时不再调 bootlog（它现在也入库），避免交叉持锁；结构化表仍会记录。
            println!("[警告] 审计日志写入失败: {e}");
        }
        drop(file);
        crate::bootlog::log_db("AUDIT", "audit", event, subject, detail);
    }
}
