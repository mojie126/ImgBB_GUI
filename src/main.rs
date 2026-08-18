#![windows_subsystem = "windows"]

use slint::{Model, ModelRc, VecModel};
use std::path::{Path, PathBuf};

slint::include_modules!();

mod imgbb;
mod storage;

const APP_DATA_DIR: &str = "imgbb-manager";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ---- 文件拖放（winit 集成）----
    let (drop_tx, drop_rx) = std::sync::mpsc::channel::<PathBuf>();
    slint::BackendSelector::new()
        .with_winit_custom_application_handler(FileDropHandler {
            tx: drop_tx,
            icon_set: false,
        })
        .select()
        .map_err(|e| format!("后端初始化失败: {e}"))?;

    let window = MainWindow::new().map_err(|e| format!("UI 初始化失败: {e}"))?;
    let data_dir = config_dir();
    let (api_key, expiration_index, dark_mode) = storage::load_config(&data_dir);

    // 初始化 UI 状态
    window.set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    window.global::<AppState>().set_api_key(api_key.into());
    window.global::<AppState>().set_expiration_index(expiration_index as i32);
    let dark = detect_dark_mode(dark_mode);
    // std-widgets 控件跟随系统 color-scheme（Slint 自动适配）；自定义 UI 颜色通过 dark-mode 切换
    refresh_history_ui(&window, &storage::load_history(&data_dir));

    // 在 UI 线程初始化 dark-mode（确保响应式绑定生效）
    let weak_init = window.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(100),
        move || {
            if let Some(w) = weak_init.upgrade() {
                w.global::<AppState>().set_dark_mode(dark);
                set_window_dark_mode(w.window(), dark);
            }
        },
    );

    // 创建异步运行时
    let runtime = tokio::runtime::Runtime::new()?;
    let rt_handle = runtime.handle().clone();

    // 选择文件（加入待上传队列，不自动上传）
    let weak = window.as_weak();
    window.global::<AppState>().on_choose_files(move || {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new()
                .add_filter(
                    "图片 (PNG/JPG/GIF/WEBP/BMP/SVG/TIFF/HEIC/HEIF/ICO/AVIF)",
                    &[
                        "png", "jpg", "jpeg", "jfif", "gif", "webp", "bmp", "svg", "tif", "tiff",
                        "heic", "heif", "ico", "avif",
                    ],
                )
                .add_filter("所有文件", &["*"])
                .set_title("选择要上传的图片")
                .pick_files();
            if let Some(files) = files {
                add_pending(&weak, files);
            }
        });
    });

    // 选择文件夹（列出其中图片，不递归，加入待上传队列）
    let weak = window.as_weak();
    window.global::<AppState>().on_choose_folder(move || {
        let weak = weak.clone();
        std::thread::spawn(move || {
            let folder = rfd::FileDialog::new()
                .set_title("选择包含图片的文件夹")
                .pick_folder();
            if let Some(dir) = folder {
                let images = collect_images_from_folder(&dir);
                if images.is_empty() {
                    show_toast(&weak, "该文件夹内没有支持的图片");
                    return;
                }
                add_pending(&weak, images);
            }
        });
    });

    // 开始上传（取出待上传队列的所有文件）
    let weak = window.as_weak();
    let rt_for_upload = rt_handle.clone();
    window.global::<AppState>().on_start_upload(move || {
        let handle = rt_for_upload.clone();
        let weak = weak.clone();
        // 在 UI 线程读取上传配置 + 收集待上传文件路径
        let (params, pending_paths) = match weak.upgrade() {
            Some(w) => {
                let params = prepare_upload_params(&w);
                let paths: Vec<PathBuf> = (0..w.global::<AppState>().get_pending_items().row_count())
                    .filter_map(|i| {
                        w.global::<AppState>()
                            .get_pending_items()
                            .row_data(i)
                            .map(|p| PathBuf::from(p.local_path.to_string()))
                    })
                    .collect();
                (params, paths)
            }
            None => return,
        };
        if pending_paths.is_empty() {
            show_toast(&weak, "待上传列表为空");
            return;
        }
        handle.spawn(async move {
            upload_files(&weak, pending_paths, params).await;
        });
    });

    // 预览待上传图片（后台线程解码，限制尺寸避免大图卡顿）
    let weak = window.as_weak();
    window.global::<AppState>().on_preview_item(move |index| {
        let weak = weak.clone();
        std::thread::spawn(move || {
            // 从 UI 线程读取本地路径（用 channel 传回）
            let (tx, rx) = std::sync::mpsc::channel::<Option<PathBuf>>();
            {
                let _ = weak.upgrade_in_event_loop(move |w| {
                    let result = if index < 0 {
                        None
                    } else {
                        w.global::<AppState>()
                            .get_pending_items()
                            .row_data(index as usize)
                            .map(|p| PathBuf::from(p.local_path.to_string()))
                    };
                    let _ = tx.send(result);
                });
            }
            let path = rx.recv().ok().flatten();
            let Some(path) = path else {
                return;
            };
            // 后台解码 + 缩放到最大边长 1600
            let (rgba, wpx, hpx) = make_thumbnail_rgba(&path, 1600);
            let _ = weak.upgrade_in_event_loop(move |w| {
                let img = if rgba.is_empty() || wpx == 0 || hpx == 0 {
                    slint::Image::default()
                } else {
                    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                        &rgba, wpx, hpx,
                    );
                    slint::Image::from_rgba8(buf)
                };
                w.set_preview_image(img);
                w.set_preview_visible(true);
            });
        });
    });

    // 移除待上传项（Timer 延迟执行，避免在事件处理栈内修改模型导致 panic/退出）
    let weak = window.as_weak();
    window.global::<AppState>().on_remove_pending(move |index| {
        let weak = weak.clone();
        // Timer 回调在 UI 线程运行，直接访问安全
        slint::Timer::single_shot(std::time::Duration::from_millis(10), move || {
            if let Some(w) = weak.upgrade() {
                let mut items: Vec<PendingItem> = (0..w
                    .global::<AppState>()
                    .get_pending_items()
                    .row_count())
                    .filter_map(|i| w.global::<AppState>().get_pending_items().row_data(i))
                    .collect();
                if index >= 0 && (index as usize) < items.len() {
                    items.remove(index as usize);
                }
                w.global::<AppState>()
                    .set_pending_items(ModelRc::new(VecModel::from(items)));
            }
        });
    });

    // 清空队列
    let weak = window.as_weak();
    window.global::<AppState>().on_clear_pending(move || {
        if let Some(w) = weak.upgrade() {
            w.global::<AppState>()
                .set_pending_items(ModelRc::new(VecModel::from(Vec::<PendingItem>::new())));
            show_toast(&weak, "已清空待上传队列");
        }
    });

    // 保存 API Key
    let weak = window.as_weak();
    let data_dir2 = data_dir.clone();
    window.global::<AppState>().on_save_key(move |key| {
        let weak = weak.clone();
        let data_dir = data_dir2.clone();
        if let Some(w) = weak.upgrade() {
            let idx = w.global::<AppState>().get_expiration_index() as u64;
            let dark = w.global::<AppState>().get_dark_mode();
            storage::save_config(&data_dir, key.as_str(), idx, Some(dark));
        }
        show_toast(&weak, "API Key 已保存");
    });

    // 打开链接（默认浏览器）
    window.global::<AppState>().on_open_link(move |url| {
        open_url_in_browser(url.as_str());
    });

    // 切换深浅色主题
    let weak = window.as_weak();
    let data_dir2 = data_dir.clone();
    window.global::<AppState>().on_toggle_dark_mode(move || {
        let weak = weak.clone();
        let data_dir = data_dir2.clone();
        if let Some(w) = weak.upgrade() {
            let new_dark = !w.global::<AppState>().get_dark_mode();
            w.global::<AppState>().set_dark_mode(new_dark);
            // 同步 OS 标题栏深色（Windows DWM）
            set_window_dark_mode(w.window(), new_dark);
            let idx = w.global::<AppState>().get_expiration_index() as u64;
            let key = w.global::<AppState>().get_api_key().to_string();
            storage::save_config(&data_dir, &key, idx, Some(new_dark));
            if new_dark {
                show_toast(&weak, "已切换到深色模式");
            } else {
                show_toast(&weak, "已切换到浅色模式");
            }
        }
    });

    // 复制全部记录（按格式拼接所有 URL）
    let weak = window.as_weak();
    window.global::<AppState>().on_copy_all(move |format| {
        let weak = weak.clone();
        if let Some(w) = weak.upgrade() {
            let items = w.global::<AppState>().get_items();
            let count = items.row_count();
            let lines: Vec<String> = (0..count)
                .filter_map(|i| items.row_data(i))
                .map(|item| format_text(format.as_str(), &item))
                .collect();
            if !lines.is_empty() {
                copy_to_clipboard(&lines.join("\n"));
                show_toast(&weak, &format!("已复制 {count} 条到剪贴板"));
            } else {
                show_toast(&weak, "没有可复制的记录");
            }
        }
    });

    // 清空记录（ImgBB 无删除 API，仅清空本地记录）
    let weak = window.as_weak();
    let data_dir2 = data_dir.clone();
    window.global::<AppState>().on_clear_history(move || {
        let weak = weak.clone();
        let data_dir = data_dir2.clone();
        if let Some(w) = weak.upgrade() {
            for e in storage::load_history(&data_dir) {
                let _ = std::fs::remove_file(&e.local_path);
            }
            storage::save_history(&data_dir, &[]);
            refresh_history_ui(&w, &[]);
        }
        show_toast(&weak, "记录已清空");
    });

    // 文件拖放队列轮询（Timer 在 UI 线程运行；拖入的文件加入待上传队列）
    let weak = window.as_weak();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(200),
        move || {
            while let Ok(path) = drop_rx.try_recv() {
                if weak.upgrade().is_some() {
                    add_pending(&weak, vec![path]);
                }
            }
        },
    );

    window.run()?;
    Ok(())
}

