# 架构设计

## 1. Crate 划分与依赖

```
                 ┌───────────────────────────────┐
                 │           craftools-app             │  Craftools.exe
                 │ tray / hotkeys / state /       │
                 │ native D2D UI / updater        │
                 └───┬───────┬───────┬───────┬───┘
                     │       │       │       │
              ┌──────▼──┐ ┌──▼────┐ ┌▼──────┐ ┌▼────────┐ ┌──────────┐
              │craftools-index│ │craftools-   │ │craftools-   │ │craftools-packs│ │ craftools-core │
              │         │ │capture│ │record │ │         │ │(config/  │
              │         │ │       │ │       │ │         │ │ paths/log)│
              └────┬────┘ └───┬───┘ └───────┘ └─────────┘ └──────────┘
                   │          │
                   │    ┌─────▼─────┐
                   └───►│ craftools-icons │ (56 个内置 SVG，craftools-ui 与 GDI 共用)
                        └───────────┘
```

- 六个功能 crate（`craftools-index` / `craftools-capture` / `craftools-record` / `craftools-packs` / `craftools-drop` / `craftools-icons`）相互独立、可单独 `cargo test -p <crate>`；其中 `craftools-capture` 依赖 `craftools-icons` 复用截图工具条 SVG 图标，并依赖 `craftools-core` 读取组件包目录与写日志；`craftools-drop` 仅依赖 `rustls`/`rcgen`/`ureq`/`windows` 等外部库，提供 LocalSend v2.2 兼容的文件互传能力层（M1），由 `craftools-app` 接入配置、托盘与设置窗口；其余不互相依赖。
- `craftools-core` 提供配置、路径、日志、单实例、热键解析、保持唤醒、界面语言/翻译与更新器等通用能力，被 `craftools-app` 使用；`craftools-ui`、`craftools-capture`、`craftools-record` 在界面展示边界调用 `craftools-core::i18n` 翻译中文源文案，其余 crate 通过参数接收路径/配置，不直接依赖 `craftools-core`。
- `craftools-ui` 提供原生 Direct2D/DirectComposition 无边框窗口宿主（`WindowHost`）、即时模式控件、`IconSlot`/`IconCache`（系统 Shell 图标经独立 STA 工作线程异步提取）、`BgraImage`/`ImageCache`、`ThemeSync`、轻量 Markdown 解析与排版，以及启动器、设置/视频编辑、独立预览、OCR/二维码识别四个窗口的模型/命令/桥与 `draw_*`/`run_*` 入口；全部原生窗口只依赖 Windows 系统 API（D3D11/D2D/DComp/DirectWrite/Imaging/Shell），不使用 WebView2/Electron/.NET 或 eframe/egui。
- 新代码全部 MIT。

## 2. 进程与线程模型（MVP：单进程）

`Craftools.exe` 只有一个进程，所有模块按需启停：

| 线程/执行体 | 归属 | 职责 |
| :--- | :--- | :--- |
| 主线程 | `craftools-app` | 应用事件/索引/托盘接线与文件动作；Win32 线程消息驱动主循环（`winutil::wait_event_loop` + `PostThreadMessageW(WM_APP_WAKE)`，无 eframe/egui），经各窗口桥接管启动器/设置/预览/识别窗口快照与命令 |
| 原生启动器线程 | `craftools-ui::launcher` | 启动器 D2D/DComp 独立窗口（860×580，最小 640×420）；经 `LauncherBridge` 接收应用快照并回传查询/选择/动作命令，隐藏时停泊等待唤醒 |
| 原生设置窗口线程 | `craftools-ui::settings` | 设置与视频编辑 D2D/DComp 独立窗口（980×680，最小 760×520，可调整大小）；经 `SettingsBridge` 接收 `SettingsModel` 快照并回传 `SettingsCommand` 命令，隐藏时停泊等待唤醒 |
| 原生预览窗口线程 | `craftools-ui::preview` | 置顶不抢焦点的独立 D2D/DComp 预览窗口（默认 640×560，标题带可拖动），经 `PreviewBridge` 接收 `PreviewModel` 与物理像素布局并回传关闭/打开本地文件或链接命令；图片/文本/Markdown 在窗口线程内排版缓存 |
| 系统主题监听线程 | `craftools-app` | 每 700ms 只读查询 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`，仅在变化时通过 `Emitter` 唤醒主循环；不写注册表 |
| 热键/托盘线程 | `craftools-app` | 创建 message-only 窗口，按 `HOTKEY_ACTIONS` 顺序 `RegisterHotKey` 注册非空绑定（ID 1..=10），`Shell_NotifyIconW` 托盘图标/菜单与隐藏态气泡提示（`NIM_MODIFY` + `NIF_INFO`，保存类通知记录待定位文件路径，点击气泡 `NIN_BALLOONUSERCLICK` 时在后台线程用 `explorer /select,` 定位文件）；收到事件通过 `std::sync::mpsc` 发给 UI，并调用 `winutil::wake_event_loop()` 向主线程投递线程消息唤醒主循环；「找鼠标」绑定为连按手势（默认 `Ctrl*3`）时在同一线程安装 `WH_KEYBOARD_LL` 低级键盘钩子（不拦截输入，`TapTracker` 识别连按 3 次修饰键后发 `AppEvent::FindMouse`；功能关闭或改绑普通组合键时卸载钩子，普通组合键仍走 `RegisterHotKey`）。主循环处理 `FindMouse` 时先检查功能开关与 `winutil::is_foreground_fullscreen()`（前台窗口客户区覆盖其所在显示器则忽略，默认开启），再调用 `craftools_capture::find_mouse()`：光标所在显示器创建鼠标穿透/不抢焦点的置顶分层窗，`UpdateLayeredWindowIndirect` 压暗屏幕并以逐像素 alpha 挖出聚光灯圆洞与强调色圆环，半径由 180 DIP 收缩到 72 DIP 后通过 `SourceConstantAlpha` 淡出，鼠标移动超过 10 DIP、点击或 Esc 立即关闭 |
| 索引构建线程池 | `craftools-index` | 多线程目录枚举、写分块快照（rayon 线程池） |
| 变更监听线程 | `craftools-index` | 每根目录一个 `ReadDirectoryChangesW` 监听，脏目录防抖后重枚举更新内存 delta |
| 截图浮层线程 | `craftools-capture` | `start_region_capture` 内部创建全屏透明置顶窗口 + 自身消息循环 |
| 贴图窗口线程 | `craftools-capture` | `pin_image_from_clipboard` 创建置顶贴图窗口 |
| 录屏线程 | `craftools-record` | 采集 + 编码 + 写文件；`stop` 时合并封装 |
| 保持唤醒线程 | `craftools-core::awake` | 独立工作线程调用 `SetThreadExecutionState`，每 30 秒重申状态；定时模式按 `GetLastInputInfo` 系统空闲时长到期，到期/关闭时恢复 `ES_CONTINUOUS` |
| 组件包下载线程 | `craftools-packs` | 后台下载/校验/解压，状态加锁查询 |
| 互传服务/控制线程 | `craftools-drop` / `craftools-app` | `DropService` 内部 TCP/UDP 监听、工作线程、应答与维护线程；应用在后台控制线程执行证书生成/绑定与 `shutdown`，每条服务世代用独立 mpsc 事件转发线程送入 `AppEvent`，重启/关闭时递增世代号丢弃旧服务迟到事件 |

- 截图浮层、贴图窗口、录屏都在独立线程中创建自己的窗口与消息循环，不依赖主线程事件循环。
- 原生窗口线程默认用 `WindowHost::new_auto`：创建时只建 Win32 窗口与 DWM 属性，首次显示才创建 D3D11/D2D/DComp 设备与呈现目标（`GfxDevice` 延迟初始化）；`WindowHost::hide()` 调用 `WindowHandler::on_hidden` 清空各窗口的位图/文本格式缓存并释放 `surface` 与 `gfx`，再次显示时延迟重建，避免启动唤起一次后图形设备与纹理长期驻留（同一窗口线程只初始化一次 COM，重复重建不累加引用计数）。
- 所有跨线程通知只通过通道/原子变量；窗口句柄不跨线程共享。

## 3. Crate 接口契约

接口位于各 crate `src/lib.rs` 的 `pub` 项，按此签名实现；如需扩展可新增，不要破坏已有签名。

### 3.1 craftools-core（由主控实现）

- `paths`：`data_dir()`、`config_dir()`、`index_dir()`、`packs_dir()`、`logs_dir()`、`update_dir()`、`drop_data_dir()`（`data_dir/drop`，证书与私钥）、`default_screenshot_dir()`、`default_recording_dir()`、`default_drop_receive_dir()`（`%USERPROFILE%\Downloads\Craftools`）（按需创建）。
- `config`：`AppConfig`（serde JSON，`CONFIG_VERSION = 1`，全字段带 `#[serde(default)]` 以兼容旧配置；解析失败只写 WARN 并回退默认，不覆盖原文件）：
  - `version: u32`（配置格式版本）
  - `index_roots: Vec<String>`（默认自动探测所有本地固定盘，如 `C:\`、`D:\`）
  - `exclusion_overrides: HashMap<String, bool>`（按规则 id 覆盖默认开关）
  - `extra_exclusions: Vec<String>`（自定义目录名或路径前缀）
  - `whitelist: Vec<String>`（不排除的路径前缀）
  - `screenshot_dir: Option<String>`、`recording_dir: Option<String>`
  - `record_fps: u32`（默认 30）
  - `pack_manifest_url: Option<String>`（预留，当前版本尚未读取，使用内置清单）
  - `theme: String`（主题偏好：`system` 跟随 Windows 应用主题 / `dark` / `light`，默认 `dark`；`auto`/`follow` 作为手写别名按 `system` 解析）、`liquid_glass: bool`（默认 `true`）、`background_opacity: u8`（背景不透明度 0–100，默认 50：既按 `glass_opacity_factor` 缩放玻璃底板 alpha，也与模糊偏好共同控制窗口最底层背景层）、`background_blur: u8`（背景模糊 0–100，默认 60；0 不显影底层模糊，1–100 由窗口最底层 WinRT HostBackdrop 视觉按百分比连续增强窗口背后内容的实时模糊，系统 DWM Acrylic/Mica 统一保持 `DWMSBT_NONE` 以避免固定不透明度的断崖）；界面强调色固定为 Ember 品牌珊瑚橙 → 琥珀金渐变，不再被系统强调色覆盖
  - `awake_mode: String`（`off` / `system` / `system_and_display`）、`awake_minutes: Option<u32>`（`None` = 无限期）、`awake_enabled: bool`（默认 `false`，保持唤醒当前开启意图；启动时按前两者自动恢复，定时到期或关闭时写回 `false`）
  - `bookmarks: Vec<Bookmark { name, url }>`（`bm:` 前缀搜索）
  - `keep_last_results: bool`（默认 `true`；关闭后隐藏启动器时清空上一次查询与结果）
  - `notifications_enabled: bool`（默认 `true`；关闭通知模式后 `notify_tray_reveal` 统一拦截所有托盘气泡，截图/录屏/保持唤醒/LocalSend/保存结果仅保留应用内状态提示；设置页「外观」提供「关闭通知模式」复选框并即时持久化）
  - `hotkeys: HotkeyConfig`（`search` / `screenshot` / `pin` / `record` 默认绑定，`awake` / `settings` / `theme` / `drop`（开启/关闭 LocalSend） / `rebuild` / `update` / `quit` 可选且默认空串=未绑定；全部字段 `#[serde(default)]` 兼容旧配置，见 `hotkeys.rs` 的 `HOTKEY_ACTIONS`）
  - `tray_click_action: String`（托盘左键动作，默认 `launcher`，可选 `settings`/`screenshot`/`pin`/`record`/`awake`/`theme`/`rebuild`/`update`；未知值回退 `launcher`），在设置页「快捷键」选择并即时保存。
  - `start_with_windows: bool`（默认 `false` = 不开机自启；设置页切换时经 `autostart::sync` 写回系统真实状态）。
  - LocalSend 文件互传（全部 `#[serde(default)]`，`CONFIG_VERSION` 保持 1）：`drop_enabled: bool`（默认 `false`，关闭时不建 socket、不展示发送入口）、`drop_device_name: Option<String>`（`None` ⇒ 计算机名，空串由应用回落；crate 最终回落 `Craftools`）、`drop_port: u16`（默认 53317，0 由应用归一为默认端口）、`drop_receive_dir: Option<String>`（`None` ⇒ 默认下载目录）、`drop_require_confirm: bool`（默认 `true`）、`drop_pin: Option<String>`（默认 `None`，空串视同 `None`，仅 4–8 位数字）、`drop_encryption: bool`（默认 `true`；关闭后退回明文 HTTP）。
  - `load()` / `save()`（原子写 `config.json.tmp` 后 rename；同目录保留 `config.backup.json`：保存时同步写备份，主文件缺失时从备份恢复并记 WARN，主文件解析失败仍回退默认且不覆盖原文件）。
