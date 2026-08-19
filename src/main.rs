#![windows_subsystem = "windows"]

use slint::{Model, ModelRc, VecModel};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::mpsc;

slint::include_modules!();

mod imgbb;
mod storage;

// ============================================================
// 缩略图：内存缓存 + 有界工作线程池
// - 解码结果按 (路径, 边长) 缓存，避免每次刷新历史 / 重复拖入时反复全量解码原图
// - 并发受线程池限制（不再每张图起一个 OS 线程）
// - 完成后只更新对应行（ModelRc::set_row_data），避免每次重建整个列表模型
// ============================================================
/// 缩略图缓存映射：键 = "路径|边长"，值 = (RGBA 像素, 宽, 高)
type ThumbCacheMap = std::collections::HashMap<String, (Vec<u8>, u32, u32)>;

#[derive(Default)]
struct ThumbCache {
    map: Mutex<ThumbCacheMap>,
}

#[derive(Clone, Copy)]
enum ThumbKind {
    Pending,
    History,
}

struct ThumbJob {
    path: PathBuf,
    size: u32,
    kind: ThumbKind,
    weak: slint::Weak<MainWindow>,
}

struct ThumbPool {
    tx: Mutex<mpsc::Sender<ThumbJob>>,
}

impl ThumbPool {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<ThumbJob>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..num_workers() {
            let rx = rx.clone();
            std::thread::spawn(move || {
                while let Ok(job) = rx.lock().unwrap().recv() {
                    let (rgba, w, h) = make_thumbnail_rgba(&job.path, job.size);
                    let _ = job.weak.upgrade_in_event_loop(move |window| {
                        update_thumb_row(&window, job.kind, &job.path, &rgba, w, h);
                    });
                }
            });
        }
        Self {
            tx: Mutex::new(tx),
        }
    }

    fn submit(&self, job: ThumbJob) {
        let _ = self.tx.lock().unwrap().send(job);
    }
}

static THUMB_CACHE: OnceLock<Arc<ThumbCache>> = OnceLock::new();
static THUMB_POOL: OnceLock<ThumbPool> = OnceLock::new();

fn thumb_cache() -> &'static Arc<ThumbCache> {
    THUMB_CACHE.get_or_init(|| Arc::new(ThumbCache::default()))
}

fn thumb_pool() -> &'static ThumbPool {
    THUMB_POOL.get_or_init(ThumbPool::new)
}

fn num_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(2, 8)
}

