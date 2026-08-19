fn main() {
    // RELEASE_VERSION 环境变量变化时必须重跑本脚本，否则 exe 版本资源不会更新
    println!("cargo:rerun-if-env-changed=RELEASE_VERSION");
    slint_build::compile("ui/app.slint").expect("Slint 编译失败");

    // 仅在 Windows 上嵌入应用图标与版本信息
    #[cfg(target_os = "windows")]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("resources/imgbb.ico");
        res.set("ProductName", "ImgBB Manager");
        res.set("FileDescription", "ImgBB 图片上传管理工具");
        // 版本号来源（与 Cargo.toml 的 semver 解耦，支持任意格式如 2026.08.19）：
        // 1. RELEASE_VERSION 环境变量（CI 手动输入的发布版本，Windows 版本资源为字符串，无格式限制）
        // 2. 回退 CARGO_PKG_VERSION（本地构建默认，须为合法 semver）
        let version = std::env::var("RELEASE_VERSION")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        res.set("FileVersion", &version);
        res.set("ProductVersion", &version);
        res.set("OriginalFilename", "imgbb-manager.exe");
        res.set("LegalCopyright", "Copyright © 2026 mojie126");
        res.compile().expect("嵌入图标失败");
    }
}
