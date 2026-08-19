use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone)]
pub struct HistoryEntry {
    pub filename: String,
    pub local_path: String,
    pub size: u64,
    pub url: String,
    pub uploaded_at: i64,
    /// 上传批次 ID：同一次「开始上传」成功记录共享同一 ID；旧记录为空字符串（归为一组）
    #[serde(default)]
    pub batch_id: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Config {
    api_key: String,
    expiration_index: u64,
    /// 主题偏好：None = 跟随系统，Some(true) = 深色，Some(false) = 浅色
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dark_mode: Option<bool>,
}

/// 加载配置（API Key + 过期时间选项 + 主题偏好）
pub fn load_config(dir: &Path) -> (String, u64, Option<bool>) {
    let path = dir.join("config.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            // 去除 UTF-8 BOM（部分编辑器会添加）
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            match serde_json::from_str::<Config>(text) {
                Ok(c) => (c.api_key, c.expiration_index, c.dark_mode),
                Err(_) => Default::default(),
            }
        }
        Err(_) => Default::default(),
    }
}

/// 保存配置
pub fn save_config(dir: &Path, api_key: &str, expiration_index: u64, dark_mode: Option<bool>) {
    let path = dir.join("config.json");
    let cfg = Config {
        api_key: api_key.to_string(),
        expiration_index,
        dark_mode,
    };
    if let Ok(text) = serde_json::to_string_pretty(&cfg) {
        // 不写入 UTF-8 BOM，保持与外部编辑器（如 PowerShell Set-Content）一致
        let _ = std::fs::write(path, text);
    }
}

/// 加载历史记录
pub fn load_history(dir: &Path) -> Vec<HistoryEntry> {
    let path = dir.join("history.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// 保存历史记录
pub fn save_history(dir: &Path, entries: &[HistoryEntry]) {
    let path = dir.join("history.json");
    if let Ok(text) = serde_json::to_string_pretty(entries) {
        let _ = std::fs::write(path, text);
    }
}