fn config_dir() -> PathBuf {
    let mut dir = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    dir.push(APP_DATA_DIR);
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 确定深色模式：优先使用用户保存的偏好，否则跟随系统
fn detect_dark_mode(saved: Option<bool>) -> bool {
    match saved {
        Some(v) => v,
        None => matches!(dark_light::detect(), Ok(dark_light::Mode::Dark)),
    }
}

/// 将历史记录同步到 UI 模型（后台生成缩略图，避免卡顿）
fn refresh_history_ui(window: &MainWindow, history: &[storage::HistoryEntry]) {
    // 先插入无缩略图项立即显示
    let items: Vec<UploadItem> = history
        .iter()
        .map(|e| {
            let size_text = format_size(e.size);
            UploadItem {
                filename: e.filename.clone().into(),
                size_text: size_text.into(),
                url: e.url.clone().into(),
                thumb: slint::Image::default(),
                uploaded_at: format_ts(e.uploaded_at).into(),
            }
        })
        .collect();
    let model = ModelRc::new(VecModel::from(items));
    window.global::<AppState>().set_items(model);

    // 后台异步为每条生成缩略图，完成后更新对应项
    let weak = window.as_weak();
    for (idx, entry) in history.iter().enumerate() {
        let weak2 = weak.clone();
        let local_path = entry.local_path.clone();
        std::thread::spawn(move || {
            let (rgba, wpx, hpx) = make_thumbnail_rgba(Path::new(&local_path), 360);
            let _ = weak2.upgrade_in_event_loop(move |w| {
                let items_model = w.global::<AppState>().get_items();
                let count = items_model.row_count();
                let mut updated: Vec<UploadItem> = (0..count)
                    .filter_map(|i| items_model.row_data(i))
                    .collect();
                if idx < updated.len() {
                    updated[idx].thumb = if rgba.is_empty() || wpx == 0 || hpx == 0 {
                        slint::Image::default()
                    } else {
                        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                            &rgba, wpx, hpx,
                        );
                        slint::Image::from_rgba8(buf)
                    };
                    w.global::<AppState>().set_items(ModelRc::new(VecModel::from(updated)));
                }
            });
        });
    }
}

