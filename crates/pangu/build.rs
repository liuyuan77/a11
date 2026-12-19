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

    // 开天目录即安装程序：把运行时三件套（server/nvwa/collector）编进盘古。
    // 资源来自 crates/pangu/assets/（由 scripts/sync-release.ps1 在发布前从
    // target/release 填入）；文件缺失时生成空常量，保证 cargo test / 干净构建
    // 仍可编译——此时开天只建库、不释放 exe，日志会提示资源未打包。
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let assets = manifest.join("assets");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out.join("embedded_runtime.rs");

    let mut code = String::from(
        "// 由 build.rs 生成：开天时释放到安装目录的运行时程序。\n\
         // 空切片表示发布包未填入该资源（开发/测试构建），释放逻辑会跳过。\n",
    );
    for (const_name, file) in [
        ("SERVER_EXE", "server.exe"),
        ("NVWA_EXE", "nvwa.exe"),
        ("COLLECTOR_EXE", "collector.exe"),
        // IT 编辑插件：开天释放到 IT 资源区（<安装目录名>-resources/it/）。
        ("IT_OWNER_EXE", "it_owner.exe"),
        ("IT_OWNER_GUI_EXE", "it_owner-gui.exe"),
        // 人事 / IT 插件图标：开天释放到对应资源区的统一文件名 icon.svg。
        // 前端按「有就显示、没有就不显示」读取，不内嵌进女娲页面。
        ("HR_ICON_SVG", "plugin-icons/hr/icon.svg"),
        ("IT_ICON_SVG", "plugin-icons/it/icon.svg"),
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