/// 单条记录缩略图更新：按 local_path 匹配对应行，避免索引错位
fn update_thumb_row(
    window: &MainWindow,
    kind: ThumbKind,
    path: &Path,
    rgba: &[u8],
    w: u32,
    h: u32,
) {
    let img = if rgba.is_empty() || w == 0 || h == 0 {
        slint::Image::default()
    } else {
        let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(rgba, w, h);
        slint::Image::from_rgba8(buf)
    };
    let path_str = path.to_string_lossy().to_string();
    match kind {
        ThumbKind::Pending => {
            // 按 local_path 查找，避免用户在缩略图到达前删除/调整顺序导致写错行
            let model = window.global::<AppState>().get_pending_items();
            let count = model.row_count();
            for i in 0..count {
                if let Some(mut item) = model.row_data(i) {
                    if item.local_path.as_str() == path_str.as_str() {
                        item.thumb = img;
                        model.set_row_data(i, item);
                        break;
                    }
                }
            }
        }
        ThumbKind::History => {
            // 历史记录已按批次分组（嵌套模型），跨批次按 local_path 匹配
            let batches = window.global::<AppState>().get_items();
            for bi in 0..batches.row_count() {
                if let Some(batch) = batches.row_data(bi) {
                    let items = batch.items;
                    for ii in 0..items.row_count() {
                        if let Some(mut item) = items.row_data(ii) {
                            if item.local_path.as_str() == path_str.as_str() {
                                item.thumb = img;
                                items.set_row_data(ii, item);
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

const APP_DATA_DIR: &str = "imgbb-manager";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 异步运行时（供上传任务与全局快捷键使用，须在窗口创建前就绪）
    let runtime = tokio::runtime::Runtime::new()?;
    let rt_handle = runtime.handle().clone();

    // ---- 文件拖放 + 全局快捷键（winit 集成）----
    let (drop_tx, drop_rx) = std::sync::mpsc::channel::<PathBuf>();
    // 窗口弱引用在窗口创建后再填充，供快捷键触发对应回调
    let weak_holder: std::sync::Arc<std::sync::Mutex<Option<slint::Weak<MainWindow>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    slint::BackendSelector::new()
        .with_winit_custom_application_handler(FileDropHandler {
            tx: drop_tx,
            icon_set: false,
            centered: false,
            modifiers: slint::winit_030::winit::event::Modifiers::default(),
            rt: rt_handle.clone(),
            weak: weak_holder.clone(),
        })
        .select()
        .map_err(|e| format!("后端初始化失败: {e}"))?;

    let window = MainWindow::new().map_err(|e| format!("UI 初始化失败: {e}"))?;
    *weak_holder.lock().unwrap() = Some(window.as_weak());
    let data_dir = config_dir();
    let (api_key, expiration_index, dark_mode) = storage::load_config(&data_dir);

    // 初始化 UI 状态
    window.set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    window.global::<AppState>().set_api_key(api_key.into());
    window.global::<AppState>().set_expiration_index(expiration_index as i32);
    let dark = detect_dark_mode(dark_mode);
    // std-widgets 控件跟随系统 color-scheme（Slint 自动适配）；自定义 UI 颜色通过 dark-mode 切换
    refresh_history_ui(&window, &storage::load_history(&data_dir));

    // 初始化本地缓存（缩略图）占用展示
    let (init_count, init_total) = compute_cache_stats(&data_dir);
    window.global::<AppState>().set_cache_count(init_count as i32);
    window
        .global::<AppState>()
        .set_cache_size_text(format_size(init_total).into());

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

    // 选择文件（加入待上传队列，不自动上传）
    let weak = window.as_weak();
    window.global::<AppState>().on_choose_files(move || {
        open_choose_files(weak.clone());
    });

    // 选择文件夹（列出其中图片，不递归，加入待上传队列）
    let weak = window.as_weak();
    window.global::<AppState>().on_choose_folder(move || {
        open_choose_folder(weak.clone());
    });

    // 开始上传（取出待上传队列的所有文件）
    let weak = window.as_weak();
    let rt_for_upload = rt_handle.clone();
    window.global::<AppState>().on_start_upload(move || {
        trigger_upload(weak.clone(), rt_for_upload.clone());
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

    // 切换批次折叠状态
    let weak = window.as_weak();
    window
        .global::<AppState>()
        .on_toggle_batch_expanded(move |batch_id| {
            let weak = weak.clone();
            let _ = weak.upgrade_in_event_loop(move |w| {
                let model = w.global::<AppState>().get_items();
                let target = batch_id.to_string();
                for bi in 0..model.row_count() {
                    if let Some(mut b) = model.row_data(bi) {
                        if b.batch_id.as_str() == target.as_str() {
                            b.expanded = !b.expanded;
                            model.set_row_data(bi, b);
                            break;
                        }
                    }
                }
                // 折叠/展开后重新计算 ScrollView 内容总高度
                update_scroll_content_height(&w);
            });
        });

    // 复制记录（batch_id 为空 = 全部记录；否则仅复制该批次；按格式拼接 URL）
    let weak = window.as_weak();
    let data_dir_copy = data_dir.clone();
    window.global::<AppState>().on_copy_batch(move |batch_id, format| {
        let weak = weak.clone();
        let history = storage::load_history(&data_dir_copy);
        let entries: Vec<&storage::HistoryEntry> = history
            .iter()
            .filter(|e| batch_id.is_empty() || e.batch_id.as_str() == batch_id.as_str())
            .collect();
        if entries.is_empty() {
            show_toast(&weak, "该分组没有可复制的记录");
            return;
        }
        let lines: Vec<String> = entries
            .iter()
            .map(|e| format_text(format.as_str(), &e.url, &e.filename))
            .collect();
        copy_to_clipboard(&lines.join("\n"));
        show_toast(
            &weak,
            &format!("已复制 {} 条到剪贴板", entries.len()),
        );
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
            let (c_count, c_total) = compute_cache_stats(&data_dir);
            w.global::<AppState>().set_cache_count(c_count as i32);
            w.global::<AppState>().set_cache_size_text(format_size(c_total).into());
        }
        show_toast(&weak, "记录已清空");
    });

    // 清理本地缩略图缓存（仅删除 thumbs/ 文件，不影响历史记录与上传链接）
    let weak = window.as_weak();
    let data_dir2 = data_dir.clone();
    window.global::<AppState>().on_clear_cache(move || {
        let weak = weak.clone();
        let data_dir = data_dir2.clone();
        let (removed, freed) = clear_cache(&data_dir);
        let (count, total) = compute_cache_stats(&data_dir);
        if let Some(w) = weak.upgrade() {
            w.global::<AppState>().set_cache_count(count as i32);
            w.global::<AppState>()
                .set_cache_size_text(format_size(total).into());
        }
        if removed > 0 {
            show_toast(
                &weak,
                &format!("已清理 {} 张缓存，释放 {}", removed, format_size(freed)),
            );
        } else {
            show_toast(&weak, "缓存已是空的");
        }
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

    // 异步检查 GitHub Releases 是否有新版本（请求失败或解析失败时静默，不影响使用）
    let weak = window.as_weak();
    let rt_check = rt_handle.clone();
    spawn_update_check(weak, &rt_check);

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

/// 将历史记录同步到 UI 模型（缩略图交由有界线程池异步生成，命中缓存则免解码）
fn refresh_history_ui(window: &MainWindow, history: &[storage::HistoryEntry]) {
    // 按 batch_id 分组（保持组内顺序）；history 为旧→新，反转后最新批次显示在最上方
    let mut groups: Vec<(String, Vec<&storage::HistoryEntry>)> = Vec::new();
    for e in history {
        if let Some(g) = groups.iter_mut().find(|(id, _)| *id == e.batch_id) {
            g.1.push(e);
        } else {
            groups.push((e.batch_id.clone(), vec![e]));
        }
    }
    groups.reverse();

    let batches: Vec<HistoryBatch> = groups
        .into_iter()
        .enumerate()
        .map(|(idx, (batch_id, entries))| {
            // 默认仅最新（第一个）批次展开，其余折叠
            let expanded = idx == 0;
            let ts = entries.first().map(|e| e.uploaded_at).unwrap_or(0);
            let ts_text = format_abs_ts(ts);
            let items: Vec<UploadItem> = entries
                .iter()
                .map(|e| UploadItem {
                    filename: e.filename.clone().into(),
                    size_text: format_size(e.size).into(),
                    url: e.url.clone().into(),
                    local_path: e.local_path.clone().into(),
                    thumb: slint::Image::default(),
                    uploaded_at: format_ts(e.uploaded_at).into(),
                })
                .collect();
            HistoryBatch {
                batch_id: batch_id.into(),
                label: format!("{} · {} 张", ts_text, entries.len()).into(),
                ts_text: ts_text.into(),
                expanded,
                items: ModelRc::new(VecModel::from(items)),
            }
        })
        .collect();
    window
        .global::<AppState>()
        .set_items(ModelRc::new(VecModel::from(batches)));

    // 刷新 ScrollView 的内容总高度（手动算 viewport-height，绕过 for 循环的 bug）
    update_scroll_content_height(window);

    // 延迟到事件循环启动后再提交缩略图任务（路径匹配，旧记录命中缓存）
    let weak = window.as_weak();
    let jobs: Vec<PathBuf> = history.iter().map(|e| PathBuf::from(e.local_path.clone())).collect();
    slint::Timer::single_shot(std::time::Duration::ZERO, move || {
        let w = match weak.upgrade() {
            Some(w) => w,
            None => return,
        };
        for path in jobs {
            thumb_pool().submit(ThumbJob {
                path,
                size: 360,
                kind: ThumbKind::History,
                weak: w.as_weak(),
            });
        }
    });
}

/// 上传完成后向历史列表追加一条记录：找到所属批次则组内追加，否则新建批次插到最前
fn append_history_item(window: &MainWindow, entry: &storage::HistoryEntry) {
    let item = UploadItem {
        filename: entry.filename.clone().into(),
        size_text: format_size(entry.size).into(),
        url: entry.url.clone().into(),
        local_path: entry.local_path.clone().into(),
        thumb: slint::Image::default(),
        uploaded_at: format_ts(entry.uploaded_at).into(),
    };
    let model = window.global::<AppState>().get_items();
    let bcount = model.row_count();

    // 在现有批次中按 batch_id 查找
    let mut target: Option<usize> = None;
    for bi in 0..bcount {
        if let Some(b) = model.row_data(bi) {
            if b.batch_id.as_str() == entry.batch_id.as_str() {
                target = Some(bi);
                break;
            }
        }
    }

    if let Some(bi) = target {
        // 命中批次：组内单行 push + 刷新标签计数
        let mut batch = model.row_data(bi).unwrap();
        let inner = batch.items.clone();
        if let Some(vm) = inner.as_any().downcast_ref::<VecModel<UploadItem>>() {
            vm.push(item);
        }
        let count = inner.row_count();
        batch.label = format!("{} · {} 张", batch.ts_text, count).into();
        model.set_row_data(bi, batch);
    } else {
        // 新批次：插到最前（最新在上），默认展开
        let ts_text = format_abs_ts(entry.uploaded_at);
        let batch = HistoryBatch {
            batch_id: entry.batch_id.clone().into(),
            label: format!("{} · 1 张", ts_text).into(),
            ts_text: ts_text.into(),
            expanded: true,
            items: ModelRc::new(VecModel::from(vec![item])),
        };
        if let Some(vm) = model.as_any().downcast_ref::<VecModel<HistoryBatch>>() {
            vm.insert(0, batch);
        } else {
            let mut all: Vec<HistoryBatch> =
                (0..model.row_count()).filter_map(|i| model.row_data(i)).collect();
            all.insert(0, batch);
            window
                .global::<AppState>()
                .set_items(ModelRc::new(VecModel::from(all)));
        }
    }

    // 仅对新行提交缩略图任务（路径匹配，缓存命中不重复解码）
    thumb_pool().submit(ThumbJob {
        path: PathBuf::from(entry.local_path.clone()),
        size: 360,
        kind: ThumbKind::History,
        weak: window.as_weak(),
    });

    // 重新计算 ScrollView 内容总高度（因新增了记录/批次）
    update_scroll_content_height(window);
}

/// 计算 ScrollView 内容总高度并写入 AppState。
/// Slint Flickable + for 循环不会自动算 viewport-height（issue #407），
/// 必须手动把各 BatchGroup 的 max-height 之和 + padding/spacing 写到 viewport-height。
fn update_scroll_content_height(window: &MainWindow) {
    const PADDING: f32 = 16.0;        // VerticalLayout padding 8 顶 + 8 底
    const ROW_STEP: f32 = 84.0;       // UploadRow 76 + 行间 spacing 8
    const HEADER: f32 = 52.0;         // 折叠态高度（与 BatchGroup min/max-height 一致）
    const INTER_BATCH_SPACING: f32 = 8.0;

    let model = window.global::<AppState>().get_items();
    let count = model.row_count();
    let mut total = PADDING;
    for i in 0..count {
        let Some(b) = model.row_data(i) else { continue };
        let n = b.items.row_count() as f32;
        total += if b.expanded {
            HEADER + n * ROW_STEP
        } else {
            HEADER
        };
        if i + 1 < count {
            total += INTER_BATCH_SPACING;
        }
    }
    window
        .global::<AppState>()
        .set_scroll_content_height(total);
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
            // 当前 items 长度即为新项的最终索引
            items.push(PendingItem {
                filename: entry.filename.into(),
                size_text: entry.size_text.into(),
                thumb: slint::Image::default(),
                local_path: entry.path_str.clone().into(),
            });
            // 提交缩略图任务给有界线程池：只更新这一行，且同名文件会命中缓存
            thumb_pool().submit(ThumbJob {
                path: entry.path.clone(),
                size: 360,
                kind: ThumbKind::Pending,
                weak: w.as_weak(),
            });
            added += 1;
        }
        w.global::<AppState>()
            .set_pending_items(ModelRc::new(VecModel::from(items)));
        if added > 0 {
            show_toast(&w.as_weak(), &format!("已添加 {added} 张图片到待上传列表"));
        }
    });
}

/// 生成 RGBA 缩略图像素（限制最大边长）；结果按 (路径, 边长) 缓存
fn make_thumbnail_rgba(path: &Path, max_edge: u32) -> (Vec<u8>, u32, u32) {
    let key = format!("{}|{}", path.to_string_lossy(), max_edge);
    if let Some(v) = thumb_cache().map.lock().unwrap().get(&key) {
        return v.clone();
    }
    let decoded = (|| {
        let Ok(reader) = image::ImageReader::open(path) else {
            return None;
        };
        // 先按扩展名猜格式，失败时自动嗅探文件头（magic bytes），
        // 兼容「.jpg 实为 PNG」等扩展名与实际格式不符的异常文件
        let Ok(reader) = reader.with_guessed_format() else {
            return None;
        };
        let Ok(img) = reader.decode() else {
            return None;
        };
        Some(img.thumbnail(max_edge, max_edge).to_rgba8())
    })();
    let result = match decoded {
        Some(img) => {
            let (w, h) = img.dimensions();
            (img.into_raw(), w, h)
        }
        None => (Vec::new(), 0, 0),
    };
    thumb_cache().map.lock().unwrap().insert(key, result.clone());
    result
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
    // 本次「开始上传」为一个批次：所有成功记录共享同一 batch_id
    let batch_id = uuid_like();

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
        // 每条上传结果先计入历史（Rust 侧真相源），UI 侧稍后单行追加
        let new_entry: Option<storage::HistoryEntry> = match result {
            Ok(r) => {
                let local_path = save_local_thumb(&path, &r.filename, &data_dir);
                let entry = storage::HistoryEntry {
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
                    batch_id: batch_id.clone(),
                };
                history.push(entry.clone());
                success_count += 1;
                Some(entry)
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
                None
            }
        };
        // 每完成一张：进度 +1，并单行追加历史（不再整体重建列表、不重复提交已有缩略图）
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<AppState>()
                .set_upload_done(w.global::<AppState>().get_upload_done() + 1);
            if let Some(entry) = new_entry {
                append_history_item(&w, &entry);
            }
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
        // 上传后刷新本地缓存占用（thumbs/ 新增了缩略图）
        let (c_count, c_total) = compute_cache_stats(&data_dir);
        w.global::<AppState>().set_cache_count(c_count as i32);
        w.global::<AppState>()
            .set_cache_size_text(format_size(c_total).into());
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

/// 生成并保存上传图片的本地缩略图（缩放到最大边长 360，PNG 无损）。
/// 只存缩小后的缩略图、不存原图，避免日积月累占用大量磁盘；
/// 该小图同时作为「上传记录」缩略图的解码源，刷新时无需重新解码原图。
fn save_local_thumb(path: &Path, filename: &str, data_dir: &Path) -> Option<PathBuf> {
    let thumb_dir = data_dir.join("thumbs");
    let _ = std::fs::create_dir_all(&thumb_dir);
    let stem = if filename.trim().is_empty() {
        "image".to_string()
    } else {
        filename.to_string()
    };
    // 唯一文件名，避免同名文件覆盖导致历史缩略图丢失
    let name = format!("{}_{}.png", uuid_like(), stem);
    let dest = thumb_dir.join(&name);

    // 解码（嗅探真实格式）→ 缩放到 360 → 编码 PNG 写入
    let decoded = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.decode().ok());
    match decoded {
        Some(img) => {
            let thumb = img.thumbnail(360, 360);
            if thumb.save_with_format(&dest, image::ImageFormat::Png).is_ok() {
                Some(dest)
            } else {
                None
            }
        }
        None => None,
    }
}

/// 生成简易唯一 ID（纳秒时间戳十六进制），用于批次 ID 与缩略图文件名
fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

/// 统计本地缩略图缓存（thumbs/ 目录下所有文件）的总数与总字节数
fn compute_cache_stats(data_dir: &Path) -> (usize, u64) {
    let dir = data_dir.join("thumbs");
    let mut count = 0usize;
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    count += 1;
                    total += meta.len();
                }
            }
        }
    }
    (count, total)
}

/// 清空本地缩略图缓存（删除 thumbs/ 下所有文件）。
/// 仅移除本地缩略图副本，不影响 history.json 记录与已上传链接；
/// 清空后对应记录的历史预览会变为空白，但点击仍可在浏览器打开原始链接。
fn clear_cache(data_dir: &Path) -> (usize, u64) {
    let dir = data_dir.join("thumbs");
    let mut removed = 0usize;
    let mut freed = 0u64;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    freed += meta.len();
                    let _ = std::fs::remove_file(entry.path());
                    removed += 1;
                }
            }
        }
    }
    (removed, freed)
}

