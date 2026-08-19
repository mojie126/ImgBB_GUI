# ImgBB Manager

基于 **Rust + Slint** 构建的桌面端 ImgBB 图片上传管理工具。选择 / 拖入图片 → 上传到 ImgBB → 生成带链接的上传记录，可一键复制为多种格式。单文件、体积小、界面现代。

---

## 功能特性

| 功能 | 说明 |
| --- | --- |
| 添加图片 | 拖放 / 选择文件 / 选择文件夹（不递归子目录）加入待上传队列 |
| 待上传队列 | 网格缩略图预览、单独移除、清空队列、开始上传 |
| 并行上传 | tokio + `FuturesUnordered` 并发上传，实时进度条（已完成 / 总数） |
| API Key | 输入即自动保存；支持设置过期时间（永久 / 1 天 / 7 天 / 30 天） |
| 主题 | 深浅色切换并持久化；Windows 下同步 DWM 标题栏颜色 |
| 上传记录 | 按**上传批次**分组展示（缩略图 + 文件名 + 大小 + 相对时间 + 可点击打开原图链接），每组显示批次时间与张数；**点击批次标题可折叠**，默认仅最新批次展开 |
| 复制 | 复制全部记录，或**单独复制某一批次的记录**，均为 原图链接 / BBCode / HTML / Markdown 四种格式；菜单位置自动避开窗口边缘（靠近底部时翻转至按钮上方） |
| 大图预览 | 点击缩略图全屏遮罩预览，点击空白处或右上角 `×` 关闭 |
| 本地缓存 | 缩略图缓存占用展示 + 一键清理 |
| 格式嗅探 | 按文件头魔数解码，兼容扩展名与真实格式不符的文件（如 `.jpg` 实为 PNG） |
| 启动居中 | 首次显示时按当前显示器物理像素居中（多显示器自适应） |
| 更新检查 | 启动后异步查询 GitHub Releases，发现新版本时在版本号旁显示红色 `new` 徽标，点击跳转 Releases 页面（仓库地址由 `Cargo.toml` 的 `repository` 字段配置；支持 `SIMULATE_UPDATE=1` 环境变量模拟，见下） |

---

## 模拟更新（本地预览 NEW 徽标）

无需真实发布新版本，设置环境变量 `SIMULATE_UPDATE=1` 启动程序即可跳过网络检查、直接显示红色 `new` 徽标（点击仍跳转真实 Releases 页）。适用于开发期预览徽标效果，默认关闭不影响正常更新检查。

```bash
# Git Bash
SIMULATE_UPDATE=1 ./target/release/imgbb-manager.exe

# PowerShell
$env:SIMULATE_UPDATE = "1"; .\target\release\imgbb-manager.exe

# CMD
set SIMULATE_UPDATE=1 && target\release\imgbb-manager.exe
```

恢复正常模式：重新启动程序时**不设置**该变量即可（真实查询 GitHub Releases，无新版本或请求失败时徽标不显示）。

---

## 使用流程

