fn main() {
    slint_build::compile("ui/app.slint").expect("Slint 编译失败");

    // 仅在 Windows 上嵌入应用图标与版本信息
    #[cfg(target_os = "windows")]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("resources/imgbb.ico");
        res.set("ProductName", "ImgBB Manager");
        res.set("FileDescription", "ImgBB 图片上传管理工具");
        // 版本信息与 Cargo.toml 保持一致：
        // 本地直接由 CARGO_PKG_VERSION 提供；CI 手动输入版本号时，先同步 Cargo.toml 再构建
        let version = env!("CARGO_PKG_VERSION");
        res.set("FileVersion", version);
        res.set("ProductVersion", version);
        res.set("OriginalFilename", "imgbb-manager.exe");
        res.set("LegalCopyright", "Copyright © 2026 mojie126");
        res.compile().expect("嵌入图标失败");
    }
}