/// 过期时间选项（下拉框索引）→ 秒数：永久 / 1 天 / 7 天 / 30 天
fn expiration_seconds(idx: i32) -> u64 {
    match idx {
        0 => 0,
        1 => 86400,
        2 => 7 * 86400,
        3 => 30 * 86400,
        _ => 0,
    }
}

/// 字节数 → 人类可读大小（B / KB / MB）
fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Unix 时间戳 → 相对时间文本（刚刚 / N 分钟前 / N 小时前 / N 天前）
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

/// 按目标格式拼接单条链接：url / bbcode / html / markdown
fn format_text(format: &str, url: &str, filename: &str) -> String {
    match format {
        "bbcode" => format!("[img]{}[/img]", url),
        "html" => format!("<img src=\"{}\" alt=\"{}\">", url, filename),
        "markdown" => format!("![{}]({})", filename, url),
        _ => url.to_string(),
    }
}

/// 绝对时间文本（本地时区），用于批次标签，如 "2026-08-19 14:30"
fn format_abs_ts(ts: i64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_opt(ts, 0) {
        chrono::LocalResult::Single(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        _ => "未知时间".to_string(),
    }
}

/// 将文本写入系统剪贴板
fn copy_to_clipboard(text: &str) {
    if let Ok(mut clip) = arboard::Clipboard::new() {
        let _ = clip.set_text(text.to_string());
    }
}

/// 显示底部 Toast 提示（2 秒后自动隐藏）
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

/// 启动后异步检查 GitHub Releases 最新版本；发现新版本时显示 NEW 徽标（可跳转 Releases 页）。
/// 仓库地址来自 Cargo.toml 的 repository 字段（运行时经 CARGO_PKG_REPOSITORY 读取）。
/// 请求失败 / 解析失败 / 无新版本时静默，不打扰用户。
fn spawn_update_check(weak: slint::Weak<MainWindow>, rt: &tokio::runtime::Handle) {
    // 模拟模式：SIMULATE_UPDATE=1 时跳过网络请求，直接显示 NEW 徽标（用于本地预览效果）
    if std::env::var("SIMULATE_UPDATE").map(|v| v == "1").unwrap_or(false) {
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<AppState>().set_update_available(true);
            w.global::<AppState>()
                .set_releases_url("https://github.com/mojie126/ImgBB_GUI/releases".into());
        });
        return;
    }
    rt.spawn(async move {
        // 仓库 "owner/repo"，从 repository 字段（https://github.com/xxx/yyy）剥离出路径部分
        let repo = env!("CARGO_PKG_REPOSITORY")
            .trim_start_matches("https://github.com/")
            .trim_start_matches("http://github.com/")
            .trim_end_matches('/')
            .to_string();
        if repo.is_empty() || !repo.contains('/') {
            return;
        }
        let releases_url = format!("https://github.com/{repo}/releases");
        let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");

        let client = match reqwest::Client::builder()
            // GitHub API 要求携带 User-Agent，否则返回 403
            .user_agent(format!("ImgBB-Manager/{}", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(8))
            .build()
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let body: Option<serde_json::Value> = match client.get(&api_url).send().await {
            Ok(r) if r.status().is_success() => r.json().await.ok(),
            _ => None,
        };
        // 优先取 tag_name（如 "v1.1.0"），其次 name 字段
        let latest = body
            .as_ref()
            .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()))
            .or_else(|| body.as_ref().and_then(|v| v.get("name").and_then(|n| n.as_str())))
            .map(|s| s.to_string());
        let Some(latest) = latest else { return };
        if !is_newer_version(&latest, env!("CARGO_PKG_VERSION")) {
            return;
        }
        let _ = weak.upgrade_in_event_loop(move |w| {
            w.global::<AppState>().set_update_available(true);
            w.global::<AppState>().set_releases_url(releases_url.into());
        });
    });
}