- `logging`：初始化文件日志 `craftools.log`，宏 `log_info!/log_warn!/log_error!`。
- `single_instance`：命名互斥量 `Local\Craftools_SingleInstance`。
- `updater`：`check_latest(current_version) -> Result<UpdateInfo>`（可从环境变量 `CRAFTOOLS_REPO` 覆盖仓库地址以便测试）、`latest_release_page_url()`（`https://github.com/<repo>/releases/latest`，不经过 API，检查更新失败时作为手动下载入口）、`compare_versions`、`verify_sha256_file`（流式 SHA-256）、`download_and_stage`（识别安装来源与当前进程架构：便携版选 `-win-x64.zip` / `-win-arm64.zip` 并解压替换 exe，NSIS 版选 `-win-x64-setup.exe` / `-win-arm64-setup.exe` 并以 `/S` 静默覆盖安装，MSI 版选 `-win-x64.msi` / `-win-arm64.msi` 并经 `msiexec /i ... /qn /norestart` 覆盖升级；全部强制用对应架构的 `SHA256SUMS.txt` / `SHA256SUMS-arm64.txt` 按资产名校验，找不到匹配架构或来源的资产、校验条目缺失/校验失败即拒绝更新，不回退到其他架构或格式资产）、`apply_update_and_restart`（便携版替换或启动失败时回滚；NSIS/MSI 版拉起安装器后退出当前进程）。
- `autostart`：`packaged() -> bool`（当前 exe 位于 `...\WindowsApps\...` 即视为商店打包副本）、`enabled() -> bool`（读取真实生效状态）、`sync(enable) -> bool`（执行后返回系统真实状态，请求可能被任务管理器或组策略拒绝）。非打包版写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值名 `Craftools`、值为带引号的当前 exe 路径，读取时忽略引号与大小写比对；打包版走 WinRT `StartupTask`（`TaskId = CraftoolsStartup`，须与 `AppxManifest.xml` 的 `uap5:StartupTask` 一致）。应用启动时非打包版只回读真实状态，打包版每次把配置意图同步到启动任务；打包版「关于与更新」不展示手动更新（由 Microsoft Store 自动更新）。

### 3.2 craftools-index

```rust
pub struct IndexOptions {
    pub roots: Vec<PathBuf>,          // 如 ["C:\\", "D:\\"]
    pub rules: Vec<ExclusionRule>,    // 默认 + 用户覆盖后的完整规则列表
    pub whitelist: Vec<PathBuf>,      // 白名单路径
    pub data_dir: PathBuf,            // 索引根目录：manifest.json 与 chunks/ 直接放在此目录下；app 传 craftools_core::paths::index_dir()
}
#[derive(Clone, Debug)]
pub struct ExclusionRule { pub id: String, pub pattern: String, pub kind: RuleKind, pub enabled: bool, pub builtin: bool }
#[derive(Clone, Debug, PartialEq)]
pub enum RuleKind { DirName, PathPrefix }
#[derive(Clone, Debug)]
pub struct SearchResult { pub path: PathBuf, pub name: String, pub is_dir: bool, pub size: u64, pub modified: u32 /* unix secs */ }
#[derive(Clone, Debug, Default)]
pub struct IndexStats {
    pub entries: u64, pub files: u64, pub dirs: u64, pub cache_bytes: u64,
    pub scanning: bool, pub progress_scanned: u64, pub progress_total: u64,
    pub ready: bool, pub excluded_entries: u64, pub last_updated: u32,
}
pub struct SearchEngine { /* ... */ }
impl SearchEngine {
    pub fn open(opts: IndexOptions) -> anyhow::Result<Self>;     // 加载快照/初始化，不阻塞全量构建
    pub fn open_existing(data_dir: &Path) -> anyhow::Result<Self>; // 只读加载已有快照（忽略 config_hash），用于 CLI
    pub fn start(&self);                                          // 启动后台构建 + 每根一个 RDCW 监听 + 对账，幂等
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchResult>;
    pub fn stats(&self) -> IndexStats;
    pub fn rebuild(&self) -> anyhow::Result<()>;                  // 清空缓存并后台重建
    pub fn wait_until_ready(&self, timeout: std::time::Duration) -> bool; // 测试用
    pub fn shutdown(&self);                                       // 停线程并尽力把 delta 写回 chunk
    pub fn shutdown_fast(&self);                                  // 停线程并丢弃内存 delta（不重扫 chunk；供应用退出，下次启动对账恢复）
    pub fn error_count(&self) -> u64;                             // 扫描中跳过的权限/IO 错误数
    pub fn data_dir(&self) -> &Path;
}
pub fn default_exclusion_rules() -> Vec<ExclusionRule>;
pub use format::{Manifest, FORMAT_VERSION};
// 文本智能匹配（供启动器应用/命令/书签/笔记复用，返回值越低越好：0 字面量完全相等 … 6 模糊单字符容错）
pub fn match_text(haystack: &str, token: &str) -> Option<u8>; // 字面量 + 拼音 + 模糊
pub fn match_text_basic(haystack: &str, token: &str) -> Option<u8>; // 字面量 + 拼音（辅助字段不用模糊）
pub fn match_text_query(fields: &[&str], query: &str) -> Option<u8>; // 空格多关键字 AND、多字段，取最差质量
```

- `search` 在任意时刻可调用；构建/更新期间返回已生效的部分，结果按相关度/排序返回，必须线程安全（`&self`）。
- 排序：匹配质量（字面量 0..2 > 拼音 3..4 > 模糊 5..6）为主，同质量按名称升序；普通词项支持拼音全拼/首字母/多音字与模糊匹配（详见 `INDEX_FORMAT.md` §4），引号短语/路径/通配符保持字面量。
- `match_text*` 只依赖 `craftools-index` 内部的 `smart` 模块与 `pinyin` crate，不改变索引格式；启动器中的应用、内置命令、书签与笔记与文件搜索共用同一套多关键字/拼音/模糊语义（应用关键字、命令关键字、书签 URL 等长辅助字段只做字面量 + 拼音，避免模糊噪声）。