/// 将文件加入待上传队列（立即插入占位 + 异步生成缩略图，避免卡顿）
fn add_pending(weak: &slint::Weak<MainWindow>, files: Vec<PathBuf>) {
    let weak = weak.clone();

    // 收集待添加项的基本信息（去重检查后）
    #[derive(Clone)]
    struct AddEntry {
        path: PathBuf,
        path_str: String,
        filename: String,
        size_text: String,
    }
    let entries: Vec<AddEntry> = files
        .iter()
        .filter(|p| p.is_file())
        .map(|p| {
            let path_str = p.to_string_lossy().to_string();
            let filename = p
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| "未知".to_string());
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            AddEntry {
                path: p.clone(),
                path_str,
                filename,
                size_text: format_size(size),
            }
        })
        .collect();

    if entries.is_empty() {
        return;
    }

    // 第一步：在 UI 线程立即插入占位项（无缩略图），用户立即看到列表更新
    let insert_entries = entries.clone();
    let _ = weak.upgrade_in_event_loop(move |w| {
        let existing: Vec<String> = (0..w.global::<AppState>().get_pending_items().row_count())
            .filter_map(|i| {
                w.global::<AppState>()
                    .get_pending_items()
                    .row_data(i)
                    .map(|p| p.local_path.to_string())
            })
            .collect();

        let mut items: Vec<PendingItem> = (0..w.global::<AppState>().get_pending_items().row_count())
            .filter_map(|i| w.global::<AppState>().get_pending_items().row_data(i))
            .collect();
        let mut added = 0usize;
        for entry in insert_entries {
            if existing.contains(&entry.path_str) {
                continue;
            }
            items.push(PendingItem {
                filename: entry.filename.into(),
                size_text: entry.size_text.into(),
                thumb: slint::Image::default(),
                local_path: entry.path_str.into(),
            });
            added += 1;
        }
        w.global::<AppState>()
            .set_pending_items(ModelRc::new(VecModel::from(items)));
        if added > 0 {
            show_toast(&w.as_weak(), &format!("已添加 {added} 张图片到待上传列表"));
        }
    });

    // 第二步：为每张图启动独立线程，并行生成缩略图（不等全部完成，渐进更新）
    for entry in entries {
        let weak2 = weak.clone();
        std::thread::spawn(move || {
            // 后台线程生成缩略图
            let (rgba, wpx, hpx) = make_thumbnail_rgba(&entry.path, 360);
            let target_path = entry.path_str.clone();
            // 通过路径找到对应项索引，更新缩略图
            let _ = weak2.upgrade_in_event_loop(move |w| {
                let items = w.global::<AppState>().get_pending_items();
                let count = items.row_count();
                for i in 0..count {
                    if let Some(item) = items.row_data(i) {
                        if item.local_path.to_string() == target_path {
                            let new_thumb = if rgba.is_empty() || wpx == 0 || hpx == 0 {
                                slint::Image::default()
                            } else {
                                let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                                    &rgba, wpx, hpx,
                                );
                                slint::Image::from_rgba8(buf)
                            };
                            let mut updated: Vec<PendingItem> = (0..count)
                                .filter_map(|j| items.row_data(j))
                                .collect();
                            updated[i] = PendingItem {
                                filename: updated[i].filename.clone(),
                                size_text: updated[i].size_text.clone(),
                                thumb: new_thumb,
                                local_path: updated[i].local_path.clone(),
                            };
                            w.global::<AppState>()
                                .set_pending_items(ModelRc::new(VecModel::from(updated)));
                            break;
                        }
                    }
                }
            });
        });
    }
}

