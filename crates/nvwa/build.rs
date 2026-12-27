//! 构建脚本：Tauri 构建 + 把服务器前端打包进 `dist/internal/`。
//!
//! 设备验证越过分水岭后，A11桌面加载本地内部页面（不再依赖浏览器 origin 拿 cookie），
//! 因此前端要随 exe 一起打包。复制时排除：
//! - `dl/`：下载包（含 exe，体积大，内部界面用不到）；
//! - `*.png` 预览图、workbench_preview.html：开发预览素材，运行不需要。
//! 这样只带运行必需的 html/css/js 与登录配图。

use std::fs;
use std::path::{Path, PathBuf};

/// 是否跳过该条目（相对 frontend 根的路径）。
fn skip(rel: &Path) -> bool {
    let mut it = rel.components();
    let first = it.next().and_then(|c| c.as_os_str().to_str()).unwrap_or("");
    if first == "dl" {
        return true;
    }
    let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(name, "workbench_preview.html" | "workbench_v9.png" | "workbench_v10.png")
}

fn copy_tree(src: &Path, dst: &Path, rel: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let child_rel = rel.join(&name);
        if skip(&child_rel) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&to)?;
            copy_tree(&from, &to, &child_rel)?;
        } else {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 去掉打包副本里静态资源 URL 的 `?v=NN` 缓存破坏参数。
/// 服务器网页靠它刷缓存；本地打包资源随 exe 一起更新，不需要，
/// 且避免 Tauri asset 协议对查询串的解析不确定性。
fn strip_cache_busters(html_path: &Path) {
    let Ok(bytes) = fs::read(html_path) else { return };
    // 全程按字节处理：中文 UTF-8 是多字节序列，绝不能 bytes[i] as char
    // （那会把每个字节当 Latin-1 字符，导致「综合」变「ç»¼å」式乱码）。
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'?' && i + 2 < bytes.len() && bytes[i + 1] == b'v' && bytes[i + 2] == b'=' {
            // 跳过 ?v= 及其后的数字，直到非数字或引号/结束。
            i += 3;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let _ = fs::write(html_path, out);
}

fn main() {
    tauri_build::build();

    // frontend 位于 workspace 根：crates/nvwa → ../.. → frontend。
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let frontend = manifest.join("..").join("..").join("frontend");
    let internal = manifest.join("dist").join("internal");
    if frontend.is_dir() {
        fs::create_dir_all(&internal).expect("创建 dist/internal 失败");
        copy_tree(&frontend, &internal, Path::new("")).expect("打包前端到 dist/internal 失败");
        strip_cache_busters(&internal.join("index.html"));
        println!("[a11] 前端已打包到 dist/internal");
    } else {
        println!("[a11] 未找到 frontend，跳过内部页面打包（外链壳仍可用）");
    }
}
