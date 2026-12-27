use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    // 把 a11 图标嵌入 exe 文件资源，让资源管理器/任务栏显示 a11 圆点而非默认图标。
    // 仅 Windows 生效；其它平台什么都不做。
    #[cfg(windows)]
    {
        embed_resource::compile("icons/icon.rc", embed_resource::NONE)
            .manifest_required()
            .expect("嵌入 a11 图标失败");
    }
    println!("cargo:rerun-if-changed=icons/icon.rc");
    println!("cargo:rerun-if-changed=icons/icon.ico");

    // 开天目录即安装程序：pangu.exe 与运行时 exe（server/a11/collector/it_owner×2）
    // 以散装文件同放在发布包目录（pangu.exe 所在目录），开天时由 release_runtime
    // 复制到安装目录/IT资源区。 exe 不再 include_bytes! 内嵌进 pangu.exe——
    // 内嵌会让 pangu.exe 膨胀到 140MB，超 GitHub 单文件 100MB 上限无法入库。
    // 仅两个小图标（icon.svg，各 <400B）仍内嵌。
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let assets = manifest.join("assets");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out.join("embedded_runtime.rs");

    let mut code = String::from(
        "// 由 build.rs 生成：开天内嵌资源（仅插件图标）。\n\
         // 运行时 exe 走散装同目录发布，见 release_runtime()。\n",
    );
    for (const_name, file) in [
        // 人事 / IT 插件图标：开天释放到对应资源区的统一文件名 icon.svg。
        // 前端按「有就显示、没有就不显示」读取，不内嵌进A11桌面页面。
        ("HR_ICON_SVG", "plugin-icons/hr/icon.svg"),
        ("IT_ICON_SVG", "plugin-icons/it/icon.svg"),
        ("LLM_ICON_SVG", "plugin-icons/llm/icon.svg"),
    ] {
        let path = assets.join(file);
        println!("cargo:rerun-if-changed={}", path.display());
        if path.is_file() {
            // include_bytes! 需要编译期字面量路径；用 raw string 承载 Windows 反斜杠。
            code.push_str(&format!(
                "pub const {const_name}: &[u8] = include_bytes!(r#\"{}\"#);\n",
                path.display()
            ));
        } else {
            code.push_str(&format!("pub const {const_name}: &[u8] = &[];\n"));
        }
    }
    fs::write(&dest, code).expect("生成 embedded_runtime.rs 失败");

    // assets 目录本身增删文件也要触发重编译。
    println!("cargo:rerun-if-changed={}", Path::new(&assets).display());
}