/// 生成 RGBA 缩略图像素（限制最大边长，后台线程调用）
fn make_thumbnail_rgba(path: &Path, max_edge: u32) -> (Vec<u8>, u32, u32) {
    let Ok(img) = image::ImageReader::open(path) else {
        return (Vec::new(), 0, 0);
    };
    let Ok(img) = img.decode() else {
        return (Vec::new(), 0, 0);
    };
    let img = img.thumbnail(max_edge, max_edge).to_rgba8();
    let (w, h) = img.dimensions();
    (img.into_raw(), w, h)
}

/// 上传所需参数（在 UI 线程提前提取，避免在后台线程访问 UI 导致 panic）
#[derive(Clone)]
struct UploadParams {
    api_key: String,
    expiration: u64,
}

/// 在 UI 线程读取上传所需的配置，并设置 busy / uploading 状态
fn prepare_upload_params(window: &MainWindow) -> UploadParams {
    window.global::<AppState>().set_busy(true);
    window.global::<AppState>().set_uploading(true);
    UploadParams {
        api_key: window.global::<AppState>().get_api_key().to_string(),
        expiration: expiration_seconds(window.global::<AppState>().get_expiration_index()),
    }
}

/// 上传文件（并行上传 + 实时进度反馈）
async fn upload_files(
    weak: &slint::Weak<MainWindow>,
    files: Vec<PathBuf>,
    params: UploadParams,
) {
    if params.api_key.trim().is_empty() {
        let _ = weak.upgrade_in_event_loop(|w| {
            w.global::<AppState>().set_busy(false);
            w.global::<AppState>().set_uploading(false);
        });
        show_toast(weak, "请先填写 API Key");
        return;
    }
    let api_key = params.api_key;
    let expiration = params.expiration;

    let data_dir = config_dir();
    let mut history = storage::load_history(&data_dir);

    // 只保留文件（过滤目录）
    let files: Vec<PathBuf> = files.into_iter().filter(|p| p.is_file()).collect();
    let total = files.len() as i32;

    // 初始化进度
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.global::<AppState>().set_upload_total(total);
        w.global::<AppState>().set_upload_done(0);
    });

    // 并行上传：每张完成立即上报进度。
    // 用 FuturesUnordered 并发执行，每个 future 携带 (path, result)，
    // 消费时立即更新进度 + 写入 history，实现真实的渐进反馈。
    use futures::StreamExt;

    let mut futs = futures::stream::FuturesUnordered::new();
    for path in &files {
        // 每个 future 返回 (对应路径, 上传结果)，保证结果能映射到文件
        let p = path.clone();
        let key = api_key.clone();
        futs.push(async move {
            let r = imgbb::upload(&key, &p, expiration).await;
            (p, r)
        });
    }

    let mut success_count: i32 = 0;
    let mut first_err: Option<String> = None;
    while let Some((path, result)) = futs.next().await {
        match result {
            Ok(r) => {
                let local_path = save_local_thumb(&path, &r.filename, &data_dir);
                history.push(storage::HistoryEntry {
                    filename: r.filename.clone(),
                    local_path: local_path
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    size: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
                    url: r.url.clone(),
                    uploaded_at: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0),
                });
                success_count += 1;
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
        // 每完成一张立即上报进度 + 刷新记录列表
        let history_snapshot = history.clone();
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<AppState>()
                .set_upload_done(w.global::<AppState>().get_upload_done() + 1);
            refresh_history_ui(&w, &history_snapshot);
        });
    }

    storage::save_history(&data_dir, &history);
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.global::<AppState>().set_busy(false);
        w.global::<AppState>().set_uploading(false);
        // 上传完成后清空待上传队列
        w.global::<AppState>()
            .set_pending_items(ModelRc::new(VecModel::from(Vec::<PendingItem>::new())));
        w.global::<AppState>().set_upload_total(0);
        w.global::<AppState>().set_upload_done(0);
        if success_count > 0 {
            show_toast(&w.as_weak(), &format!("已上传 {success_count} 张图片"));
        } else if let Some(e) = first_err {
            show_toast(&w.as_weak(), &format!("上传失败: {e}"));
        }
    });
}

