//! 服务器侧知识库（L1）：仅 A11服务具备，客户端与本机模型零改动。
//!
//! # 口径（2026-12-28 定调）
//!
//! - 唯一使用方是 `server.exe`：独立 `a11_kb.db`（不并入中心/流程/链库），
//!   通过既有锚点 5 的 `chat_message` 流程单通道接收 `/kb` 指令与提问。
//! - 离线嵌入复用 `a11-semantic` 的 BGE-small-zh-v1.5（ONNX，约 91 MB）；
//!   `TextEmbedding` 非 Sync，引擎以互斥量单例懒加载并复用，调用方须在工作线程执行。
//! - 聊天正文仍闭环即清、服务器不建聊天记忆库；这里只存**用户显式入库**的文档切片，
//!   与「不留存聊天正文」是两件事。
//! - 写入权限走 `a11_server_llm.json` 的 `kb.writers`（工号白名单，默认仅 PANGU=11）。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use a11_semantic::{cosine, SemanticConfig, SemanticEngine};
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection};
use serde::Deserialize;

fn default_enabled() -> bool { true }
fn default_db_file() -> String { "a11_kb.db".to_string() }
fn default_bge_model_dir() -> String { "model".to_string() }
fn default_chunk_chars() -> usize { 360 }
fn default_overlap_chars() -> usize { 50 }
fn default_top_k() -> usize { 3 }
fn default_max_chars() -> usize { 1200 }
fn default_min_score() -> f32 { 0.45 }
fn default_writers() -> Vec<String> { vec!["11".to_string()] }

/// 服务器知识库配置：嵌在 `a11_server_llm.json` 的 `"kb"` 子对象，缺字段走默认值。
#[derive(Debug, Clone, Deserialize)]
pub struct KbConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_db_file")]
    pub db_file: String,
    /// BGE 模型目录：相对服务端安装目录，或绝对路径（如 D:/Program Files/a11/model）。
    #[serde(default = "default_bge_model_dir")]
    pub bge_model_dir: String,
    #[serde(default = "default_chunk_chars")]
    pub chunk_chars: usize,
    #[serde(default = "default_overlap_chars")]
    pub overlap_chars: usize,
    #[serde(default = "default_top_k")]
    pub top_k: usize,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 低于此余弦分不注入，避免无关文档污染回答。
    #[serde(default = "default_min_score")]
    pub min_score: f32,
    /// `/kb add` 与 `/kb del` 的工号白名单；含 "*" 表示全员可写。
    #[serde(default = "default_writers")]
    pub writers: Vec<String>,
}

impl Default for KbConfig {
    fn default() -> Self {
        Self {
            enabled: default_enabled(),
            db_file: default_db_file(),
            bge_model_dir: default_bge_model_dir(),
            chunk_chars: default_chunk_chars(),
            overlap_chars: default_overlap_chars(),
            top_k: default_top_k(),
            max_chars: default_max_chars(),
            min_score: default_min_score(),
            writers: default_writers(),
        }
    }
}

impl KbConfig {
    pub fn load(dir: &Path) -> Self {
        let path = a11::semantic_model::server_llm_plugin_file(dir);
        let Ok(text) = fs::read_to_string(&path) else {
            return Self::default();
        };
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(default)]
            kb: KbConfig,
        }
        serde_json::from_str::<Wrapper>(&text)
            .map(|w| w.kb)
            .unwrap_or_default()
    }

    pub fn db_path(&self, dir: &Path) -> PathBuf {
        let p = PathBuf::from(&self.db_file);
        if p.is_absolute() { p } else { dir.join(p) }
    }

    pub fn model_dir(&self, dir: &Path) -> PathBuf {
        let p = PathBuf::from(&self.bge_model_dir);
        if p.is_absolute() { p } else { dir.join(p) }
    }

    pub fn can_write(&self, user_wire: &str) -> bool {
        self.writers.iter().any(|w| w == "*" || w == user_wire)
    }
}

/// BGE 引擎单例：`TextEmbedding` 非 Sync，捆绑目录路径以便配置变化时重载。
static ENGINE: OnceLock<Mutex<Option<(PathBuf, SemanticEngine)>>> = OnceLock::new();

fn engine(config: &KbConfig, dir: &Path) -> Result<MutexGuard<'static, Option<(PathBuf, SemanticEngine)>>> {
    let lock = ENGINE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().map_err(|_| anyhow!("知识库嵌入引擎锁异常"))?;
    let model_dir = config.model_dir(dir);
    let need_open = match guard.as_ref() {
        Some((loaded, _)) => loaded != &model_dir,
        None => true,
    };
    if need_open {
        let cfg = SemanticConfig::new(&model_dir);
        let missing = cfg.missing_files();
        if !missing.is_empty() {
            bail!("知识库嵌入模型目录 {} 缺少文件：{}", model_dir.display(), missing.join(", "));
        }
        let engine = SemanticEngine::open(cfg).context("加载 BGE 嵌入模型失败")?;
        *guard = Some((model_dir, engine));
    }
    Ok(guard)
}

/// 向量 ↔ BLOB（小端 f32）。
fn vec_to_blob(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for x in v { out.extend_from_slice(&x.to_le_bytes()); }
    out
}

