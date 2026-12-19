fn main() {
    // 把 a11 图标（蓝圆 + 小写 a）嵌入 exe 文件资源。
    #[cfg(windows)]
    {
        embed_resource::compile("icons/icon.rc", embed_resource::NONE)
            .manifest_required()
            .expect("嵌入 a11 图标失败");
    }
    println!("cargo:rerun-if-changed=icons/icon.rc");
    println!("cargo:rerun-if-changed=icons/icon.ico");
}