/// 列出文件夹（子目录）内的所有图片文件（不递归）
fn collect_images_from_folder(dir: &Path) -> Vec<PathBuf> {
    const IMAGE_EXTS: &[&str] = &[
        "png", "jpg", "jpeg", "jfif", "gif", "webp", "bmp", "svg", "tif", "tiff", "heic", "heif",
        "ico", "avif",
    ];
    let mut images = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue; // 跳过子目录，不递归
            }
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let ext_lower = ext.to_ascii_lowercase();
                if IMAGE_EXTS.contains(&ext_lower.as_str()) {
                    images.push(path);
                }
            }
        }
    }
    images.sort();
    images
}

/// 将上传的文件复制到缓存目录作为缩略图（使用唯一文件名避免同名覆盖）
fn save_local_thumb(path: &Path, filename: &str, data_dir: &Path) -> Option<PathBuf> {
    let thumb_dir = data_dir.join("thumbs");
    let _ = std::fs::create_dir_all(&thumb_dir);
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_else(|| "png".to_string());
    let stem = if filename.trim().is_empty() {
        "image".to_string()
    } else {
        filename.to_string()
    };
    // 添加唯一前缀，避免同名文件覆盖导致历史缩略图丢失
    let name = format!("{}_{}.{}", uuid_like(), stem, ext);
    let dest = thumb_dir.join(&name);
    match std::fs::copy(path, &dest) {
        Ok(_) => Some(dest),
        Err(_) => None,
    }
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

fn expiration_seconds(idx: i32) -> u64 {
    match idx {
        0 => 0,
        1 => 86400,
        2 => 7 * 86400,
        3 => 30 * 86400,
        _ => 0,
    }
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_ts(ts: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let diff = now - ts;
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}

fn format_text(format: &str, item: &UploadItem) -> String {
    match format {
        "bbcode" => format!("[img]{}[/img]", item.url),
        "html" => format!("<img src=\"{}\" alt=\"{}\">", item.url, item.filename),
        "markdown" => format!("![{}]({})", item.filename, item.url),
        _ => item.url.to_string(),
    }
}

fn copy_to_clipboard(text: &str) {
    if let Ok(mut clip) = arboard::Clipboard::new() {
        let _ = clip.set_text(text.to_string());
    }
}

fn show_toast(weak: &slint::Weak<MainWindow>, msg: &str) {
    let msg = msg.to_string();
    let _ = weak.upgrade_in_event_loop(move |w| {
        w.global::<AppState>().set_toast_text(msg.into());
        w.global::<AppState>().set_toast_visible(true);
        let weak = w.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_secs(2), move || {
            let _ = weak.upgrade_in_event_loop(move |w| {
                w.global::<AppState>().set_toast_visible(false);
            });
        });
    });
}

// ---------- Windows DWM 深色标题栏 ----------
#[cfg(target_os = "windows")]
fn set_window_dark_mode(window: &slint::Window, dark: bool) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let slint_handle = window.window_handle();
    let Ok(handle) = slint_handle.window_handle() else { return };
    let raw = handle.as_raw();
    let RawWindowHandle::Win32(win32) = raw else { return };
    let hwnd = win32.hwnd.get() as isize;

    // 20 = DWMWA_USE_IMMERSIVE_DARK_MODE (Win10 1903+ / Win11)
    // 19 = legacy 版本，部分 Win11 22H2 之前使用
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const u32, size: u32) -> i32;
    }
    let value: u32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, 20, &value as *const u32, 4);
        let _ = DwmSetWindowAttribute(hwnd, 19, &value as *const u32, 4);
    }
}