/// 比较两个版本字符串；latest 比 current 新返回 true。
/// 按 semver 三段（major.minor.patch，容忍 v 前缀）比较；
/// Rust 的 u64 解析接受前导零，故日期版本（如 2026.08.19）也能正确比较；
/// 无法解析（如预发布后缀 "1.0.0-beta.1"）时退化为字符串不相等即视为新版本。
fn is_newer_version(latest: &str, current: &str) -> bool {
    fn parse_triple(s: &str) -> Option<(u64, u64, u64)> {
        let s = s.trim().trim_start_matches('v');
        let mut it = s.split('.');
        let major = it.next()?.trim().parse().ok()?;
        let minor = it.next().unwrap_or("0").trim().parse().ok()?;
        let patch = it.next().unwrap_or("0").trim().parse().ok()?;
        Some((major, minor, patch))
    }
    match (parse_triple(latest), parse_triple(current)) {
        (Some(a), Some(b)) => a > b,
        _ => latest.trim() != current.trim(),
    }
}

// ---------- Windows DWM 深色标题栏 ----------
#[cfg(target_os = "windows")]
fn set_window_dark_mode(window: &slint::Window, dark: bool) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let slint_handle = window.window_handle();
    let Ok(handle) = slint_handle.window_handle() else { return };
    let raw = handle.as_raw();
    let RawWindowHandle::Win32(win32) = raw else { return };
    let hwnd = win32.hwnd.get();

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

