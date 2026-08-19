use std::path::Path;

use base64::Engine;
use serde::Deserialize;

#[derive(Debug)]
pub struct UploadResult {
    pub filename: String,
    pub url: String,
}

#[derive(Deserialize)]
struct ImgbbResponse {
    data: ImgbbData,
    success: bool,
    status: u32,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct ImgbbData {
    id: String,
    title: String,
    url: String,
}

/// ImgBB 错误响应：{"status_code":400,"error":{"message":"...","code":100}}
#[derive(Deserialize)]
struct ImgbbError {
    error: ImgbbErrorDetail,
}

#[derive(Deserialize)]
struct ImgbbErrorDetail {
    message: String,
}

/// 上传单张图片到 ImgBB
pub async fn upload(api_key: &str, path: &Path, expiration: u64) -> Result<UploadResult, String> {
    // 读取文件并按 base64 编码
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    if bytes.is_empty() {
        return Err("文件为空".into());
    }
    // ImgBB 限制单张最大 32MB
    if bytes.len() > 32 * 1024 * 1024 {
        return Err("图片超过 32MB 限制".into());
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "image.png".to_string());

    // 仅取文件名主干（不含扩展名）作为 ImgBB 的 name 参数。
    // 若把完整文件名（如 "1.jpg"）传给 name，ImgBB 会把其中的 "." 转成 "-"，
    // 再追加检测到的扩展名，最终得到 "1-jpg.jpg" 这样的链接。
    let name_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "image".to_string());

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()
        .map_err(|e| format!("HTTP 客户端初始化失败: {e}"))?;

    // 官方推荐本地文件使用 multipart/form-data 上传（避免 base64 被 URL 编码影响）
    let mut form = reqwest::multipart::Form::new()
        .text("key", api_key.to_string())
        .text("image", b64)
        .text("name", name_stem.clone());
    if expiration > 0 {
        form = form.text("expiration", expiration.to_string());
    }

    let resp = client
        .post("https://api.imgbb.com/1/upload")
        .multipart(form)
        .send()
        .await
        .map_err(|e| format!("请求失败: {e}"))?;

    let status = resp.status();
    if !status.is_success() {
        // 尝试解析 ImgBB 返回的错误信息（如 Invalid API key）
        let err_msg = resp
            .json::<ImgbbError>()
            .await
            .map(|e| e.error.message)
            .unwrap_or_else(|_| format!("HTTP {status}"));
        return Err(err_msg);
    }

    let body: ImgbbResponse = resp
        .json()
        .await
        .map_err(|e| format!("解析响应失败: {e}"))?;

    if !body.success {
        return Err(format!("ImgBB 返回失败 (status {})", body.status));
    }

    Ok(UploadResult {
        filename,
        url: body.data.url,
    })
}
