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
}