// ---------- 全局快捷键与按钮共用的动作 ----------
/// Alt+Q：选择图片文件加入待上传队列
fn open_choose_files(weak: slint::Weak<MainWindow>) {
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
}

/// Alt+D：选择文件夹，列出其中（非递归）支持的图片加入待上传队列
fn open_choose_folder(weak: slint::Weak<MainWindow>) {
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
}

/// Alt+R：开始上传待上传队列中的全部文件
fn trigger_upload(weak: slint::Weak<MainWindow>, rt: tokio::runtime::Handle) {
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
    rt.spawn(async move {
        upload_files(&weak, pending_paths, params).await;
    });
}

// ---------- winit 文件拖放 + 窗口图标 ----------
struct FileDropHandler {
    tx: std::sync::mpsc::Sender<PathBuf>,
    icon_set: bool,
    centered: bool,
    modifiers: slint::winit_030::winit::event::Modifiers,
    rt: tokio::runtime::Handle,
    weak: std::sync::Arc<std::sync::Mutex<Option<slint::Weak<MainWindow>>>>,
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

    /// 首次拿到窗口句柄时，按当前显示器尺寸将窗口居中（物理像素，含 DPI 缩放）
    fn ensure_centered(&mut self, window: Option<&slint::winit_030::winit::window::Window>) {
        if self.centered {
            return;
        }
        if let Some(w) = window {
            if let Some(monitor) = w.current_monitor() {
                let ms = monitor.size();
                let ws = w.outer_size();
                // 仅当窗口比屏幕小才居中，避免负坐标把窗口推出屏幕
                if ms.width >= ws.width && ms.height >= ws.height {
                    let x = (ms.width - ws.width) / 2;
                    let y = (ms.height - ws.height) / 2;
                    w.set_outer_position(
                        slint::winit_030::winit::dpi::PhysicalPosition::new(x, y),
                    );
                }
                self.centered = true;
            }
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
        self.ensure_centered(winit_window);

        // 跟踪修饰键状态（winit 0.30 的 KeyEvent 不含 modifiers，需自行维护）
        if let slint::winit_030::winit::event::WindowEvent::ModifiersChanged(mods) = event {
            self.modifiers = *mods;
        }

        // 全局快捷键：Alt+Q 选择图片 / Alt+D 选择文件夹 / Alt+R 开始上传
        if let slint::winit_030::winit::event::WindowEvent::KeyboardInput { event: key_event, .. } = event
        {
            use slint::winit_030::winit::event::ElementState;
            use slint::winit_030::winit::keyboard::Key;
            if key_event.state == ElementState::Pressed && self.modifiers.state().alt_key() {
                if let Key::Character(c) = &key_event.logical_key {
                    let ch = c.as_str();
                    if ch.eq_ignore_ascii_case("q") {
                        if let Some(weak) = self.weak.lock().unwrap().clone() {
                            open_choose_files(weak);
                        }
                        return slint::winit_030::EventResult::PreventDefault;
                    } else if ch.eq_ignore_ascii_case("d") {
                        if let Some(weak) = self.weak.lock().unwrap().clone() {
                            open_choose_folder(weak);
                        }
                        return slint::winit_030::EventResult::PreventDefault;
                    } else if ch.eq_ignore_ascii_case("r") {
                        if let Some(weak) = self.weak.lock().unwrap().clone() {
                            trigger_upload(weak, self.rt.clone());
                        }
                        return slint::winit_030::EventResult::PreventDefault;
                    }
                }
            }
        }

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
