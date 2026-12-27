//! 服务器文档（md）：网页版查看/编辑服务器保存的 .md 文件。
//!
//! 分工：网页版（偏手机浏览）只操作A11服务固定目录下的 md；PC 以A11桌面本地编辑器为主。
//! 存储目录 = exe 同目录 `server_md/`（绿色便携，与三库同处）。
//! 安全：所有命令要求已登录；文件名经白名单校验，杜绝 `..` / 路径分隔符 / 绝对路径穿越；
//! 写入为「写临时文件 + 原子改名」，避免中途失败留下半个文件。
//! 渲染复用 a11::md（与A11桌面本地编辑器同一套 XSS 清洗）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Result};

use a11::md::render_markdown;
use a11::model::{MdFileView, ServerMsg};

use crate::state::Session;

/// 文档目录名（exe 同目录）。
const DOC_DIR: &str = "server_md";

fn doc_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| anyhow!("无法定位程序目录：{e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| anyhow!("无法定位程序目录"))?
        .join(DOC_DIR);
    fs::create_dir_all(&dir).map_err(|e| anyhow!("创建文档目录失败：{e}"))?;
    Ok(dir)
}

/// 校验文件名：只接受 `名字.md`，禁止任何路径分隔符、`..`、控制字符、绝对路径。
/// 返回规范化后的文件名（原样），非法返回错误。
fn safe_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(anyhow!("文件名不能为空"));
    }
    if n.len() > 200 {
        return Err(anyhow!("文件名过长"));
    }
    if n.chars().any(|c| {
        c.is_control()
            || c == '/' || c == '\\'
            || c == ':' || c == '*' || c == '?' || c == '"' || c == '<' || c == '>' || c == '|'
    }) {
        return Err(anyhow!("文件名含非法字符"));
    }
    if n == "." || n == ".." || n.starts_with('.') {
        return Err(anyhow!("非法文件名"));
    }
    // 统一以 .md 结尾（大小写不敏感），缺省自动补全。
    let lower = n.to_ascii_lowercase();
    let name = if lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".txt") {
        n.to_string()
    } else {
        format!("{n}.md")
    };
    Ok(name)
}

/// 由文件名拼出绝对路径（已过 safe_name 校验，仍在目录下二次确认）。
fn path_in(dir: &Path, name: &str) -> Result<PathBuf> {
    let p = dir.join(name);
    // 双保险：解析后父目录必须等于 doc_dir。
    let parent = p.parent().ok_or_else(|| anyhow!("非法路径"))?;
    if parent != dir {
        return Err(anyhow!("非法路径"));
    }
    Ok(p)
}

fn require_login(session: &Arc<Session>) -> Result<String> {
    session.current_uid()
}

/// 列出 md 文件（按修改时间倒序）。
pub(crate) fn md_list(session: &Arc<Session>) -> Result<Vec<ServerMsg>> {
    require_login(session)?;
    let dir = doc_dir()?;
    let mut files = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| anyhow!("读取文档目录失败：{e}"))? {
        let entry = entry.map_err(|e| anyhow!("读取文档条目失败：{e}"))?;
        let ft = entry.file_type().map_err(|e| anyhow!("读取文件类型失败：{e}"))?;
        if !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".txt")) {
            continue;
        }
        let meta = entry.metadata().map_err(|e| anyhow!("读取文件信息失败：{e}"))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        files.push(MdFileView {
            name,
            size: meta.len(),
            modified,
        });
    }
    files.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.name.cmp(&b.name)));
    Ok(vec![ServerMsg::MdFiles { files }])
}

/// 读取一个 md：返回原文 + A11服务渲染后的 html。
pub(crate) fn md_read(session: &Arc<Session>, path: &str) -> Result<Vec<ServerMsg>> {
    require_login(session)?;
    let name = safe_name(path)?;
    let dir = doc_dir()?;
    let p = path_in(&dir, &name)?;
    let content = fs::read_to_string(&p).map_err(|e| anyhow!("读取文件失败：{e}"))?;
    let html = render_markdown(&content).html;
    Ok(vec![ServerMsg::MdDoc {
        path: name,
        content,
        html,
    }])
}

/// 即时预览：只渲染不落盘。
pub(crate) fn md_render(session: &Arc<Session>, text: &str) -> Result<Vec<ServerMsg>> {
    require_login(session)?;
    Ok(vec![ServerMsg::MdHtml {
        html: render_markdown(text).html,
    }])
}

/// 保存 md：path 空 = 新建（用 content 首行或时间戳命名由调用方给出，这里要求非空）；
/// 实际均为「指定文件名写入」，写临时文件再原子改名。
pub(crate) fn md_write(session: &Arc<Session>, path: &str, content: &str) -> Result<Vec<ServerMsg>> {
    require_login(session)?;
    let name = safe_name(path)?;
    let dir = doc_dir()?;
    let p = path_in(&dir, &name)?;
    let tmp = path_in(&dir, &format!(".{name}.tmp"))?;
    {
        let mut f = fs::File::create(&tmp).map_err(|e| anyhow!("创建文件失败：{e}"))?;
        f.write_all(content.as_bytes())
            .map_err(|e| anyhow!("写入失败：{e}"))?;
        f.flush().map_err(|e| anyhow!("刷盘失败：{e}"))?;
    }
    fs::rename(&tmp, &p).map_err(|e| anyhow!("保存失败：{e}"))?;
    // 回传最新内容 + 渲染，前端保存后即可同步预览。
    let html = render_markdown(content).html;
    Ok(vec![
        ServerMsg::Ok {
            message: format!("已保存 {name}"),
        },
        ServerMsg::MdDoc {
            path: name,
            content: content.to_string(),
            html,
        },
    ])
}

/// 删除 md。
pub(crate) fn md_delete(session: &Arc<Session>, path: &str) -> Result<Vec<ServerMsg>> {
    require_login(session)?;
    let name = safe_name(path)?;
    let dir = doc_dir()?;
    let p = path_in(&dir, &name)?;
    fs::remove_file(&p).map_err(|e| anyhow!("删除失败：{e}"))?;
    Ok(vec![ServerMsg::Ok {
        message: format!("已删除 {name}"),
    }])
}

#[cfg(test)]
mod tests {
    use super::{path_in, safe_name};
    use std::path::Path;

    #[test]
    fn safe_name_accepts_and_normalizes() {
        assert_eq!(safe_name("note").unwrap(), "note.md");
        assert_eq!(safe_name("  a.md ").unwrap(), "a.md");
        assert_eq!(safe_name("README.MD").unwrap(), "README.MD");
        assert_eq!(safe_name("x.txt").unwrap(), "x.txt");
    }

    #[test]
    fn safe_name_rejects_traversal() {
        for bad in ["../a.md", "a/b.md", "a\\b.md", "/abs.md", "C:x.md", ".", "..", ".hidden"] {
            assert!(safe_name(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn safe_name_rejects_illegal_chars() {
        for bad in ["a:b", "a*b", "a?b", "a<b", "a|b", "a\u{0001}b"] {
            assert!(safe_name(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn path_in_stays_under_dir() {
        let dir = Path::new("/tmp/mdroot");
        assert_eq!(path_in(dir, "a.md").unwrap(), dir.join("a.md"));
        // 即便传入带分隔符的名字（正常已被 safe_name 挡下），path_in 也应拒绝。
        assert!(path_in(dir, "../evil.md").is_err());
    }
}
