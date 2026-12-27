//! A11桌面 Markdown 编辑器：文件对话框 + 本地读写。
//!
//! 渲染逻辑已下沉到共享内核 `a11::md`（A11服务网页版复用同一套），
//! 这里 re-export `Rendered` 供 Tauri 命令签名使用，`render_markdown` 由内核提供。

pub use a11::md::{render_markdown, Rendered};

use rfd::FileDialog;
use serde::Serialize;
use std::path::PathBuf;

/// 打开 .md 文件：返回 (路径, 文件名, 内容)。用户取消返回 Ok(None)。
#[derive(Debug, Clone, Serialize)]
pub struct OpenedDoc {
    pub path: String,
    pub name: String,
    pub content: String,
}

pub fn open_dialog() -> Result<Option<OpenedDoc>, String> {
    let Some(path) = FileDialog::new()
        .add_filter("Markdown", &["md", "markdown", "txt"])
        .set_title("打开 Markdown 文件")
        .pick_file()
    else {
        return Ok(None);
    };
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取文件失败（{}）：{e}", path.display()))?;
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Ok(Some(OpenedDoc {
        path: path.display().to_string(),
        name,
        content,
    }))
}

/// 保存到指定路径（覆盖写）。路径为空时报错。
pub fn save_to(path: &str, content: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("尚未指定文件路径，请用「另存为」".to_string());
    }
    std::fs::write(path, content).map_err(|e| format!("保存失败（{path}）：{e}"))
}

/// 另存为：弹对话框选路径，返回实际保存路径。用户取消返回 Ok(None)。
pub fn save_as_dialog(content: &str, default_name: &str) -> Result<Option<String>, String> {
    let mut dlg = FileDialog::new()
        .add_filter("Markdown", &["md"])
        .set_title("另存为 Markdown 文件");
    if !default_name.trim().is_empty() {
        dlg = dlg.set_file_name(default_name);
    }
    let Some(path) = dlg.save_file() else {
        return Ok(None);
    };
    let path_str = path.display().to_string();
    std::fs::write(&path, content)
        .map_err(|e| format!("保存失败（{path_str}）：{e}"))?;
    Ok(Some(path_str))
}

/// 从路径提取文件名，供另存对话框默认名用。
pub fn file_name_of(path: &str) -> String {
    PathBuf::from(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::file_name_of;

    #[test]
    fn file_name() {
        assert_eq!(file_name_of("C:\\a\\b\\note.md"), "note.md");
        assert_eq!(file_name_of("/tmp/hi/"), "hi");
    }
}