### 3.3 craftools-capture

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }
#[derive(Clone)]
pub struct CaptureOptions {
    pub save_dir: PathBuf,
    pub auto_copy: bool,     // 选区完成时是否自动复制（工具条仍可手动操作）
    pub allow_pin: bool,     // 工具条显示“贴图”
    pub on_action: Option<CaptureActionHandler>, // Arc<dyn Fn(CaptureAction) + Send + Sync>，用于回传录屏/识别结果/提示
}
#[derive(Clone, Debug)]
pub enum CaptureAction {
    Record(Rect),            // 按选区开始区域录屏
    TextRecognized { text: String, engine: String }, // OCR 识别完成（已清理中文分隔空格），engine 为实际引擎（PP-OCRv6/系统 OCR），由独立结果窗口展示
    QrDecoded { text: String },      // 选区二维码解码完成，由独立结果窗口展示
    Notice { ok: bool, text: String, reveal: Option<PathBuf> }, // 操作结果通知；reveal 为保存文件路径，供系统通知点击定位
}
pub fn ocr_available() -> bool; // 组件包 PP-OCRv6 完整安装或 Windows.Media.Ocr 可用；均不可用时浮层隐藏 OCR 按钮；二维码按钮使用内置 rqrr 始终可用
pub struct ImageBuf { pub width: u32, pub height: u32, pub data: Vec<u8> } // 预乘 BGRA
pub fn start_region_capture(opts: CaptureOptions) -> anyhow::Result<()>; // 立即返回，内部线程运行
pub fn start_region_select_for_record(opts: CaptureOptions) -> anyhow::Result<()>; // 只选区不标注，松手后通过 on_action 回传 CaptureAction::Record(rect)
pub fn pin_image_from_clipboard() -> anyhow::Result<()>;                // 立即返回
pub fn pin_image_bytes(buf: ImageBuf) -> anyhow::Result<()>;            // 直接贴图（供标注后使用）
```

- 截图浮层行为：选区建立前按 `EnumWindows` z 序感知光标下可见顶层窗口（跳过桌面/任务栏等系统壳层与 DWM cloaked 窗口，取 DWM 扩展边界），悬停高亮并支持单击选中整窗、拖动端点吸附窗口边缘；建立选区后 `Ctrl+C` 将选区合成图复制到剪贴板并关闭浮层（与工具条「复制」一致）。窗口选择逻辑位于内部模块 `winpick`，不改变上述公开 API；OCR 优先走内部模块 `ppocr`（组件包 PP-OCRv6，经 `ort` 动态加载 `onnxruntime.dll`）并回退系统 OCR，`TextRecognized.engine` 上报实际使用的引擎名。

### 3.4 craftools-record

```rust
#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub output_dir: PathBuf,
    pub fps: u32,                 // 默认 30
    pub quality: u8,              // 0..=100，默认 75
    pub region: Option<Rect>,     // None = 主显示器
    pub capture_cursor: bool,     // 默认 true
    pub audio_loopback: bool,     // 是否开启系统声音 loopback 音轨（无播放设备时忽略，录制中可动态开关）
    pub capture_mic: bool,        // 是否开启麦克风音轨（无录音设备时忽略，录制中可动态开关）
    pub show_clicks: bool,        // 是否标记鼠标点击位置（录制中可动态开关）
}
#[derive(Clone, Debug)]
pub struct RecordingInfo { pub output_path: PathBuf, pub duration_secs: f32, pub frames: u64 }
pub struct Recorder { /* ... */ }
impl Recorder {
    pub fn start(opts: RecordOptions) -> anyhow::Result<Self>;
    pub fn is_recording(&self) -> bool;
    pub fn output_path(&self) -> Option<&Path>;
    pub fn set_paused(&self, paused: bool);   // 暂停时不写帧/音频，时间戳按活动时间推进
    pub fn is_paused(&self) -> bool;
    pub fn set_mic_enabled(&self, enabled: bool); // 运行时开关麦克风音轨
    pub fn mic_enabled(&self) -> bool;
    pub fn set_show_clicks(&self, show: bool);    // 运行时开关点击位置标记
    pub fn show_clicks(&self) -> bool;
    pub fn has_audio(&self) -> bool;              // 输出是否含 AAC 音轨；编码器创建失败时回退纯视频
    pub fn stop(self) -> anyhow::Result<RecordingInfo>; // Drop 也会收尾
}
pub fn is_supported() -> bool;
pub fn mic_available() -> bool; // 系统是否存在可用的 waveIn 录音设备（无设备时界面隐藏麦克风按钮）
// 自测入口：render_synthetic_frame / selftest_synthetic（bin: record_selftest）
```

### 3.5 craftools-packs

```rust
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PackManifestEntry {
    pub id: String, pub name: String, pub description: String,
    pub kind: String, pub version: String, pub size_bytes: u64,
    pub sha256: String, pub urls: Vec<String>,
    #[serde(default)] pub depends_on: Vec<String>,
    #[serde(default)] pub requires_elevation: bool,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PackManifest { pub schema: u32, pub packs: Vec<PackManifestEntry> }
#[derive(Clone, Debug, PartialEq)]
pub enum InstallStatus { NotInstalled, Installed { version: String, path: PathBuf, size_bytes: u64 }, Downloading { progress: f32 }, Failed { error: String } }
pub struct PackManager { /* ... */ }
impl PackManager {
    pub fn new(root_dir: PathBuf, manifest: PackManifest) -> Self;
    pub fn manifest(&self) -> &PackManifest;
    pub fn root_dir(&self) -> &Path;
    pub fn entry(&self, id: &str) -> Option<&PackManifestEntry>;
    pub fn status(&self, id: &str) -> InstallStatus;
    pub fn install_async(&self, id: &str) -> anyhow::Result<()>;
    pub fn install_blocking(&self, id: &str, progress: Option<Box<dyn Fn(f32) + Send>>) -> anyhow::Result<PathBuf>;
    pub fn install_from_file(&self, id: &str, archive: &Path) -> anyhow::Result<PathBuf>; // 离线导入 zip
    pub fn uninstall(&self, id: &str) -> anyhow::Result<()>;
    pub fn builtin_manifest() -> PackManifest; // 内置 manifest（OCR 运行时/模型，资产托管于魔搭社区仓库 KrisShin/Craftools-Packs）
}
// <root_dir>/state.json 原子写入：InstalledRecord / StateFile / STATE_FILE_NAME / STATE_SCHEMA
```

### 3.6 craftools-icons

```rust
pub enum Icon { /* 56 个单色 24×24 SVG 图标 */ }
impl Icon {
    pub const ALL: &'static [Icon];
    pub fn name(&self) -> &'static str;
    pub fn svg(&self) -> &'static str; // include_str! 嵌入
}
pub struct Bitmap { pub width: u32, pub height: u32, pub rgba: Vec<u8> } // 预乘 RGBA 白色字形
impl Bitmap { pub fn tint_bgra(&self, r: u8, g: u8, b: u8) -> Vec<u8>; }
pub fn rasterize(icon: Icon, size: u32) -> Option<Bitmap>; // resvg，无文本/字体特性
pub fn rasterize_with_stroke_width(icon: Icon, size: u32, stroke_width: f32) -> Option<Bitmap>; // 按指定描边宽度（viewBox 单位）光栅化，截图工具条用 2.8 加粗
```

## 4. 关键数据流

### 4.1 搜索

1. `Alt+Space` → 热键线程 → 事件通道 → 主线程显示窗口并聚焦输入框。
2. 每次文本变化调用 `engine.search(query, limit)`（已建索引部分即时返回）。
3. 引擎内部：解析查询为词项/过滤条件 → 多线程扫描各 chunk 的热区（`name_meta`/`name_off` + 名字池）→ 普通词项按字面量 → 拼音 → 模糊分层评测（第一阶段不做模糊；仅零命中且有可模糊词项时第二阶段只收集模糊命中补位）→ 命中后用冷区字段排序/过滤 → 重建完整路径 → 返回前 limit 条。
4. 应用层合成结果由 `craftools-ui::launcher` 原生窗口逐帧绘制：结果行高固定 38px、图标底板 26px，所有状态共用同一套行几何（高亮铺满整行、图标/两行文字起点/大小与修改时间列/行尾操作区坐标均与悬停/选中无关），悬停即时命中并以 80ms 即时模式过渡底色、描边与行尾操作按钮透明度；列表滚轮由 `Ui::scroll_area` 消费并保持行命中与滚动偏移对齐。快捷算术表达式（`calc::evaluate`）置顶为首条计算结果；`note:` 前缀查询/保存快捷笔记（`%LOCALAPPDATA%\Craftools\notes.json` 原子持久化），普通查询与「笔记」分类匹配笔记正文与详细描述，新建笔记默认置顶；置顶笔记（`Note.pinned`）固定为搜索框下方的可点击复制胶囊，普通搜索仅在关键词匹配时进入候选（匹配时优先于普通笔记），不再无条件占用结果首项；`app:`/`cmd:`/`bm:`/`note:` 前缀互斥过滤；匹配到的应用（含快捷方式目标文件名/父目录别名，如微信快捷方式目标 `Weixin.exe` 使 `weixin` 命中「微信」）固定显示在结果区顶部单排格子（图标在上、名称在下，默认宽度 10 列、最窄 8 列，超额应用不进入列表与键盘导航），其余条目进入下方列表；键盘选中顶部应用格子时左右键切换应用（搜索框光标保持不动）、下键/PageDown 直接跳到下方列表首项，列表内上下/PageUp/PageDown 只在非应用条目间移动、从列表首项按上键回到上次选中的应用（无记录或已不可见时回到首个应用）；搜索项被实际打开/执行时把常用命中次数与条目展示快照（名称/详情/原始路径/是否目录）记入 `%LOCALAPPDATA%\Craftools\usage.json`（临时文件+rename 原子写，旧版缺少快照字段的条目仍可加载并按 key 后缀解析，解析失败只记 WARN 并回退空统计、不覆盖原文件，上限 500 条按最久未用淘汰），排序时累计打开/执行达到 6 次（`USAGE_PROMOTE_COUNT`）的常用项进入「常用优先」层，命中查询时排在置顶笔记与计算器结果之后、其余所有结果之前（同层按累计次数降序），未达阈值时仍在同一置顶/类型组内按次数抵消匹配等级（1–2 次抵消 1 级、3–5 次 2 级，同级再按次数排序），不再越过类型分组；置顶笔记与计算器始终最前，临时「保存为新笔记」不计入；空查询主界面在空状态上方渲染「常用」「最近」两行快捷格子（`LauncherModel.frequent_items`/`recent_items`，单排固定宽 72px 高 82px、图标固定 40px 不随窗口拉伸，每排列数按可用宽度以 80px 步进计算（默认宽度 10 个，窗口拉宽同排容纳更多、变窄减少，最多下发 32 个），常用按次数降序、最近按最近使用时间降序，跳过已失效文件、已删除书签/笔记、未注册命令与不在当前应用列表中的应用，点击发出 `LauncherCommand::ActivateQuick { key }` 由应用解析回条目并执行、同时刷新计数与最近顺序），两行分别受 `config.json` 的 `launcher_show_frequent`/`launcher_show_recent`（默认 true，旧配置缺省为开启）控制，可在设置页「启动器行为」独立关闭；应用格子与列表行优先使用系统 Shell 图标（文件取默认打开应用/关联图标，应用取快捷方式、可执行文件或打包清单徽标，按 `SHIL_EXTRALARGE` 48px 提取后转预乘 BGRA 上传，`IconCache` 按 `icon_key` 缓存 256 项 LRU）；Shell 提取统一提交到独立 STA 工作线程异步执行，UI 线程不再在绘制路径调用 `SHGetFileInfoW`/`SHGetImageList`，结果就绪后由 `has_pending_shell_icons`/`wants_repaint` 驱动下一帧消费，未就绪首帧与提取失败回退 `IconSlot` SVG 字形；顶栏、空态、关于页与示例的品牌 Logo 绘制内嵌 16–256 多分辨率 PNG 帧（按目标物理像素选最近帧），不再用 `Sparkles` 占位；笔记结果行「编辑」在内嵌编辑器展开正文+详细内容（Ctrl+Enter 保存、Esc 取消，不跳转设置页）。空查询首页改为不使用滚动区域：快捷行更紧凑（固定 72×62 格子、标题 16px、行尾 4px，某行为空时隐藏该行），欢迎区由 `empty_state_plan(avail_h)` 在宽松/紧凑两档字号与间距间切换并垂直居中，始终完整保留 Logo、标题、副标题、全部语法提示胶囊、分隔线与快捷动作（不再按高度删减内容），窗口最小高度提高至 560 以保证最小窗口下完整展示且不出现滚动条；「常用」固定项持久化在 `%LOCALAPPDATA%\Craftools\quick_pins.json`（`PinnedQuickItem { key, name, detail, path, is_dir }`，临时文件+rename 原子写，解析失败仅 WARN 回退空列表且不覆盖原文件，上限 64 项），固定项按用户顺序排在常用行最前并以 `pinned=true` 下发，「最近」行按最近使用独立展示、不因固定而被排除（`pinned` 仅表示该 key 已固定用于显示图钉状态），未固定命中项按使用次数补齐，点击经 `resolve_quick_key` 优先走固定快照（未使用过的固定文件夹也可直接打开，失效文件/应用保留快照以便取消固定）；每个快捷格子右上角绘制悬浮图钉按钮（`quick_pin_rect`，已固定为强调色实底、未固定为弱化图标），点击发 `ToggleQuickPin { key }` 切换固定，右键不再承担固定操作；「常用」「最近」两行全部格子均可拖拽重排：`QuickDragState { row, key, from, start, pointer, active, target, grab_dx, base_order }` 在移动超过 6px 阈值后才进入拖拽（按下落在图钉按钮不启动拖拽），按槽位中心 `quick_drag_target_index` 计算目标位并实时用 `quick_preview_order` 预览换位，被拖格子跟手抬升，其它格子通过 `quick_anims` 中按键记录的 `QuickSlide`（cubic ease-out 170ms，`quick_slide_position`）滑到新槽位，松手发 `ReorderQuick { row, key, to }` 并保持 `pending_order` 预览直至应用模型回包（600ms 超时回退）；拖拽进行中、动画未收敛或待回包顺序由 `LauncherHandler::wants_repaint` 驱动 20ms 帧循环继续出帧；应用侧以独立文件 `%LOCALAPPDATA%\Craftools\quick_order.json`（`QuickOrder { frequent, recent }`，临时文件+rename 原子写，解析失败仅 WARN 回退空顺序且不覆盖原文件）保存两行拖拽后的完整有效 key 序列，`quick_row_entries_ordered` 合并规则为已保存顺序中的有效 key 按用户顺序排、常用行新固定项插在最后一个已固定项之后且新未固定命中项追加末尾、最近行新使用记录置顶且已有项不因再次打开改位，固定项相对顺序由 `QuickPins::sync_order_by_keys` 同步，未固定补齐项拖动只改顺序不隐式固定；应用格子与结果行右键在窗口内打开自绘右键菜单（`LauncherRow.menu_actions` 由应用侧按条目类型与状态计算：打开、固定到常用/取消固定、定位到文件、复制路径或复制；应用另支持由 `uninstall.rs` 解析的官方卸载通道与仅 Win32 应用可用的管理员运行，文件/文件夹支持在此位置打开终端，脚本类文件（`.bat/.cmd/.ps1/.vbs/.vbe/.js/.jse/.wsf/.wsh/.hta/.py`）支持编辑与管理员运行；`LauncherState.context_menu` 保存 `ContextMenuState { index, anchor, hover }`），菜单在每帧最后绘制保证位于置顶窗口最上层：`context_menu_layout` 按最长项文字宽（176–280px）与动作分组分隔线计算几何并夹在窗口内，深色圆角面板 + 左侧图标 + 分组分隔线 + 悬停高亮；左键点菜单项发 `LauncherCommand::RowAction { index, action }` 并关闭，点菜单外或右键菜单外关闭且打开期间屏蔽底层左键/滚轮避免穿透触发；菜单键（VK_APPS）/Shift+F10 在指针或窗口中部打开选中行菜单，方向键移动悬停、回车执行，Esc 优先只关菜单不隐藏启动器，其它按键关菜单后照常处理；`window.rs` 把 `WM_RBUTTONDOWN/UP` 转发为右键 `InputEvent`；应用列表加载时在后台读取 HKCU/HKLM `Uninstall` 注册表项并为 Win32 应用解析 `UninstallString`（路径强匹配优先、唯一同名兜底，系统共享目录与非卸载器程序不参与匹配），打包应用通过 `PackageManager.FindPackagesByUserSecurityId("")` 枚举当前用户非 System 签名包；所有外部动作（管理员运行、编辑、提权 PowerShell、官方卸载器、打开终端）经短命自启代理执行，打开终端优先 `wt.exe -d` 并在缺失时回退 `cmd.exe /K pushd`；结果列表在图标右侧固定列绘制类型徽章（`RowTypeBadge`：文件/文件夹/应用/命令/书签/笔记/计算，颜色取自图标语义色并以文字兜底），名称列与列标题随徽章列右移；列几何由 `result_column_edges(row_right, text_x)` 统一定义（行尾动作区固定预留 4 个按钮 + 间隔，大小与修改时间列各 104px，名称/路径列止于大小列左侧 8px），列标题与所有结果行共用同一组边界，长路径中间省略严格限制在名称列内。
5. 状态栏显示 `stats()`：已索引条目数（`compact_entries_label` 最多四位数字或三位有效数字加一个小数点，如 774646→775k 条目、1145000→1.15M 条目）、是否正在扫描、缓存大小。
6. `Enter` 的打开动作由 app 经短命自启代理（`--internal-shell-open`，`CREATE_NO_WINDOW`）调用 `ShellExecuteW` 完成，代理发出打开请求后立即退出，使新打开的应用不再挂在 Craftools 进程树下、避免任务管理器把其进程树内存合并计入 Craftools 进程组；定位动作通过 `explorer /select,` 完成；计算结果复制数值到剪贴板，笔记项复制正文或写入新笔记；隐藏窗口时按 `keep_last_results` 决定是否清空上一次查询与结果。
7. 启动器、设置/视频编辑、独立预览与 OCR/二维码结果窗口均由 `craftools-ui` 原生 D2D/DComp 窗口承载：应用主线程通过各窗口桥下发 `LauncherModel`/`SettingsModel`/`PreviewModel` 快照并消费上行命令，搜索、索引、文件动作与配置持久化仍在应用线程执行；独立预览窗口按启动器与显示器工作区动态布局，标题带可拖动、不抢焦点，图片/文本/Markdown 在窗口线程内排版缓存。系统主题监听线程每 700ms 读取应用深浅色与 DWM 系统强调色；偏好为 `system` 时深浅色切换实时同步，各原生窗口经 `ThemeSync` 与 DWM 背景更新；界面强调色固定为 Ember 品牌色，不受系统强调色变化影响（系统强调色仅供托盘菜单等系统元素使用）。

### 4.2 截图 / 贴图

1. `F1` → 热键线程 → `craftools-capture::start_region_capture` → 独立线程截取虚拟桌面位图、显示全屏置顶浮层。
2. 拖拽选区（选区建立后可拖拽四角与四边手柄调整选区，限制在屏幕内并保持至少 4px，角手柄优先于边）→ 工具条（矩形/圆形/箭头/自由画笔/文字/马赛克/序号/取色、5 色、1–24 粗细滑动条+滚轮（马赛克为格子大小）、撤销/Delete、复制/保存/贴图/录屏/OCR/取消）；取色模式不创建标注：从原始冻结的 `screen` 缓冲采样光标像素，以 9×9 放大格（`loupe_layout` 按 DPI 缩放、优先光标右下并夹在窗口内）显示当前格式色号与快捷键提示；`PickFormat` 默认十六进制 `#RRGGBB`，按 Shift 切换为 `rgb(r, g, b)`（长按自动重复忽略、仅首次触发），按 C 或左键单击经 `copy_text_to_clipboard`（`CF_UNICODETEXT`）复制当前显示格式的色号并保持取色工具，右键或 Esc 先退出取色恢复原工具，取色期间屏蔽其余标注快捷键与滚轮；取色期间解除窗口输入法绑定（`ImmAssociateContext(hwnd, NULL)`）并安装低层键盘钩子吞掉前台浮层的 Shift 按下/抬起（首次按下投递格式切换），同时跳过 `TranslateMessage` 并吞掉取色期间的按键抬起与 `WM_INPUTLANGCHANGEREQUEST`，退出取色/关闭/重新框选时卸载钩子并恢复输入法上下文，避免 Shift 触发输入法中英文切换；序号圆标基准半径由当前笔刷线宽决定（`number_radius(stroke_px, scale)`），选中序号时调整粗细也会同步缩放；马赛克工具条图标为像素棋盘造型、固定图钉为图钉造型（`pin.svg`）→ 标注完成后可点击选中并移动、拖动角手柄缩放（Alt 中心缩放、Shift 等比，文字不显示手柄）、改色/改粗细，编辑时随命中目标切换鼠标指针（对角缩放/十字箭头/文本光标），文字可再编辑并在提交或失焦后锁定；矩形/椭圆/箭头/自由画笔由 `paint::Canvas` 的抗锯齿 SDF 直接合成到 BGRA 缓冲（`draw_annotation_aa`，浮层预览与导出共用），文字仍由 GDI 绘制；箭头三角形几何随标注线宽相对默认 4px 逻辑线宽等比缩放；批注工具下把白色十字与中心画笔预览圆合成为自定义透明度光标（`create_brush_cursor` / `render_brush_cursor_image`：圆半径对应当前物理线宽、整圆面填充当前画笔颜色并按明暗描边，且后绘制覆盖十字中心；悬停工具条/已有标注/手柄及文字工具时回退系统指针；粗细、颜色或工具变化时 `invalidate_brush_preview` 重建并立即应用，无需移动鼠标）；结果写入剪贴板（CF_DIB + PNG）并/或保存 PNG 到 save_dir；「录屏」经 `on_action(CaptureAction::Record(rect))` 复用当前选区进入录制倒计时；点击「复制」成功、「保存」成功或「取消」后均关闭截图面板，「保存」成功发送携带文件路径的 `Notice`（主窗口隐藏时用托盘气泡提示，点击气泡定位文件），`OCR` 用选区无标注原图优先调用组件包内 PP-OCRv6（动态加载 `onnxruntime.dll` 与检测/识别 ONNX 模型，结果经 `tidy_ocr_text` 清理中文分隔空格）；组件包未安装、加载或推理失败时回退 `Windows.Media.Ocr`（按 `OcrLine` 保留换行并清理分隔空格），经 `CaptureAction::TextRecognized { text, engine }` 关闭浮层后交给独立结果窗口（结果窗口提示行显示实际引擎；两引擎均不可用时按钮不显示）；结果窗口上半部是可编辑多行文本域，下半部将文本拆成可点选/拖动选择的“大爆炸”词块，用户按需复制全文或选中词语，不再自动写剪贴板；`二维码` 调用 `rqrr` 解码选区（正常/反色/小区块 2× 放大），经 `CaptureAction::QrDecoded` 打开同一结果窗口，链接可直接打开。工具条位置由 `toolbar_layout_rect(sel, anchor, ...)` 决定，`anchor` 为选区完成时的鼠标释放点（`Overlay.sel_release`，拖拽为起止坐标的释放端，整窗单击为点击位置）：小选区按释放点位于选区上/下半边优先放选区外侧上方/下方并水平以释放点居中（钳制屏幕内）；选区面积达到屏幕一半或外侧都放不下且能容纳工具条时放在选区内部靠近释放点的位置（优先释放点下方/上方，再回退到释放点所在角落，内缩 8 逻辑像素）；选区完成后工具条位置即锁定（`Overlay.toolbar_fixed_origin`），再次拖动选区边缘/角调整大小时仅重绘选区并保持工具条原地不动，只有重新框选新选区才重新定位；工具条只绘制在浮层上，不进入最终合成图。工具条图标经 `draw_svg_icon` 以 2.8 描边宽度光栅化（原始 SVG 为 2），小尺寸下更清晰。
3. `F3` → 读取剪贴板图片 → 创建置顶贴图窗口（以光标为中心，滚轮缩放，拖动移动，Esc/双击关闭，右键菜单）；截图工具条「贴图」合成选区图后以原选区左上角屏幕坐标创建贴图窗口（原位出现、不跟随鼠标，超出工作区 80% 时等比缩小并夹回工作区）。
- 长截图（`craftools-capture::scrollshot`）：隐藏冻结浮层后按 140ms 定时抓取选区，同时在浮层线程安装低层鼠标滚轮钩子（`WH_MOUSE_LL`）与键盘钩子（`WH_KEYBOARD_LL`）——滚动时只把带符号 wheel delta 通过 `WM_APP_LONG_WHEEL` 投递回浮层并立即返回，浮层收到后立即抓一帧刷新重叠标记并重置轮询计时。匹配把每行切成最多 24 个水平块（`BlockSig { hash, weight }`：块内原始像素精确哈希 + 内容参考权重 0–4）。权重按块内 32 档亮度直方图取主导背景，统计与背景亮度差 ≥16 的墨迹像素覆盖率，并要求存在相邻亮度差 ≥12 的锐利边缘：纯色/平滑无边缘块权重 0，单线或 ≤2 墨迹像素权重 1，小装饰/低覆盖权重 2，稀疏文字/图形权重 3，密集内容权重 4。一行按权重比较：有内容块取两侧较大权重计入总权重，哈希一致则计入一致权重，要求一致权重占比 ≥60% 且一致总权重 ≥3，单根线/小装饰无法单独作为一行匹配证据；行是否算有内容需至少一个权重 ≥2 的块且总权重 ≥3（精确匹配使用）；位移估计与容错剖面不依赖块权重，按有符号偏差绝对值 ≥4 的采样列筛选。由此容忍滚动条、固定侧栏/页眉页脚与光标闪烁，同时避免大片留白上的分隔线或零散装饰主导判重。若新旧帧同位置有纹理采样列（两侧任一偏差绝对值 ≥4）的有符号偏差剖面平均差 <8（只对有纹理列求平均，避免暗色/白底稀疏页面的大片纯背景列把不同文字行的差异稀释成「未滚动」；同时容忍整体亮度漂移、动图/视频/光标闪烁造成的局部变化），视为画面未滚动：轮询中计入稳定帧、拼接时返回 `Unchanged` 并推进上一帧签名，不再打断稳定判定或误报「未找到重叠」；整帧判稳包含固定栏时再用去栏后的中部行或是否存在有效滚动位移复核，避免宽固定侧栏把真实滚动误判为静止。滚轮估算仅作预期位移提示：按 `SPI_GETWHEELSCROLLLINES`（每格 120 为 1 格 × 系统行数 × 20 逻辑像素 × DPI，整页滚动按选区高度 90%）计算 `wheel_hint`，在候选位移匹配数相同时用于择优，真实位移仍由像素行匹配确定。精确匹配失败时做分类式有符号偏差位移估计：`FrameSig` 记录每行相对行中位亮度的有符号偏差（纯背景列为 0，文字列保留亮/暗极性），只比较偏差绝对值 ≥4 的采样列；每行先扣除采样列差值中位数的行级偏移（归一化整体亮度漂移与固定侧栏改变行中位数带来的基准变化），并允许与相邻旧行 1/2 混合以容忍小数像素滚动。逐行扫描候选位移 1..可滚动高度（谷底窄，不能跨步），每候选保留列平均误差最低的 50% 列以忽略固定侧栏/滚动条/宽动画列（可滚动高度 >256 时行距 4、>64 时 2、否则 1；最多 32 个采样列）；取误差最低的最多 8 个谷底（间隔 ≤4 去重）各自 ±6 精化，按 `0.6*mean + 0.4*median` 排序，滚轮提示在 `max(scrollable/4, 32)` 内且分差 <4 时优先提示轨迹。随后对最优位移 ±24 内检查新帧内容区顶部最多 100 行有纹理行的接缝误差中位数：≤16 或 ≤0.6 倍 ±2..4 邻域最小值（深坑吸附）才确认；全局 `mean > 40 且 median > 16` 拒绝。仍失败再用有符号偏差 + 行偏移的固定容差剖面匹配兜底（单点容差 3、行内 13/20、整体 7/10）。成功后仅追加新帧内容区底部 `shift` 行；内容区没有有效位移时不再拒绝，而是 `DirectConcat` 首尾直连：从新帧顶栏下沿起向下最多 6% 高度找第一行有纹理内容（跳过新帧顶栏与顶部留白），接到结果底部（不含底栏）；纯色/无纹理帧返回 `NoOverlap`，超限返回 `HeightLimit` 并保持结果不变。滚动过程中 `overlap_preview(sig, hint)` 相对上一张已拼接帧算出当前选区顶部已与上一屏重叠的行数（`height - fixed_bottom - shift`，无固定底栏时即 `height - shift`），以位于选区内、屏幕上可见但通过 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 从抓屏排除的分层覆盖窗显示顶部绿色半透明遮罩（alpha 70）、绿色分界线（alpha 236）与「上一屏已有」深绿圆角标签（alpha 240）；覆盖窗首次出现后在长截图期间保持常亮，不随每次拼接隐藏/重显（避免自动滚动时闪烁），高度由独立 16ms 定时器按指数阻尼平滑跟随目标重叠行数（`advance_overlap_rows`，约 60fps 缩放动画），未滚动/匹配失败时保持上次覆盖高度，仅在停止/取消/完成时隐藏。选区四角外侧常驻四个独立分层 L 形标记窗（`SetWindowRgn` 由两条矩形臂合成，按 DPI 取 16px 臂长/4px 粗，位于选区外不进入抓屏），与蓝色外边框、玻璃控制条一同隐藏/清理；长截图全部提示窗（控制条、外边框、四角、重叠遮罩/分界线/标签）创建后均设置 `WDA_EXCLUDEFROMCAPTURE`——Windows 11 DWM 下仅 `BitBlt` 不带 `CAPTUREBLT` 仍会抓到置顶分层窗，曾导致绿色「上一屏已有」遮罩被截进最终长图，设置后抓屏恢复底层真实页面内容。控制条含「自动/暂停/继续/已停止」按钮：自动滚动每次目标位移调整为选区高度的约 1/3（早期 1/2 在应用实际每格像素高于估算时容易一次滚过可见区而失去重叠），启动时把光标移到选区中心并通过 `SendInput` 按每格 120 拆分注入滚轮事件；未校准时保守按每行 36px × 系统行数 × DPI（每格至少 96px × DPI）估算，宁少滚不多滚，每轮拼接后用实测 `shift / 发送 wheel 单位` 校准“每单位对应像素”（常规 0.7 实测 + 0.3 旧值平滑；若实测超过目标 1.25 倍则直接用实测值并再放大 8% 以立即缩小下轮步长；无重叠直连时暂停并把估计放大 1.6 倍）；发送后 950ms 内仍停在基准帧记为一次未滚动，连续 2 次判定触底并置为不可继续（`Finished`，按钮禁用），拼接后等待 140ms 再发下一轮。自动滚动期间键盘/鼠标钩子把任意真实输入投递为 `WM_APP_LONG_USER_INPUT`（忽略 `LLMHF_INJECTED` 的自动滚轮及启动后 260ms 内的鼠标松开，避免启动点击立刻误暂停）：任意键或鼠标移动/点击立即暂停（`Paused`，已截取结果保留，按钮变「继续」；自动滚动中第一次 `Esc` 只暂停，暂停或普通状态下 `Esc` 取消长截图），暂停期间可手动滚轮继续拼接，也可点击「继续」从当前位置恢复自动滚动；达到高度上限同样置为不可继续。固定顶/底栏识别：先按整列同位置平均亮度差排除固定侧栏列，再逐行比较同位置剖面平均亮度差 <6 找顶/底连续固定行（带内允许连续 4 行动态图标/时间/光标等非固定行，且至少一半行真正固定，并要求固定带内至少 2 行含文字/图标/边缘纹理：暗色稀疏页面底部大片纯背景行同位置差也是 0，不能单独构成固定栏），半透明悬浮输入框/dock 由水平强边（相邻剖面差 >25）位置的边缘 Jaccard（≥0.40、≥4 条边、允许 1 行断点、连续 ≥3 行，带 2.5% 圆角/阴影留白；采样 <32 或中部行平均 Jaccard ≥0.30 时禁用）兜底；灰度差已逐行给出精确边界时直接采用、不叠加 Jaccard 留白，避免误裁内容行。单侧最多占选区高度 30%、中间内容至少保留 30%，否则不启用；精确/位移/容错匹配、静止判定与 `overlap_preview` 都在去栏后的内容区工作，避免固定栏把有效匹配比例拉低而一直提示「未找到重复」。首次识别到底部固定栏后从首帧结果末尾裁掉一次并从后续追加段中排除（只追加新帧可滚动内容底部 `shift` 行），顶栏只保留在长图顶部一次，`overlap_preview` 的重叠覆盖高度也不包含底栏；直连时同样跳过新帧顶/底栏。长截图模式下外边框与四角标记窗不再穿透鼠标，悬停显示对应缩放指针，按住拖动可实时调整选区（与普通截图相同的手柄命中与最小 4px/屏幕内约束，拖拽期间暂停抓帧与自动滚动），松手时若选区变化则停止并立即按新选区重启长截图抓取首帧。

### 4.3 录屏

1. `F9`（或截图工具条「录屏」）→ 未录制时先通过 `craftools-capture::start_region_select_for_record` 进入选区浮层（不展示标注工具，松手回传 `CaptureAction::Record(rect)`），随后 `craftools-app::record_ui::start_countdown` 创建分层叠加窗：选区外侧 4px 状态色边框（倒计时琥珀 / 录制红 / 暂停橙）、居中 3 秒倒计时（`Esc` 或右键取消）与悬浮控制条（停止/暂停继续/麦克风/系统声音/点击标记；无 waveIn 录音设备时隐藏麦克风按钮，WASAPI loopback 默认开启，无播放设备时置为不可用）。
2. 倒计时结束经 `AppEvent::RecordCountdownDone` 回到主线程调用 `Recorder::start`（线程：GDI 采集帧 → 可选点击圆环叠加 → Media Foundation SinkWriter H.264 + 可选麦克风 PCM 与 WASAPI loopback 系统声音混音 AAC → MP4）；控制条与 `F9` 通过事件切换暂停/麦克风/系统声音/点击标记或停止保存，`AppEvent::RecordStopRequested` 结束录制后销毁叠加窗。
3. 录制结束发送 `AppEvent::RecordingFinished`，成功时 `CraftoolsApp::open_record_manager` 探测媒体信息并加载首帧预览后进入设置「视频编辑」页面：单列预览 + 片段时间轴 + 导出设置（MP4/GIF 格式、导出画质、GIF 帧率、排除音轨）；同时发送「录屏已保存到 <路径>」托盘气泡，点击气泡在资源管理器中选中该文件；支持系统文件对话框多选视频及「添加视频」追加片段，每个片段保存独立源裁剪范围 `[source_in, source_out]`——时间轴顶部点阵手柄拖动整段换序、片段两端手柄独立裁剪头尾、播放指针处「剪断」拆分为两段（同一源文件可多段），预览/缩略图按各段有效时长与源范围解析；导出调用 `craftools-record::editor::export_recording_segments`（按各段独立源范围裁剪后顺序拼接，`plan_clips` 保留跨段输出偏移与音轨同步；MP4 目标码率以源视频实际码率设上限）在后台线程执行，经 `AppEvent::RecordExportFinished` 回到 UI 线程更新结果。D2D 前端阶段 5 起视频编辑与设置页由 `craftools-ui::settings` 原生窗口承载：应用线程通过 `SettingsBridge` 下发 `SettingsModel` 快照并消费 `SettingsCommand` 命令，预览帧/胶片缩略图以共享像素的 `BgraImage` 经 `ImageCache` 转 D2D 位图；时间轴裁剪/换序/拖动定位在原生窗口状态中即时反馈并回传命令，文本编辑由原生窗口本地持有，仅在失焦或点击动作按钮时提交文本，应用通过 nonce 通知重置缓冲区；系统目录/文件选择对话框挂起期间桥接 `modal_active` 阻止失焦自动隐藏。
4. 录制期间托盘提示/状态变化与日志记录区域尺寸/音轨/麦克风/系统声音/点击标记；失败时通知 UI 并关闭叠加层。

### 4.4 组件包与更新

- 设置页“组件包”调用 `PackManager`：状态来自 `%LOCALAPPDATA%\Craftools\packs\<id>\<version>\`；内置清单的下载地址指向魔搭社区仓库 `KrisShin/Craftools-Packs`（`resolve/master/<id>-<version>.zip`），清单副本与 SHA-256 见仓库内 `manifest.json`。
- OCR 接入：`craftools-capture` 的 `ppocr` 在首次 OCR 时探测 `packs/onnxruntime-cpu/*/onnxruntime.dll` 与 `packs/ppocr-mobile/*/PP-OCRv6_{det,rec}_small.onnx`，齐全即通过 `ort` 动态加载 ORT 1.20.1 并缓存引擎，无需重启；缺失/失败回退系统 OCR。
- “检查更新”调用 `craftools-core::updater`；MSIX 打包副本不提供手动更新（exe 位于受保护的 WindowsApps 下无法自我替换），由 Microsoft Store 自动更新。直连 GitHub API 失败时「关于与更新」页在失败状态额外提供「打开发布页」按钮，点击后由浏览器打开仓库最新 Release 页面（不自动跳转）；数据目录与日志文件两行行尾各有一个图标按钮，点击分别打开数据目录、在资源管理器中定位日志文件（日志尚未生成时打开日志目录）。

### 4.5 窗口玻璃、拖动与设置页

- 玻璃合成：`WindowHost` 创建 `WS_POPUP | WS_EX_NOREDIRECTIONBITMAP` 无边框窗口；每个窗口以 WinRT `Windows.UI.Composition` 承载一条预乘 flip-sequential 交换链（每线程 `CreateDispatcherQueueController(DQTYPE_THREAD_CURRENT, DQTAT_COM_NONE)` + `Compositor` + `ICompositorDesktopInterop::CreateDesktopWindowTarget(hwnd, true)` + 相对尺寸 1×1 的 `ContainerVisual` 根节点），合成树自底向上为 `HostBackdrop` 实时模糊层（`CreateHostBackdropBrush` 的 `SpriteVisual`，配合 `DWMWA_USE_HOSTBACKDROPBRUSH=1`）与 D2D 内容层（`CreateCompositionSurfaceForSwapChain`，透明清屏 + 自绘圆角玻璃和控件）；不再启用 DWM 原生背景材质（统一 `DWMSBT_NONE`，避免固定不透明度的系统背板造成模糊 0→1% 从透明跳到不透明；`DWMWA_USE_IMMERSIVE_DARK_MODE` 仍决定系统深色偏好），`DWMWA_USE_HOSTBACKDROPBRUSH` 设置失败时底层模糊层保持隐藏并退化为透明着色玻璃。两侧共用同一套通透玻璃层级：窗口背景为纯色不透明底板（深色紫黑曜石 18,16,24 alpha 255，浅色暖象牙白 250,246,240 alpha 255，默认 50% 不透明度下不透出桌面壁纸，低于 50% 才显露底层模糊），panel 深色 alpha 188–214、floating 228–240，浅色 panel 214–232、floating 238–246；启动器顶栏扁平化并在顶部绘制 2.5px 珊瑚→琥珀能量线，搜索框高 48px（聚焦时渐变环描边），结果面板与设置卡片圆角 16px，设置侧栏 204px、导航当前项为实心珊瑚→琥珀渐变胶囊，材质 alpha 再乘以 `glass_opacity_factor(background_opacity)`（默认 50 → 1.0，0 → 0.15，100 → 3.2）；实时模糊强度由 `backdrop_layer_opacity(opacity, blur) = (1-(1-blur/100)²) × min(glass_opacity_factor(opacity), 1)` 写入最底层 HostBackdrop 视觉的 `SpriteVisual.Opacity`（blur 0% 为 0，1% 约 0.02，60% 约 0.84，100% 为 1.0；不透明度与模糊共同作用于该底层，并且 D2D 不再叠加任何磨砂白雾，`Palette::with_glass_blur` 只记录偏好）；DWM 圆角属性不可用时自动退回 `SetWindowRgn` 圆角区域。主题经 `ThemeSync` 跨线程同步深浅色、毛玻璃、背景不透明度/模糊与系统强调色到各原生窗口，重应用 DWM 属性、更新 HostBackdrop 视觉不透明度、以 `Palette::with_glass_tuning` + `with_glass_blur` 重建 `Palette` 并重绘。
- 玻璃边框抗锯齿：自定义渐变底板与方向性亮边网格按圆角半径自适应加密圆弧采样（每角 8–32 段），并在轮廓外扩 0.85px 的透明羽化环（渐变网格外圈与亮边外环顶点 alpha=0），替代固定 6 段无羽化多边形网格；玻璃卡片、按钮、输入框、复选框与徽章统一受益。
- 设置页「索引状态」卡片：标题行整合状态徽章与右上「重建索引」按钮；条目/文件/目录/缓存改为四列嵌入玻璃指标瓦片（千分位计数与 MB 缓存）；跳过排除项徽章与操作说明合并到底部提示行；排除规则滚动区按 26px 行高 + 6px 间距精确设置 160px 高度，完整显示 5 行避免半截文字。
- 窗口显隐：全部界面由 `WindowHost` 原生窗口承载，创建时 `visible=false` 保持隐藏；显示使用 `ShowWindow(SW_SHOW)` + `AttachThreadInput` 置前（预览窗口用 `SW_SHOWNA` 与 `WS_EX_NOACTIVATE` 不抢焦点），隐藏使用 `ShowWindow(SW_HIDE)`，无视口淡出/首帧闪现并释放图形设备/呈现目标与窗口缓存；预览首次显示时按启动器所在显示器工作区计算物理像素位置与尺寸（`PreviewLayout` + `WindowHost::set_bounds_px`），此后位置由 Win32 窗口自身保留；LocalSend 接收确认模态打开时设置窗口通过 `WindowHost::centered_bounds_px` 临时收缩为按内容自适应的紧凑小窗（宽 640，高度由 `incoming_dialog_size` 估算内容行数，短文本消息约 289 DIP，长文本预览限制约 180 DIP 后滚动）：收缩前先调用 `WindowHost::set_min_size(0, 0)` 解除设置页 `WM_GETMINMAXINFO` 的 760×520 最小跟踪限制（否则 `SetWindowPos` 被夹回大窗，未绘制区域露出 DWM 背景形成大块灰黑底），设置 bounds 后把最小尺寸设为模态尺寸，关闭时先恢复 `MIN_WIDTH`/`MIN_HEIGHT` 再恢复原 bounds；窗口只绘制一张填满窗口的低不透明度主题着色玻璃卡片并乘以 `glass_opacity_factor`，不再绘制外窗玻璃边框容器（卡片着色 alpha 合并原先外窗+卡片两层厚度：深色顶 88/底 119、浅色顶 75/底 102），实时模糊由窗口最底层 HostBackdrop 层透出，内容变化时按新高度重新居中。
- 退出路径：`AppEvent::Quit` 先停录屏、保持唤醒与 `SearchEngine::shutdown_fast()`（停止后台线程并丢弃内存 delta，不再同步重扫大 chunk，避免界面线程阻塞数秒），再等待托盘线程完成图标移除/热键注销（最多 300ms）并直接退出进程；丢弃的增量由下次启动的目录 mtime 对账重新发现。`SearchEngine::shutdown()` 保留给 CLI 等需要落盘 delta 的调用方。
- 窗口拖动：各原生窗口在 `WindowOptions.drag_band` 指定的顶栏区域由 `WM_NCHITTEST` 返回 `HTCAPTION` 走系统移动，右侧关闭/操作按钮区域通过 `drag_exclude_right` 排除；窗口样式不含 caption，不进入 egui 式逐帧拖动。
- 设置页「搜索索引」仅展示索引统计/进度、重建按钮与跳过搜索黑名单（排除规则），不展示或增删索引根目录；快捷键列表使用固定行高居中布局。
- 内存显示口径：页脚与状态栏通过 `winutil::process_private_working_set_bytes`（`PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`）读取活动专用工作集并缓存 1 秒，与任务管理器「内存」列一致；共享 DLL/驱动代码页与索引文件映射页不计入该数值。GPU 专用显存独立统计。
- 低风险内存优化：预览图像最大边长 `preview::MAX_TEX_DIM = 1024`（图片/视频帧/PDF/BGRA 帧统一经 `fit_dimensions` 限制，共享 `BgraImage` 峰值约 4 MB，原生 `ImageCache` 按条目数 96 与总像素字节 24 MiB 双重上限 LRU 淘汰；预览窗口切换图片、切到非图片内容或隐藏时清空图片/文本/Markdown 排版缓存，设置窗口离开视频编辑页或隐藏时清空视频位图）；截图浮层只保留原图 `screen` 与后台 DIB 两份全屏缓冲，`compose_back` 每帧用 `dim_screen_into` 压暗写入；`RecordManagerState.filmstrips` 源视频缓存上限 32 项按 LRU 淘汰；`IconCache` 的 SVG 位图与 Shell 图标位图分别以 512/256 项 LRU 及后台 Shell 提取结果 256 项 LRU 限制；`WindowHost::hide()` 释放 D3D/D2D/DComp 设备与呈现目标并清空 `UiState` DirectWrite 文本格式缓存，再次显示时延迟重建；`cleanup_chunks_dir` 清理未引用的 `.craftoolsc` 与 `.tmp` 残留文件；阶段 7 移除 eframe/egui/glow/winit 依赖并为原生窗口实现延迟 `GfxDevice` 创建。
- 字体内存：原生窗口全部使用系统 DirectWrite 字体（微软雅黑 UI / Consolas），不再加载或映射字体文件到进程私有内存；egui 的 `setup_fonts`/`map_font_static`/`FontData` 路径已随阶段 7 移除。
- 设置页原生窗口（阶段 5）：`craftools-ui::settings` 提供左栏 10 个分页（外观/启动器与书签/搜索索引/截图与录屏/视频编辑/LocalSend/保持唤醒/组件包/快捷键/关于与更新）、品牌顶栏与底部状态栏；卡片、按钮、输入框、胶囊与徽章统一走即时模式控件与 `IconSlot` 图标表，主题经 `ThemeSync` 实时同步。视频编辑页的预览帧与胶片缩略图以 `BgraImage` 跨线程共享，`ImageCache` 在原生窗口线程内按图像 id 缓存 D2D 位图（上限 96 项 / 24 MiB，LRU 淘汰，离开视频编辑页或窗口隐藏时主动清空）。应用侧 `settings_window.rs` 只负责线程生命周期与唤醒回调；`settings.rs` 同步模型并处理命令。旧 egui 设置页/启动器/预览代码与 eframe 离屏光栅化已在阶段 7 删除，`render.rs` 改为调用原生 `draw_launcher_window`/`draw_settings_window` 离屏出图。
- 独立预览与 Markdown（阶段 6）：应用 `preview.rs` 只负责内容加载与缓存（图片/文本同步读取，视频帧/PDF/Office/音频/压缩包由后台线程加载，结果绑定路径与修改时间），`preview_window.rs` 将选中项与 `PreviewContent` 映射为 `PreviewModel`、按启动器与显示器工作区计算物理像素布局并管理 `PreviewBridge` 命令（关闭/打开本地文件/解析相对链接后打开网址）；`craftools-ui::preview` 绘制标题栏、打开按钮、图片/文本/Markdown 滚动区，`craftools-ui::markdown` 解析标题/段落/强调/行内代码/链接/代码块/引用/列表/任务/分隔线/表格，以 DirectWrite 测量换行并逐段按样式绘制，链接命中区域可点击回传 URL。
- 保持唤醒：`AwakeController::set_for` 先同步共享状态再异步发送工作线程命令（工作线程失败会纠正为 Off/supported=false）；所有唤醒变更入口（设置页、托盘菜单、启动器/热键）调用 `CraftoolsApp::sync_awake_tray_state` 立即刷新托盘共享快照（含按配置启用的定时项 `options`）。配置 `awake_options`（`AwakeOption { minutes, enabled }`，旧配置缺省默认 30/60/120/240/300/480 全部启用）决定托盘二级菜单动态条目（固定保留「关闭」「永久」），设置页可启停、删除并按天/小时/分新增选项；`tray_awake_item_checked` 将 `None`/`Some(0)` 统一视为永久；`resolve_awake_start_mode` 确保托盘选择时长时始终以非 Off 模式开启，`awake_minutes_label` 支持天/小时/分钟组合标签。持久化：所有开关入口同步写 `config.awake_enabled` 与 `awake_mode`/`awake_minutes`，设置页未开启时改选模式或时长也立即写入配置；启动时 `restore_awake_plan` 在 `awake_enabled` 为真且模式有效时调用 `awake.set` 恢复（定时仍按系统空闲重新计时），主循环检测到从开启变为关闭（空闲到期或系统拒绝）时写回 `awake_enabled=false` 并提示，避免下次启动误恢复。
- LocalSend 文件互传（M2）：`crates/craftools-drop` 提供 LocalSend v2.2 协议能力（HTTPS 自签 ECDSA 证书 + 指纹 pin、UDP 多播发现 + 网段回退扫描、/register /prepare-upload /upload /cancel、SHA-256 校验、PIN 限流、`.craftools-part` 临时文件原子发布且不覆盖同名文件）；服务端支持 `Transfer-Encoding: chunked` 请求体（部分手机端上传文件不带 Content-Length，按声明大小校验实际字节数，仍拒绝其他传输编码与 chunked+Content-Length 混用）；接收文字消息时识别单文件 `text/plain`（或空 MIME 的 `.txt`）且 `preview` 为 ≤64 KiB 原始 UTF-8 文本的请求，不写入接收目录（一次性传输，`IncomingFinished.files` 为空）并向发送端返回 HTTP 204 跳过文件上传，`IncomingRequest::inline_text_preview`/`IncomingFinished.inline_text` 把文本带到界面与结果；应用侧 `drop.rs` 负责配置解析（名称/端口/目录/PIN 校验）与后台启停 `DropService`，接收事件泵更新快照并在重启时以递增世代号丢弃旧事件；收到 `IncomingRequest` 时切到设置「LocalSend」页并置前窗口，设置窗口通过 `WindowHost::centered_bounds_px` 收缩为按内容自适应高度的紧凑对话框（收缩前解除 `WM_GETMINMAXINFO` 最小尺寸并在关闭时恢复；短文本消息约 289 DIP，卡片填满窗口，深/浅主题均为低不透明度着色玻璃，`modal_glass_spec`/`modal_recessed_spec` 随 `glass_opacity_factor` 缩放，实时背景模糊由窗口最底层 HostBackdrop 层透出）展示发送方/文件列表或文字预览/倒计时，整单接受或拒绝（Esc 拒绝），不再绘制全屏深色遮罩，待确认期间通过 `SettingsBridge::incoming_modal_active` 阻止失焦自动隐藏；接受后或发送开始时切换/弹出同一紧凑对话框展示传输进度（接收自动模式由首个进度事件触发），完成或失败后保留结果与「复制文字/打开所在文件夹/关闭」入口直到用户手动关闭，期间同样阻止失焦自动隐藏；文字消息接受后将完整文本复制到剪贴板并保留「复制文字」入口，普通文件按原有接收保存流程，结果条提供「打开所在文件夹」但不自动打开；设备/文件列表用 `friendly_file_kind` 显示类型标签；发送文件走系统多选文件对话框，进度按 session 聚合、可取消，401 时在页内提示补输 PIN 重新发送（不自动盲目重试），连接失败文案附加防火墙专用网络提示。设置页「LocalSend」页仅文案与控件反映能力：总开关关闭时隐藏设备/发送入口，端口占用或启动失败时展示错误并隐藏发送入口，不提供二维码/网页分享或暗示 AirDrop；页面采用紧凑布局（标题/说明后状态徽标与总开关同行，设备名称与端口同行，PIN 与接收确认同行，加密选项与关闭提示同行），设备行 46px 与进度行 46px 收紧留白。
- 托盘右键菜单：固定显示精简名称的 搜索 / 截图 / 保持唤醒 / 设置 / 退出，其中「搜索」「截图」与可选「LocalSend」显示当前绑定的全局快捷键列，其余固定项与可选功能不显示快捷键列；菜单项使用 `MF_OWNERDRAW` 自绘（`WM_MEASUREITEM`/`WM_DRAWITEM`，24 DIP 行高按窗口 DPI 缩放，左侧 24 DIP 留白容纳矢量勾选，右侧预留快捷键列与子菜单箭头），使用系统 `COLOR_MENU`/`COLOR_HIGHLIGHT` 配色，菜单字体按窗口 DPI 通过 `SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS)` 读取 `lfMenuFont` 后用 `CreateFontIndirectW` 创建（失败回退 `SystemParametersInfoW` 与 ClearType 微软雅黑 UI），内容、顺序、勾选与二级菜单与原版完全一致；`AppConfig.tray_menu_items: Vec<String>`（`#[serde(default)]`，默认空）由 `TrayAwakeState.menu_items` 快照同步，经 `TRAY_MENU_OPTIONAL_ACTIONS`（`drop`/`pin`/`record`/`theme`/`rebuild`/`update`，菜单紧凑名 LocalSend/贴图/录屏/切换主题/重建索引/检查更新）按固定顺序过滤插入到截图与保持唤醒之间；其中 `drop`（LocalSend）默认不勾选、不绑定全局热键，勾选后无论服务是否开启都常驻菜单（`TrayAwakeState.drop_enabled` 仅用于勾选显示），点击经 `AppEvent::ToggleDrop` 直接切换开启/关闭并持久化 `drop_enabled`，不再打开设置页；`drop` 全局热键动作（默认空）与托盘项共用该切换路径；设置页「快捷键」的「托盘右键菜单」分组勾选增删，立即持久化并刷新托盘快照。
- 系统通知开关：`AppConfig.notifications_enabled`（默认 `true`，`#[serde(default)]` 兼容旧配置）控制全部系统托盘气泡；`CraftoolsApp::notify_tray_reveal` 在关闭时统一提前返回，不再调用 `TrayControl::notify*`/`Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)`，截图保存、录屏保存、保持唤醒、LocalSend 启动/接收/发送与托盘快捷开关仅在应用内状态栏/结果面板反馈；错误对话框等显式阻塞提示不属于托盘通知。设置页「外观」新增「系统通知」卡片与「关闭通知模式」复选框，切换立即写回配置。
- 背景外观调节：`AppConfig.background_opacity`（0–100，默认 50）与 `background_blur`（0–100，默认 60，0 关闭 / 1–100 逐级增强实时背景模糊）均为 `#[serde(default)]`；`Palette::with_glass_tuning` 按 `glass_opacity_factor`（≤50：0.15 + (o/50)×0.85；>50：1.0 + ((o-50)/50)×2.2）仅缩放 window/panel/floating/recessed 等背景材质 alpha，强调色与控件不缩放；`Palette::with_glass_blur` 仅记录偏好，不再在 D2D 材质上叠加白雾；窗口最底层 HostBackdrop 视觉按 `backdrop_layer_opacity(opacity, blur)` 连续显影实时背景模糊，`WindowOptions.backdrop_opacity`/`backdrop_blur` 在首次创建与每次显示重建呈现目标时应用，`WindowHost::set_dwm(dark, backdrop, opacity, blur)` 在主题快照变化时热更新该底层；系统 DWM Acrylic/Mica 始终关闭，避免 0 透明、1% 不透明的断崖并让不透明度与模糊两个滑块共同控制同一底层背景层；`ThemeSync::set_glass_tuning` 跨线程携带两个调参并触发所有原生窗口重应用 DWM、底层模糊层与重绘；设置页「外观」新增「背景外观」卡片，两个 `ui.slider` 实时发送 `SettingsCommand::SetBackgroundOpacity`/`SetBackgroundBlur`（数值显示 `{v}%`、模糊 0 显示「关闭」、1–33 显示「轻」、34–66 显示「中」、67–100 显示「强」），应用侧夹取 0–100 后写配置、同步窗口并持久化。

