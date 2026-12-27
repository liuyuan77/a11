//! Markdown 渲染（共享）：Rust 原生解析 + HTML 白名单清洗。
//!
//! A11服务（网页版文档预览、下一步聊天）与A11桌面（本地 md 编辑器）共用这一份，
//! 保证 UGC 只经过一套 XSS 清洗，前端不再引任何 JS markdown 库。

use ammonia::Builder;
use pulldown_cmark::{html, Options, Parser};
use serde::Serialize;

/// 渲染结果：html 已做 XSS 清洗，可安全交给 WebView / 浏览器的 innerHTML。
#[derive(Debug, Clone, Serialize)]
pub struct Rendered {
    pub html: String,
}

/// Markdown → 安全 HTML。
///
/// 开启 GFM 常用扩展（表格 / 删除线 / 任务列表），再由 ammonia 白名单清洗：
/// 保留常用排版标签与 a/img 属性，去掉 script / on* 事件 / javascript: 协议等。
pub fn render_markdown(src: &str) -> Rendered {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(src, opts);
    let mut raw = String::with_capacity(src.len() * 2);
    html::push_html(&mut raw, parser);

    Rendered {
        html: sanitize(&raw),
    }
}

/// ammonia 白名单清洗。独立成函数便于单测。
/// 4.x 默认已去掉 script / on* 事件 / javascript: 协议；这里追加标签与属性白名单。
fn sanitize(raw_html: &str) -> String {
    Builder::default()
        .add_tags([
            "p", "br", "hr", "h1", "h2", "h3", "h4", "h5", "h6",
            "strong", "em", "del", "s", "blockquote", "ul", "ol", "li",
            "pre", "code", "table", "thead", "tbody", "tr", "th", "td",
            "a", "img", "input", "span", "div",
        ])
        .add_tag_attributes("a", ["href", "title"])
        .add_tag_attributes("img", ["src", "alt", "title"])
        // 任务列表复选框：只保留 type / checked / disabled，防注入。
        .add_tag_attributes("input", ["type", "checked", "disabled"])
        .link_rel(Some("noopener noreferrer"))
        .clean(raw_html)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::render_markdown;

    #[test]
    fn renders_basic_markdown() {
        let html = render_markdown("# 标题\n\n**粗体** 和 `代码`").html;
        assert!(html.contains("<h1>标题</h1>"), "{html}");
        assert!(html.contains("<strong>粗体</strong>"), "{html}");
        assert!(html.contains("<code>代码</code>"), "{html}");
    }

    #[test]
    fn renders_gfm_table_and_tasklist() {
        let src = "| a | b |\n|---|---|\n| 1 | 2 |\n\n- [x] 完成";
        let html = render_markdown(src).html;
        assert!(html.contains("<table>"), "{html}");
        assert!(html.contains("type=\"checkbox\""), "{html}");
    }

    #[test]
    fn strips_script_and_inline_events() {
        let html = render_markdown("<script>alert(1)</script>\n\n<img src=x onerror=alert(2)>").html;
        assert!(!html.contains("script"), "{html}");
        assert!(!html.contains("onerror"), "{html}");
    }

    #[test]
    fn strips_javascript_link() {
        let html = render_markdown("[点我](javascript:alert(1))").html;
        assert!(!html.contains("javascript:"), "{html}");
    }
}