#[cfg(not(target_os = "windows"))]
fn set_window_dark_mode(_window: &slint::Window, _dark: bool) {}

// ---------- winit 文件拖放 + 窗口图标 ----------
struct FileDropHandler {
    tx: std::sync::mpsc::Sender<PathBuf>,
    icon_set: bool,
}

impl FileDropHandler {
    fn ensure_window_icon(&mut self, window: Option<&slint::winit_030::winit::window::Window>) {
        if self.icon_set {
            return;
        }
        if let Some(winit_window) = window {
            set_winit_window_icon(winit_window);
            self.icon_set = true;
        }
    }
}

impl slint::winit_030::CustomApplicationHandler for FileDropHandler {
    fn window_event(
        &mut self,
        _event_loop: &slint::winit_030::winit::event_loop::ActiveEventLoop,
        _window_id: slint::winit_030::winit::window::WindowId,
        winit_window: Option<&slint::winit_030::winit::window::Window>,
        _slint_window: Option<&slint::Window>,
        event: &slint::winit_030::winit::event::WindowEvent,
    ) -> slint::winit_030::EventResult {
        self.ensure_window_icon(winit_window);
        if let slint::winit_030::winit::event::WindowEvent::DroppedFile(path) = event {
            let _ = self.tx.send(path.clone());
        }
        slint::winit_030::EventResult::Propagate
    }
}

/// 将 ImgBB 图标设置为窗口图标（标题栏 + 任务栏）
fn set_winit_window_icon(window: &slint::winit_030::winit::window::Window) {
    use slint::winit_030::winit::window::Icon;
    // 图标已内嵌到 EXE，运行时直接解码
    let bytes: &[u8] = include_bytes!("../resources/imgbb.ico");
    if let Ok(img) = image::load_from_memory(bytes) {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if let Ok(icon) = Icon::from_rgba(rgba.into_raw(), w, h) {
            window.set_window_icon(Some(icon));
        }
    }
}

/// 在系统默认浏览器中打开链接
fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