## 5. 错误处理与降级

- 索引：任何权限拒绝/读取失败计入错误数并跳过，不中断整体；快照损坏 → 丢弃重建该块。
- 截图/贴图/录屏不可用（无显示器会话、API 失败）返回 `Err`，app 在状态栏/托盘气泡提示，不崩溃。
- 关键后台线程（索引构建/监听/对账/delta worker）以 `catch_unwind` 包裹，避免单个线程 panic 杀死主进程；Win32/GDI 对象遵循 `HGDI_ERROR` 契约并在销毁前恢复。

## 6. 构建与发布

- `cargo build --release -p craftools-app` 输出 `Craftools.exe`；`scripts/build.ps1` 拷贝 exe + `LICENSE` + `README.md` 到 `dist/`。
- 应用图标与版本资源：`crates/craftools-app/build.rs` 在构建期调用 Windows SDK `rc.exe` 编译 `assets/icons/craftools.ico`（资源 ID 1）及版本信息为 `.res`，通过 `cargo:rustc-link-arg-bins` 链接进 exe；运行时 `winutil::app_icon()` 用 `LoadIconW` 加载并设置到托盘（`NICON`）与主窗口（`WM_SETICON`）。界面内嵌 `assets/icons/craftools-{16,20,24,32,40,48,64,128,256}.png`，`IconCache::draw_brand_logo` 按目标物理像素选择最接近帧绘制到顶栏、空态、关于页与示例；窗口标题/托盘提示为 `Craftools · TopUtils`。
- 发布资产命名约定：便携 `Craftools-v<version>-win-x64.zip`（内含 `Craftools.exe`、`LICENSE`、`README.md`）与 `SHA256SUMS.txt`，NSIS `Craftools-v<version>-win-x64-setup.exe`，MSI `Craftools-v<version>-win-x64.msi`；ARM64 对应 `Craftools-v<version>-win-arm64.zip` / `-setup.exe` / `.msi` 与 `SHA256SUMS-arm64.txt`（均为 `"hash  assetName"` ASCII 行）。更新器按当前进程架构与安装来源（HKCU `Software\Craftools` 的 `InstallKind=MSI` + 安装目录匹配，或 HKCU Uninstall `Craftools` 的安装目录/卸载器匹配，否则便携版）选择对应资产，按资产名强制校验，缺失即拒绝更新（v0.9.3 及更早版本的更新器取资产列表第一个 `.zip`，会在同时含 arm64 zip 的 Release 上误选 arm64 资产而报错；且其升级方式始终为替换 exe，不区分 NSIS/MSI）。
- 单用户 NSIS 安装包：`Craftools-v<version>-win-x64-setup.exe`（`scripts/build-installer.ps1` + `scripts/installer.nsi`，默认 `%LOCALAPPDATA%\Programs\Craftools`，HKCU 卸载项，卸载确认只清理索引/组件包/日志/更新缓存，始终保留 `config` 与 `notes.json`；覆盖安装不删除用户配置）。
- Microsoft Store（MSIX）安装包：`Craftools-v<version>-win-x64.msix`（`scripts/build-msix.ps1` 用 Windows SDK `MakeAppx.exe` 打包 `target\release\Craftools.exe` + `LICENSE` + 由 `assets/icons/craftools-1024.png` 生成的 `Assets\` 徽标；清单声明 `rescap:runFullTrust`、`Windows.Desktop` MinVersion 10.0.17763.0 与 `uap5:Extension Category="windows.startupTask"`（`TaskId=CraftoolsStartup`、`Enabled="false"`）；`Identity Name`/`Publisher` 通过参数传入，须与微软合作伙伴中心预占一致，商店上架由商店签名）。本地侧载用 `scripts/install-msix-local.ps1`（自签名证书或 `-DeveloperMode`，`-Uninstall` 卸载）。打包副本文档里的数据路径仍显示 `%LOCALAPPDATA%\Craftools`，实际写入由系统重定向到 `%LOCALAPPDATA%\Packages\<包族名>\LocalCache\Local\Craftools`。
- GitHub Actions（`.github/workflows/release.yml`）：仅在发布 GitHub Release 新 tag（`release: published`）时触发；先校验 tag `vX.Y.Z` 与 `Cargo.toml` 版本一致并运行 `cargo test --workspace --locked`，再依次调用 `scripts/package-release.ps1`、`scripts/build-installer.ps1 -SkipBuild`、`scripts/build-msix.ps1 -SkipBuild` 生成 zip / NSIS 安装包 / MSIX，补全并校验 `SHA256SUMS.txt`（含三个资产）后上传到同一 Release。MSIX 包标识可用仓库 Variables `CRAFTOOLS_MSIX_IDENTITY` / `CRAFTOOLS_MSIX_PUBLISHER` 覆盖占位默认值。
