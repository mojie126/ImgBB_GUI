fn main() {
    slint_build::compile("ui/app.slint").expect("Slint 编译失败");

    // 仅在 Windows 上嵌入应用图标
    #[cfg(target_os = "windows")]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("resources/imgbb.ico");
        res.set("ProductName", "ImgBB Manager");
        res.set("FileDescription", "ImgBB 图片上传管理工具");
        res.compile().expect("嵌入图标失败");
    }
}