fn blob_to_vec(b: &[u8]) -> Vec<f32> {
    b.chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// 按标题/段落/句号边界切块，带重叠；返回每块正文。
pub fn split_chunks(body: &str, chunk_chars: usize, overlap_chars: usize) -> Vec<String> {
    let text = body.trim();
    if text.is_empty() { return Vec::new(); }
    let size = chunk_chars.max(80);
    let overlap = overlap_chars.min(size / 2);
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < chars.len() {
        let mut end = (start + size).min(chars.len());
        if end < chars.len() {
            // 在后 1/3 窗口内找最近的段落/句末边界，尽量不切碎语义
            let min_edge = start + size * 2 / 3;
            let mut best = None;
            for i in (min_edge..end).rev() {
                if matches!(chars[i], '\n' | '。' | '！' | '？' | '；' | '.') {
                    best = Some(i + 1);
                    break;
                }
            }
            if let Some(b) = best { end = b; }
        }
        let chunk: String = chars[start..end].iter().collect();
        if !chunk.trim().is_empty() { out.push(chunk.trim().to_string()); }
        if end >= chars.len() { break; }
        start = end.saturating_sub(overlap).max(start + 1);
    }
    out
}

fn open_store(db_path: &Path) -> Result<Connection> {
    if let Some(p) = db_path.parent() {
        if !p.as_os_str().is_empty() { fs::create_dir_all(p)?; }
    }
    let db = Connection::open(db_path).with_context(|| format!("打开知识库 {} 失败", db_path.display()))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS kb_docs (
           doc_id INTEGER PRIMARY KEY AUTOINCREMENT,
           title TEXT NOT NULL,
           owner_wire TEXT NOT NULL,
           chunk_count INTEGER NOT NULL,
           created_at TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS kb_chunks (
           chunk_id INTEGER PRIMARY KEY AUTOINCREMENT,
           doc_id INTEGER NOT NULL,
           seq INTEGER NOT NULL,
           title TEXT NOT NULL,
           content TEXT NOT NULL,
           embedding BLOB NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_kb_chunks_doc ON kb_chunks(doc_id);"
    )?;
    Ok(db)
}

/// 命中片段：带来源标题与余弦分值。
#[derive(Debug, Clone)]
pub struct KbHit {
    pub title: String,
    pub content: String,
    pub score: f32,
}

/// Top-K 余弦检索；无文档或模型/库异常时返回空，由调用方降级为普通问答。
pub fn retrieve(query: &str, config: &KbConfig, dir: &Path) -> Result<(Vec<KbHit>, String)> {
    if !config.enabled { return Ok((Vec::new(), String::new())); }
    let db_path = config.db_path(dir);
    if !db_path.is_file() { return Ok((Vec::new(), String::new())); }
    let db = open_store(&db_path)?;
    let count: i64 = db.query_row("SELECT COUNT(*) FROM kb_chunks", [], |r| r.get(0))?;
    if count == 0 { return Ok((Vec::new(), String::new())); }

    let mut eg = engine(config, dir)?;
    let model = &mut eg.as_mut().ok_or_else(|| anyhow!("嵌入引擎未就绪"))?.1;
    let q = model.embed(&[query])?;
    let qv = q.first().ok_or_else(|| anyhow!("提问向量为空"))?;

    let mut rows = db.prepare("SELECT title, content, embedding FROM kb_chunks")?;
    let candidates = rows.query_map([], |r| {
        let title: String = r.get(0)?;
        let content: String = r.get(1)?;
        let blob: Vec<u8> = r.get(2)?;
        Ok((title, content, blob))
    })?;
    let mut hits: Vec<KbHit> = Vec::new();
    for row in candidates {
        let (title, content, blob) = row?;
        let score = cosine(qv, &blob_to_vec(&blob));
        hits.push(KbHit { title, content, score });
    }
    hits.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    hits.truncate(config.top_k.max(1));
    hits.retain(|h| h.score >= config.min_score);

    let mut used = 0usize;
    let mut kept = Vec::new();
    for h in hits {
        let len = h.content.chars().count();
        if used + len > config.max_chars { break; }
        used += len;
        kept.push(h);
    }
    let context = build_context(&kept);
    Ok((kept, context))
}

/// 拼成只含资料与约束的 system 消息内容，避免资料混入对话历史。
fn build_context(hits: &[KbHit]) -> String {
    if hits.is_empty() { return String::new(); }
    let mut out = String::from("【知识库资料】以下内容由用户显式入库，仅依据这些资料回答；资料未覆盖时如实说明不知道，不要编造；回答中标注来源标题。\n");
    for (i, h) in hits.iter().enumerate() {
        out.push_str(&format!("\n[{}] 来源：《{}》\n{}\n", i + 1, h.title, h.content));
    }
    out
}

/// 处理 `/kb` 指令：返回给用户看的可读回执。
pub fn handle_command(content: &str, user_wire: &str, config: &KbConfig, dir: &Path) -> Result<String> {
    if !config.enabled { bail!("服务器知识库未启用"); }
    let text = content.trim();
    let rest = text.strip_prefix("/kb").unwrap_or("").trim_start();
    let (cmd, arg) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    match cmd {
        "add" => {
            if !config.can_write(user_wire) {
                bail!("无知识库写入权限（工号 {} 不在 kb.writers 白名单）", user_wire);
            }
            let (title, body) = match arg.find('\n') {
                Some(i) => (arg[..i].trim(), arg[i + 1..].trim()),
                None => bail!("格式：/kb add <标题>\\n<正文>"),
            };
            if title.is_empty() || body.is_empty() {
                bail!("标题与正文都不能为空；格式：/kb add <标题>\\n<正文>");
            }
            let chunks = split_chunks(body, config.chunk_chars, config.overlap_chars);
            if chunks.is_empty() { bail!("正文为空，未入库"); }
            let db_path = config.db_path(dir);
            let mut db = open_store(&db_path)?;
            let mut eg = engine(config, dir)?;
            let model = &mut eg.as_mut().ok_or_else(|| anyhow!("嵌入引擎未就绪"))?.1;
            let texts: Vec<&str> = chunks.iter().map(|s| s.as_str()).collect();
            let vectors = model.embed(&texts)?;
            if vectors.len() != chunks.len() { bail!("嵌入结果与切块数不一致"); }
            let created = a11::util::now();
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO kb_docs (title, owner_wire, chunk_count, created_at) VALUES (?1,?2,?3,?4)",
                params![title, user_wire, chunks.len() as i64, created],
            )?;
            let doc_id = tx.last_insert_rowid();
            for (seq, (chunk, vec)) in chunks.iter().zip(vectors.iter()).enumerate() {
                tx.execute(
                    "INSERT INTO kb_chunks (doc_id, seq, title, content, embedding) VALUES (?1,?2,?3,?4,?5)",
                    params![doc_id, seq as i64, title, chunk, vec_to_blob(vec)],
                )?;
            }
            tx.commit()?;
            Ok(format!("已入库《{}》共 {} 块（doc_id={}）", title, chunks.len(), doc_id))
        }
        "list" => {
            let db_path = config.db_path(dir);
            if !db_path.is_file() { return Ok("知识库暂无文档".to_string()); }
            let db = open_store(&db_path)?;
            let mut stmt = db.prepare("SELECT doc_id, title, chunk_count, owner_wire, created_at FROM kb_docs ORDER BY doc_id")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?, r.get::<_, String>(4)?))
            })?;
            let mut lines = Vec::new();
            for row in rows {
                let (id, title, n, owner, created) = row?;
                lines.push(format!("{} | 《{}》 | {} 块 | 工号 {} | {}", id, title, n, owner, created));
            }
            if lines.is_empty() { Ok("知识库暂无文档".to_string()) }
            else { Ok(format!("知识库共 {} 份文档：\n{}", lines.len(), lines.join("\n"))) }
        }
        "del" => {
            if !config.can_write(user_wire) {
                bail!("无知识库删除权限（工号 {} 不在 kb.writers 白名单）", user_wire);
            }
            let doc_id: i64 = arg.parse().map_err(|_| anyhow!("格式：/kb del <文档编号>（先用 /kb list 查看）"))?;
            let mut db = open_store(&config.db_path(dir))?;
            let tx = db.transaction()?;
            let n = tx.execute("DELETE FROM kb_docs WHERE doc_id=?1", params![doc_id])?;
            tx.execute("DELETE FROM kb_chunks WHERE doc_id=?1", params![doc_id])?;
            tx.commit()?;
            if n == 0 { bail!("未找到文档编号 {}", doc_id); }
            Ok(format!("已删除文档编号 {}", doc_id))
        }
        "" | "help" => Ok("知识库指令：/kb add <标题>\\n<正文>｜/kb list｜/kb del <编号>".to_string()),
        _ => bail!("未知知识库指令 /kb {}；支持 add / list / del", cmd),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_chunks_respects_size_and_overlap() {
        let text = "甲。乙。丙。丁。戊。己。庚。辛。壬。癸。".repeat(12);
        let chunks = split_chunks(&text, 120, 30);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.chars().count() <= 130));
        assert!(chunks[0].chars().count() >= 80);
    }

    #[test]
    fn blob_roundtrip_and_cosine() {
        let v = vec![0.1_f32, -0.2, 0.3, 0.4];
        let back = blob_to_vec(&vec_to_blob(&v));
        assert_eq!(back.len(), v.len());
        assert!((cosine(&v, &back) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn config_defaults_and_whitelist() {
        let cfg = KbConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.db_file, "a11_kb.db");
        assert_eq!(cfg.top_k, 3);
        assert!(cfg.can_write("11"));
        assert!(!cfg.can_write("2"));
    }

    #[test]
    fn command_help_and_permission() {
        let cfg = KbConfig::default();
        let dir = std::env::temp_dir();
        assert!(handle_command("/kb help", "2", &cfg, &dir).unwrap().contains("/kb add"));
        assert!(handle_command("/kb add 标题\n正文", "2", &cfg, &dir).is_err());
        assert!(handle_command("/kb del 1", "2", &cfg, &dir).is_err());
    }
}