1. 填入 **[ImgBB API Key](https://api.imgbb.com/)**（输入后自动保存）。
2. 拖入图片或点「选择图片 / 选择文件夹」→ 进入「待上传」队列。
3. 点「开始上传」→ 并行上传，完成后自动清空待上传队列，并作为**一个批次**追加到「上传记录」（最新批次在上）。
4. 在「上传记录」区复制链接：可复制全部，或点某批次右侧「复制」仅复制该批次；随时可「清理缓存」释放磁盘空间。

---

## 快捷键

全局快捷键（无需聚焦到具体控件，窗口获得焦点即可）：

| 快捷键 | 功能 |
| --- | --- |
| `Alt + Q` | 选择图片文件加入待上传队列 |
| `Alt + D` | 选择文件夹（非递归）并加入其中的图片 |
| `Alt + R` | 开始上传待上传队列中的全部文件 |

以上快捷键与界面上的「选择图片 / 选择文件夹 / 开始上传」按钮行为一致。

---

## 本地数据与缓存

数据目录：`%APPDATA%\imgbb-manager\`（Windows）；其它系统为对应配置目录下的 `imgbb-manager/`。

| 文件 / 目录 | 作用 |
| --- | --- |
| `config.json` | API Key、过期时间选项、主题偏好 |
| `history.json` | 上传记录（文件名、大小、上传时间、URL、本地缩略图路径、批次 ID `batch_id`） |
| `thumbs/` | 每张上传图生成的 **360px PNG 缩略图**（仅本地预览用，**不存原图**） |

**缓存展示与清理：**

- 「上传记录」标题栏显示「本地缓存 *X* · *N* 张」，即 `thumbs/` 的总大小与文件数。
- 「清理缓存」按钮：删除 `thumbs/` 下全部缩略图文件以释放磁盘空间；**不影响** `history.json` 记录与已上传链接，仅本地预览变为空白（点击链接仍可在浏览器打开原图）。
- 程序只保存缩放后的缩略图、不保存原图，因此长期使用磁盘占用可控。

---

## 支持的图片格式

- **上传**：选择 / 过滤支持 `PNG / JPG / JPEG / JFIF / GIF / WEBP / BMP / SVG / TIFF / TIF / HEIC / HEIF / ICO / AVIF`。上传为字节直传，由 ImgBB 服务端解码，上述格式均可上传。
- **本地缩略图预览解码**：依赖 `image` crate 启用的解码器，当前支持 **PNG / JPEG / BMP / ICO / WEBP / GIF**。其余格式（SVG / HEIC / HEIF / TIFF / AVIF）可正常上传，但本地缩略图可能显示为空白。

---

## 技术栈

- **语言**：Rust 2021
- **GUI**：Slint 1.17（winit 后端，`unstable-winit-030` + `raw-window-handle-06`）
- **异步**：tokio（`rt-multi-thread` + `macros`）
- **HTTP**：reqwest 0.12（`rustls-tls` / `multipart` / `json`）
- **图片**：image 0.25
- **其它**：serde / serde_json（序列化）、rfd（文件对话框）、arboard（剪贴板）、base64、dirs（配置目录）、dark-light（系统深浅色检测）、chrono（批次时间标签）、futures
- **构建优化**：`opt-level = "z"`、`lto`、`codegen-units = 1`、`panic = "abort"`、`strip`（极小体积单文件）

---

## 构建与运行

要求：Rust 工具链 + Windows MSVC 目标（`stable-x86_64-pc-windows-msvc`）。

```bash
rustup run stable-x86_64-pc-windows-msvc cargo build --release
```

产物：`target/release/imgbb-manager.exe`。

可选：用 `build-release.ps1` 构建并尝试 UPX 压缩进一步减小体积：

```powershell
.\build-release.ps1          # 构建 + UPX 压缩
.\build-release.ps1 -SkipUpx  # 跳过 UPX 压缩
```

---

## 持续集成（GitHub Actions）

仓库内置 `.github/workflows/build.yml`，在 `windows-latest` 上自动构建并压缩产物：

- **触发**：仅 `workflow_dispatch`（手动触发，push 不触发构建）；触发时可**手动输入发布版本号**（必填，**支持任意格式**，如 `1.1.0`、`2026.08.19`、`v2.0-beta`）。
- **版本号解耦**：输入版本通过 `RELEASE_VERSION` 环境变量注入 `build.rs`，写入 exe 的「文件版本 / 产品版本」（Windows 版本资源为字符串，无格式限制）；**不写入 `Cargo.toml`**，避免 `2026.08.19` 这类带前导零的版本被 Cargo 的 semver 校验拒绝（`invalid leading zero`）。本地构建未设置该变量时自动回退 `CARGO_PKG_VERSION`。
- **工具链**：`dtolnay/rust-toolchain@stable`，目标 `x86_64-pc-windows-msvc`；Cargo 依赖与 `target` 走 `actions/cache@v6` 缓存（Node 24，规避 v4 的 Node 20 废弃警告）。
- **构建**：`cargo build --release --target x86_64-pc-windows-msvc`。
- **压缩**：运行时拉取最新 UPX，对 `imgbb-manager.exe` 执行 `upx --best --lzma` 进一步瘦身。
- **产物**：重命名为 `imgbb-manager-<版本号>.exe`，经 `actions/upload-artifact@v6` 上传（artifact 名同样带版本号）。
- **自动发布 Release**：构建完成后用 runner 预装的 `gh` CLI 创建 GitHub Release（tag = 输入版本号，自动生成 release notes），exe 作为资产上传；同版本重复触发时仅更新资产（幂等）。需要仓库 Actions 权限允许 `contents: write`（workflow 已声明）。

> 说明：本地构建可用 `build-release.ps1`（已含 UPX 步骤）；CI 与之等价，只是运行在云端 runner 上。

---

## 项目结构

| 路径 | 说明 |
| --- | --- |
| `src/main.rs` | 主程序：UI 绑定、上传（批次 ID 分配）、缩略图线程池与内存缓存、历史按批次分组渲染、缓存统计/清理、窗口居中、DWM 深色标题栏、全局快捷键（Alt+Q/D/R） |
| `src/imgbb.rs` | ImgBB 上传 API 封装（multipart、过期时间、错误解析） |
| `src/storage.rs` | 配置与历史记录读写（`config.json` / `history.json`） |
| `ui/app.slint` | 全部 Slint UI 定义（主窗口、组件、`AppState` 全局状态） |
| `build.rs` | Slint 编译 + Windows 图标/版本资源嵌入 |
| `resources/imgbb.ico` | 应用图标 |
| `build-release.ps1` | Release 构建 + UPX 压缩脚本 |
| `.github/workflows/build.yml` | GitHub Actions CI：云端 MSVC 构建 + UPX 压缩 + 上传 artifact |

---

## 备注 / 常见问题

- 单张图片最大 **32MB**（ImgBB 限制）。
- 「清空记录」会删除对应本地缩略图文件并清空 `history.json`（ImgBB 无删除 API，仅本地清理）。
- 「清理缓存」只删本地缩略图，不清空上传记录。
- 待上传缩略图在内存中实时解码（不落盘）；上传后的历史缩略图来自 `thumbs/` 下的 360px PNG。
- 窗口在首个窗口事件时按当前显示器物理像素居中。
