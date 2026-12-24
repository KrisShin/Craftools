# 决策记录（ADR）

> 日期：2026-12-21 · 状态：已采纳，MVP 阶段生效

## ADR-001 脱离上游 fork，从零独立实现

- **决定**：新建独立仓库（本目录 `Craftools`，已从 `craftools/` 子目录迁移到根目录），代码全部自研，采用 MIT 许可，不包含、不复制 Tools3000（GPL-3.0）的任何源码或资源。旧 fork 工作副本已清理，仅保留上游参考归档（`D:\WorkSpace\Tools3000-reference`）。
- **原因**：上游约 75 万行、三套 UI 栈、多进程 + 提权服务，裁剪成本高于重写；GPL-3.0 具有传染性，独立实现可以自由选择许可。
- **备注**：GitHub 上 `KrisShin/Craftools` 的 fork 标记属于平台元数据，本地重写历史无法去掉；彻底脱离需在 GitHub 新建空仓库或删除后重建再推送。

## ADR-002 技术栈：Rust 单栈 + Win32 / Direct2D

- **决定**：只使用 Rust（`windows` crate 直调 Win32/WinRT）；浮层（截图/贴图）优先 Direct2D/DirectComposition，允许 MVP 用 GDI 兜底；启动器/设置/预览窗口用 `egui/eframe`（轻量、纯 Rust）；所有 crate 不引入 WebView2 / Electron / .NET。
- **原因**：单一语言和工具链、内存安全、单 exe 体积可控；上游用 Rust 已证明可以做出 <2 MB 的 D2D 程序和 ~350 KB 的 CLI。
- **当前实现**：启动器/设置/预览使用 `eframe 0.32` + `egui 0.32`（glow 渲染 + 透明窗口逐像素 alpha 合成，关闭 DWM 系统背景以保留 GL 帧缓冲 alpha）；截图浮层与贴图窗口走 GDI / `AlphaBlend` 兜底路径（独立线程消息循环）。
- **后续**：UI 层是唯一可替换项，若 egui 体积/观感不满足可换 Slint 或自绘，不影响其余 crate。

## ADR-003 搜索索引采用 C 方案：无提权目录枚举 + 快照缓存

- **决定**：不做 MFT/$MFT 原始解析、不装 Windows 服务、不读取 USN 日志、不请求管理员权限。
  - 全量索引用多线程目录枚举（`ReadDirectoryChangesW`/`FileIdBothDirectoryInfo` 等价能力）。
  - 运行时变更用 `ReadDirectoryChangesW` + 脏目录防抖重枚举。
  - 软件关闭期间的变更在启动后用目录 mtime 后台对账，不阻塞搜索。
  - 被排除目录/未完成块可通过显式“实时扫描”按需补充。
- **原因**：本机实测 C+D 两块 NVMe 共 217 万条，全量枚举约 9 秒（热缓存）；A 方案（提权服务 + USN）的额外收益很小，却带来 UAC 安装、USN 环回全盘重建（用户反馈体验差）、服务鉴权与多进程复杂度。

## ADR-004 索引缓存：分块 + 列式 SoA + 20B 记录 + 原始名字池

- **决定**：见 [INDEX_FORMAT.md](INDEX_FORMAT.md)。每条记录固定 20 B（热区 8 B + 冷区 12 B），名字池 ASCII 1 B/字符、非 ASCII 用 UTF-8；不存 FRN、不建 FRN 哈希表；只读 mmap 零拷贝；变更走内存 delta 层。
- **原因**：本机 217 万条下比 32 B 方案省约 24 MiB；扫描时每条只接触 8 B 元数据；压缩/前缀编码会破坏毫秒查询，不做。

## ADR-005 默认排除清单

- **决定**：默认排除系统组件库、系统容器数据、VCS、依赖目录、工具缓存、临时目录和 `target`；`build/dist/out/obj` 等通用名不默认排除（列为可选规则）；不按扩展名全局排除。完整清单见 [PRD.md](PRD.md#默认排除规则)。
- **效果（本机实测，20 B 布局）**：全量 217 万条 / 109.4 MiB → 默认排除后约 80.5 万条 / 34.4 MiB（-69%）。

## ADR-006 砍掉翻译，全部离线优先，更新器保持最简

- **决定**：不实现翻译。所有核心功能离线可用；唯一联网行为是用户手动触发的版本检查/下载。
- **更新器**：请求 GitHub Release 最新版本 JSON → 比较版本号 → 下载 asset zip → 校验 SHA-256 → 解压替换 exe → 重启；不做增量、灰度、后台静默下载。断网完全静默。

## ADR-007 OCR 等增强能力做成可选组件包

- **决定**：主程序不链接 ONNX Runtime、不包含 OCR 模型。`craftools-packs` 提供 manifest、下载（多镜像/本地导入）、SHA-256 校验、原子安装/卸载、依赖关系与进度。MVP 只交付包管理器本体与 UI 入口，OCR 推理引擎（PP-OCR ONNX + worker 进程）放到后续里程碑。截图 OCR 不属于该组件包链路，而是直接使用 Windows 内置 `Windows.Media.Ocr`（见 ADR-016）。
- **原因**：主程序保持 10 MB 级体积；引擎/运行时/模型解耦，按需下载到 `%LOCALAPPDATA%\Craftools\packs\`。

## ADR-008 预览使用系统能力

- **决定**：图片预览解码 PNG/JPG/GIF/BMP/ICO/WebP（MVP 用 `image` crate，后续可换 WIC）；文本/代码直接读文件头；视频不在内嵌播放器中解码，显示文件信息并用系统默认播放器打开（`ShellExecuteW`）。PDF、Office、压缩包等不在 MVP 范围。

## ADR-009 保持唤醒用 `SetThreadExecutionState`（同 PowerToys Awake）

- **决定**：在 `craftools-core::awake` 中用独立工作线程调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED [| ES_DISPLAY_REQUIRED])`，提供“仅保持系统唤醒（屏幕可关闭）”和“保持系统与屏幕唤醒”两种模式，支持定时/无限期；定时模式以 `GetLastInputInfo` 的系统空闲时间计时，鼠标/键盘活动会重置计时，停止活跃满设定时长后自动关闭，界面不显示倒计时。托盘菜单可勾选开关，设置页可配置。退出/关闭时恢复 `ES_CONTINUOUS`，进程退出后系统自动清除请求。
- **原因**：这不修改系统电源计划或睡眠超时（用户不需要也不希望改注册表/电源设置），只影响本次请求期间；与 PowerToys Awake 原理一致。线程每 30 秒重申一次状态以增强健壮性；按空闲时间到期更符合“人离开后保持唤醒”的实际使用预期。
- **当前实现**：设置页可选无限期 / 30 分钟 / 1 / 2 / 4 / 8 小时；托盘右键二级菜单标题固定为「保持唤醒」，子项只显示关闭 / 30 分钟 / 1 / 2 / 5 小时 / 永久并勾选当前项；选择时长立即单次生效，选择「关闭」只停止临时阻止并恢复系统原有电源行为、保留上次时长供下次恢复；状态栏只显示“保持唤醒”绿色徽章（不再显示倒计时），设置页显示“空闲 N 分钟后自动关闭”，退出自动恢复。Windows 没有“保持唤醒 N 分钟”原生设置；直接改电源计划/睡眠超时会影响全局、需要权限且异常退出时可能无法还原，因此继续使用 `SetThreadExecutionState` + 空闲计时，而不是改写系统电源设置。

## ADR-010 内置单色 SVG 图标（`craftools-icons`）

- **决定**：新增 `crates/craftools-icons`（当前 44 个自绘 24×24 单色 SVG，`include_str!` 嵌入；MVP 首版为 25 个）并用 `resvg`（`default-features = false`，去掉文本/字体依赖）运行时按需光栅化为预乘 RGBA 白色位图。egui 端通过 `TextureHandle` 缓存并用 `.tint()` / `image_tint_follows_text_color` 着色；截图浮层 GDI 端按目标颜色预乘转换后经 `AlphaBlend` 绘制进工具条按钮（`draw::draw_svg_icon`）。
- **原因**：保持图标为矢量源文件（44 个 SVG 源码）、任意 DPI 下可由光栅化尺寸保持清晰，且按钮/工具条共用同一套 SVG 资产。

## ADR-011 命令行 `--settings`

- **决定**：`Craftools.exe --settings` 启动后直接显示设置页（便于创建快捷方式或自动化验证）。
- **原因**：无边框窗口默认隐藏到托盘，直接进入设置页可减少一次热键/托盘操作，也便于界面冒烟测试。

## ADR-012 简洁透明玻璃视觉

- **决定**：主界面由 `craftools-app::glass` 统一承载简洁的半透明玻璃材质：保留设计 Token（圆角 `RADIUS_WINDOW = 16` / `RADIUS_PANEL = 14` / `RADIUS_CARD = 12` / `RADIUS_CONTROL = 10`、间距、动效时长）与五类材质（主窗口 `Window`、次级面板 `Panel`、悬浮层 `Floating`、强调色 `Accent`、交互控件 `Control`/`ControlHover`/`ControlActive`、嵌入态 `Recessed`、危险态 `Danger`），但改为低饱和中性半透明底色 + 细描边 + 极轻顶部高光；移除镜头反光条、彩色折射边、大面积光晕与蓝紫渐变。清屏完全透明，整窗底板由 `theme::paint_window_glass` 以圆角形状绘制并 `SetWindowRgn` 裁剪 16px 圆角。透明合成方式：沿用 winit 透明窗口的 `DwmEnableBlurBehindWindow` 空区域让 DWM 按 GL 逐像素 alpha 合成；后续修正见 ADR-021：暗色主题改为同时设置 `DWMWA_SYSTEMBACKDROP_TYPE=DWMSBT_TRANSIENTWINDOW` 获得 Acrylic 模糊且逐像素 alpha 仍有效，浅色主题保持 `DWMSBT_NONE`。移除顶栏与设置页的“液态 / 普通毛玻璃”切换，`GlassSystem::frost` 仅在系统无法启用透明合成时作为兜底。
- **原因**：用户反馈“完全不透出”“液态玻璃效果太难看”以及“太透了看不清”，因此先降低透明度让桌面可见，再提高各层不透明度恢复可读性。——根因一是系统 Acrylic 背景使 GL 帧缓冲 alpha 失效，根因二是旧材质的高光条/彩色边/大面积渐变观感杂乱；改为无系统背景的逐像素透明 + 中性低对比度材质后，桌面真实可见且界面干净。透明合成没有实时背景模糊，因此各层保留足够不透明度与细描边保证文字可读。
- **交互与性能**：所有玻璃为每帧少量静态矢量网格（单块约 100 顶点，不创建纹理、不做全屏采样），不引入新依赖；悬停/按压（120ms）、选中/焦点（180ms）、页面切换（180ms）用 egui 动画值过渡，窗口出入场用透明度淡入淡出（淡出结束后才隐藏窗口），Toast 带淡入淡出与位移并在 5.4s 后清除（仅动画期间提高重绘频率）。
- **配套**：截图浮层使用紧凑圆角工具条（26px 高按钮、色点与粗细滑动条、简洁高亮），标注颜色与线宽随每条标注保存并同时用于浮层预览与最终合成（见 ADR-017）。

## ADR-013 托盘操作反馈与隐藏窗口唤醒

- **决定**：托盘线程在窗口隐藏时通过 `Shell_NotifyIconW(NIM_MODIFY, NIF_INFO)` 弹出气泡提示（静音），覆盖保持唤醒时长/开关、开始/停止录屏、区域录屏与 OCR 结果；事件仍经 `Emitter` 调用 `request_repaint` 并向隐藏主窗口 `PostMessageW(WM_PAINT)` 唤醒 eframe。
- **原因**：调查确认托盘右键 30 分钟与录屏在调试/发布版内部均已执行并写入配置/日志，但窗口隐藏时没有任何可见反馈，用户会判断为“无效”；同时之前依赖焦点状态和立即重绘的路径在外部 ShowWindow 唤起场景下不稳定。现在状态变更与可见提示同步，并在日志补齐托盘消息窗口、图标添加与消息循环退出记录。

## ADR-014 主窗口拖动改用原生标题栏命中测试

- **决定**：顶栏空白背景、品牌区和状态栏空白处注册 egui 拖动感应区，`drag_started` 时调用 `winutil::begin_window_drag()`；双击最大化仍沿用原逻辑。（后续修正见 ADR-021：不再投递 `WM_NCLBUTTONDOWN(HTCAPTION)`，改为每帧 `tick_window_drag` 按光标增量移动窗口，以消除系统模态移动循环阻塞重绘导致的卡顿。）
- **原因**：egui-winit 的 `ViewportCommand::StartDrag` 要求 `window.has_focus()`，本应用从托盘/热键隐藏态唤起或外部 `ShowWindow` 时 egui 记录的焦点状态与 Win32 不同步，导致拖动命令被忽略（实测模拟拖拽窗口不动）；原生 HTCAPTION 拖动不依赖 egui 焦点缓存，实测窗口位置可从 850,430 移到 930,510。

## ADR-015 Microsoft Store 应用发现与搜索排序

- **决定**：`load_app_entries` 在开始菜单 `.lnk` 之外扫描 `%LOCALAPPDATA%\Microsoft\WindowsApps\*.exe` 执行别名，`friendly_alias_name` 将 `claude-desktop-msstore` 显示为 `Claude Desktop`；查询排序先按 `kind_group`（应用/命令 0、书签 1、精确匹配文件 1、其他文件 2），组内按匹配等级与类型排序。
- **原因**：Microsoft Store 应用（Claude Desktop 本机为 `AnthropicPBC.Claude_...!Claude`）没有开始菜单快捷方式，只有 WindowsApps 执行别名 `.exe`，因此此前在「应用」和「全部」都搜不到；同时旧排序把同名文件排在应用前面，用户搜应用名时首屏看不到应用。执行别名是系统公开入口，不需要读取受保护的 WindowsApps 包目录。

## ADR-016 截图 OCR 使用系统 Windows.Media.Ocr

- **决定**：`craftools-capture::ocr` 通过 WinRT `Windows.Media.Ocr`（`OcrEngine::TryCreateFromUserProfileLanguages` + 预乘 BGRA `SoftwareBitmap` + `RecognizeAsync()`）识别选区原图，小图最近邻放大、超大图降采样；`ocr_available()` 为 false 时工具条不显示 OCR 按钮（能力不可用不展示）；结果经 `copy_text_to_clipboard` 写入剪贴板，异常时提示并保持浮层。只给既有 `windows` 0.58 增加 WinRT features，不新增 crate。
- **原因**：用户需要截图选区后直接 OCR；系统内置 OCR 无需下载组件包、离线可用且不增加进程体积。该能力依赖系统语言包，因此必须按实际可用性隐藏入口，而不是始终展示一个可能失败的按钮。

## ADR-017 截图标注编辑模型与区域录屏

- **决定**：`Annotation` 新增`Circle`与`Freehand{points}`（Shift 分别约束正圆/直线），所有标注保存各自颜色与线宽；工具条线宽改为 1–24 逻辑像素滑动条并与 `WM_MOUSEWHEEL` 联动；标注完成后可命中选中（外框/角手柄）并移动、删除（Delete/Backspace）、改色/改粗细；文字标注点击可再次进入编辑，点击其他位置或工具条先提交，提交后仅作为普通标注可移动而不再直接编辑；`CaptureOptions.on_action` 以 `CaptureAction::{Record(Rect), Notice}` 把区域录屏与 OCR 结果回传应用层。
- **原因**：参考 Tools3000 的公开产品形态补齐截图快捷键与后处理能力，但全部界面与绘制为原创实现；交互上把“编辑中”与“已完成”状态分开，避免已完成的文字被误触改写，同时保留重新选中后修改能力。区域录屏复用既有 `craftools-record`，OCR 复用系统能力，不引入新依赖。

## ADR-018 启动器快捷计算、快捷笔记、Shell 图标与结果保留开关

- **决定**：`craftools-app::calc` 提供白名单函数的递归下降算术解析（`+ - * / % ^`、括号、常量与 `sqrt/abs/sin/cos/tan/ln/log/log10/round/floor/ceil/exp`，`×÷` 归一化），仅在查询明显是表达式时置顶为计算结果，Enter 复制结果；`notes` 将 `Note{id,text,created_at,pinned}` 以 `notes.json` 原子写入应用数据目录（解析失败 WARN 回退空；旧文件缺少 `pinned` 时默认 `false`），`note:` 前缀查看/搜索/保存，普通查询与新增「笔记」分类也可过滤，设置页提供删除与置顶管理；结果图标通过 `SHGetFileInfoW` + `GetIconInfo/GetDIBits` 提取 32×32 RGBA（后续修正见 ADR-021：文件优先按真实路径获取系统默认关联图标，失败回退按扩展名；查询路径统一反斜杠；exe/lnk/ico 等按完整路径缓存），Store 执行别名经 `WindowsApps\<包族名>` 反查 Appx API 包目录并读取清单徽标资产，失败回退内置 SVG；`AppConfig` 新增 `keep_last_results`（默认 `true`，`#[serde(default)]` 兼容旧配置），关闭后隐藏窗口即清空查询与结果。
- **原因**：快捷计算与笔记是启动器高频轻量场景，离线本地即可完成且不应污染索引；Shell 图标让文件/应用结果一眼可辨，Store 应用的 exe 别名本体无图标，必须按清单读取徽标资产才能显示真实应用图标；结果是否保留属于用户习惯差异，做成显式开关而非固定行为。

## ADR-019 区域录屏选区、倒计时、状态色边框与悬浮控制条

- **决定**：新增 `craftools-capture::start_region_select_for_record`（复用截图浮层但隐藏工具条与标注，松手直接回传 `CaptureAction::Record(rect)`），截图工具条「录屏」同样复用当前选区；`craftools-app::record_ui` 用独立线程创建分层叠加窗：选区外侧 4px 状态色边框（倒计时琥珀 / 录制红 / 暂停橙）、居中 3 秒倒计时（`Esc` 取消）与悬浮控制条（停止/暂停继续/麦克风/点击标记，按钮按能力显示）；`craftools-record` 扩展 `RecordOptions{capture_mic,show_clicks}`、暂停/麦克风/点击标记运行时开关与 `waveIn` 44.1kHz 16-bit PCM → AAC 音轨（MF 音频流创建失败时删除输出回退纯视频），录制循环按活动时间推进时间戳，暂停期间不写帧与音频；`capture.rs` 在采集帧上绘制 700ms 点击圆环并混入 BGRA。
- **原因**：用户需要在开始前确认录制区域与状态，并能随时暂停/静音/隐藏点击提示；复用截图选区保证两种入口范围一致；把叠加窗放在独立线程避免阻塞 egui 事件循环；麦克风与音轨不可用时隐藏按钮/回退纯视频，遵循“能力不可用不展示”的约束。本机无 waveIn 录音设备，麦克风采集分支仅完成单测与编译验证，真机麦克风采集仍待有硬件环境人工验证。

## ADR-020 标注角手柄缩放与状态化鼠标指针

- **决定**：可缩放标注（Rect/Circle/Arrow/Freehand）选中后按内容外框 + 4px padding 绘制角手柄，`Annotation::scale_between` 把旧外框映射到新外框；`resize_frame` 支持 Alt 以中心对称、Shift 保持宽高比与 8px 最小尺寸；`Text` 不支持缩放因此不显示手柄；`cursor_at` 按拖动手柄（对角缩放）、工具箱按钮（箭头）、角手柄（对角）、文字编辑（文本光标）、选区命中可拖动标注（`IDC_SIZEALL` 十字箭头）、选区/无选区（十字）与选区外（箭头）返回指针，并同时经 `WM_SETCURSOR` 与 `WM_MOUSEMOVE` 生效。
- **原因**：此前角手柄仅参与选中/位移，不能缩放且鼠标指针不随命中目标变化，用户无法判断哪里可拖动；补齐缩放后按命中目标反馈光标，并在不支持缩放的文字标注上隐藏手柄避免误导。`WM_SETCURSOR` 处理保证系统在鼠标进入窗口/跨控件时立即刷新指针，`WM_MOUSEMOVE` 兜底拖动过程中的状态变化。

## ADR-021 本轮交互与视觉修正（逐帧拖动、Shell 图标、置顶笔记、暗色 Acrylic、设置精简）

- **窗口拖动**：`winutil::begin_window_drag` 只记录起始光标位置并置原子标志；主循环每帧调用 `tick_window_drag()`，在左键仍按下时按 `GetCursorPos` 增量调用 `SetWindowPos(SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)`，拖动期间请求即时重绘并跳过 15fps 空闲节流。原因：旧实现 `ReleaseCapture + WM_NCLBUTTONDOWN(HTCAPTION)` 会进入 Windows 系统模态移动循环，阻塞 egui 重绘，透明窗口拖动表现为卡顿；逐帧方案不依赖窗口焦点缓存，也不阻塞渲染。
- **Shell 图标**：开始菜单路径由 `PathBuf::join("Microsoft/Windows/...")` 产生含 `/` 的混合路径，`SHGetFileInfoW` 对这类 `.lnk` 返回 0，查询前统一替换为 `\`；文件优先按真实路径获取系统关联的默认打开应用图标（Store/Notepad 等），失败再回退假扩展名 + `SHGFI_USEFILEATTRIBUTES`；`exe/lnk/url/ico/cur/msi/cpl/scr/bat/cmd` 等自带图标的文件按完整路径建立缓存键，其余文件按扩展名共享。真壳层单测用互斥锁串行化，避免并发调用 `SHGetFileInfoW`/销毁共享图像列表图标互相干扰。
- **置顶笔记**：`Note` 新增 `#[serde(default)] pinned`，`add_note_with_pin`/`toggle_note_pin`/`sort_notes` 统一维护「置顶在前，其余按创建时间与 id 倒序」；`LauncherItem.pinned` 驱动排序，`query_items` 在 `note:` 前缀或「全部/笔记」分类下把置顶笔记无条件加入结果并置于最前；搜索框右侧图钉按钮将当前输入（去掉 `note:` 前缀）保存为置顶笔记且不清空查询；空查询时在空状态展示可点击复制的置顶笔记胶囊；结果行与设置页提供复制/置顶切换/删除。另修正 `app:`/`cmd:`/`bm:`/`note:` 前缀此前会继续落入其他类型结果的问题，四类前缀改为互斥过滤。
- **设置页精简与对齐**：索引页只保留索引状态、重建索引与跳过搜索黑名单（排除规则），隐藏根目录列表与增删（根目录由配置固定，用户只需维护排除规则）；快捷键列表两处由 `egui::Grid` 改为固定行高 `centered_row` + 固定宽度列，使快捷键、说明与右侧按钮在同一行垂直居中。
- **暗色玻璃**：实测在保留 winit 透明窗口空 `DwmEnableBlurBehindWindow` 区域的前提下，设置 `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW` 可同时得到 Acrylic 背景模糊与逐像素 alpha 透出（白底测试窗口可透出且下层内容被模糊），此前“启用 Acrylic 会让 glow 帧缓冲 alpha 失效”的结论只在缺少空 blur-behind 区域时成立，已在 ADR-012 标注修正；因此暗色主题启用该背景并下调各层 alpha（window 112/142、panel 90/112、floating 160/186、recessed 50/32、danger 132/142、glass_popup 236），浅色主题保持 `DWMSBT_NONE` 与原有 alpha。`refresh_window_chrome` 同步重设背景类型，切换主题立即生效。

## ADR-022 紧凑顶栏/页脚、配置本地备份、系统声音回环与录屏管理导出

- **顶栏/页脚与内存**：顶栏与页脚字号、间距、玻璃边距与图标按钮尺寸整体缩小，页脚徽章改用 `theme::badge_small`；页脚新增本程序工作集内存（`GetProcessMemoryInfo` → `WorkingSetSize`），在 `CraftoolsApp` 内缓存 1 秒避免每帧查询系统 API。
- **+笔记**：搜索框右侧新增「+笔记」胶囊，取当前查询去空白并去掉 `note:` 前缀，保存为普通（不置顶）笔记且不清空查询；已有完全相同笔记时提示而不重复创建。图钉按钮保留原「保存置顶笔记」语义。
- **配置持久化**：`config.rs` 保存时同时原子写 `config.json` 与 `config.backup.json`；加载时主文件有效且无备份则补建备份，主文件缺失时从备份恢复并记录 WARN，主文件解析失败仍按既有契约回退默认且不覆盖原文件。安装器卸载页与卸载确认框始终保留 `config` 与 `notes.json`，仅清理 `index`、`packs`、`logs`、`update`；覆盖安装本就不删除用户数据。
- **系统声音（WASAPI loopback）**：`craftools-record::audio::SystemCapture` 采集默认渲染端点（`eRender/eConsole`）的共享模式 loopback 混音，按通道下混为单声道 f32、重采样到 44.1 kHz，与麦克风在录音循环中独立开关混入同一 AAC 音轨；暂停时清空系统音频队列。探测函数在 `CoInitializeEx(MTA)` 返回 `RPC_E_CHANGED_MODE`（UI 线程已 STA）时仍继续探测，且只在本线程成功初始化 COM 时才反初始化——此前误判为不可用导致控制条初始显示「系统声音 关」。
- **录屏管理页与导出**：录屏封装完成后自动切换到 `View::RecordManager`（设置页可重新进入）。`craftools-record::editor` 用 `IMFSourceReader`（`MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING`）解码：`probe` 读取分辨率/时长/帧率/音轨，`extract_frame` 取指定时刻预览帧（按实际流主类型区分音视频，`MF_MT_DEFAULT_STRIDE` 正为 top-down、负为 bottom-up）；`export_recording` 支持裁剪起止、排除音轨导出 MP4（重新初始化 `VideoEncoder`，可选携带重采样的 PCM16 音频）或 GIF（`image` 0.25 `GifEncoder`，`quality` 映射到 speed 1–30，帧率 5–30，无限循环）。导出在后台线程执行并保留 `_clip`/`_clip_n` 命名避免覆盖原文件。

## ADR-023 托盘左键可配置、窗口无边框隐藏、IME 回车保护与输入框精确布局

- **托盘左键**：`AppConfig` 新增 `#[serde(default = "launcher")] tray_click_action`（`launcher`/`settings`/`screenshot`/`pin`/`record`/`awake`/`theme`/`rebuild`/`update`，未知值按 `launcher`），设置页「快捷键」顶部以胶囊选择并即时持久化；托盘线程收到 `WM_LBUTTONUP` 只发 `AppEvent::TrayLeftClick`，由 UI 线程按配置决定显示启动器/设置或直接执行对应动作，避免非启动器动作误显示主窗口。旧配置缺省按 `launcher` 处理。
- **窗口收起闪现**：主窗口固定为无边框工具窗口（移除 `WS_CAPTION/WS_THICKFRAME/WS_BORDER/WS_DLGFRAME/WS_SYSMENU`、加 `WS_POPUP`，`WS_EX_TOOLWINDOW` 并去掉 `WS_EX_APPWINDOW`），设置 `DWMWA_TRANSITIONS_FORCEDISABLED=1`；隐藏/显示改为原生 `ShowWindow(SW_HIDE/SW_SHOW)`，不再先 `SW_RESTORE` 或走视口淡出，首帧在渲染前隐藏，避免透明窗口收起/唤起瞬间闪现系统默认框架。（后续修正见 ADR-024：原生隐藏必须同时发送 `ViewportCommand::Visible(false)`，唤起时发送 `Visible(true)` 同步 winit 视口状态，否则 eframe 首帧仍会重新显示空白灰窗。）
- **重新唤起清空**：`show_launcher_fresh` 在呼出/托盘唤起启动器时清空查询与结果并聚焦输入框，新输入不再追加在旧查询后；隐藏时是否清空仍由 `keep_last_results` 控制。
- **中文 IME Enter**：IME 组合期间或上屏后 180ms 保护窗口内，`handle_launcher_keys` 吞掉 Enter/Space/Tab（组合期提前返回），不再让 egui `TextEdit` 因单行回车 surrender focus 导致输入框失焦、列表接管按键并选中/打开首项。
- **搜索框布局**：按行宽精确减去图标底座、所有间距、`+笔记` 胶囊（62px）与图钉/清空按钮（24px）计算 `TextEdit` 宽度并以 `add_sized` 固定，输入后不再把右侧按钮挤出或半截裁切；顶栏/页脚进一步缩小尺寸，页脚始终显示工作集内存徽章。
- **截图面板退出**：`capture.rs` 的 `ButtonAction::Copy` 复制成功后调用 `self.close()`，与保存/取消一致退出截图面板。
- **图标回归**：确认 Shell 图标提取在 STA/MTA 与默认线程下对 PowerShell/cmd 控制台与 Anaconda 快捷方式均返回真实彩色图标；新增真机壳层回归测试（路径不存在时跳过）。

## ADR-024 启动隐藏与 winit 可见状态同步、退出快速关闭索引

- **首次启动空白灰窗 / 闪现**：eframe 0.32 在首帧 `post_rendering` 中会忽略 `NativeOptions.viewport.with_visible(false)` 并强制 `set_visible(true)`；仅调用原生 `ShowWindow(SW_HIDE)` 又不会更新 winit 记录的视口可见状态，导致进程启动后留下一个无内容的灰色半透明空窗。第一版修复只在首帧发送 `Visible(false)`，实测 `post_rendering` 的 `set_visible(true)` 先执行、视口命令后执行，窗口仍会在居中位置可见约 16ms（2ms 轮询可见 `vis=True rect=850,430`）。最终修复叠加三层：① 在 `apply_glass_backdrop` 中对主窗口安装窗口过程子类，启动期间拦截 `WM_WINDOWPOSCHANGING` 的 `SWP_SHOWWINDOW` 与 `WM_STYLECHANGING(GWL_STYLE)` 的 `WS_VISIBLE`，直接拒绝 winit 的强制显示；② 首帧渲染前记录居中坐标并把窗口暂移到屏幕外（-32000,-32000），作为钩子失效时的兜底，首次 `show_main_window` 时还原；③ 首帧与 `hide_window` 仍发送 `Visible(false)` 同步 winit 状态。`--settings` 可见启动不启用拦截。修复后 2ms 轮询整个启动过程未出现任何 `vis=True`，首次唤起位置恢复为 850,430 且界面正常渲染。
- **托盘退出缓慢**：实测退出时 `engine.shutdown()` 的 `stop_threads` 仅约 62 ms，而 `flush_delta` 在调试版耗时约 7.5 s——delta 命中的顶层 chunk（如 `C:\Users`）会被整块重扫，阻塞 egui 界面线程，期间重复触发退出看似“无效”。因此给 `SearchEngine` 增加 `shutdown_fast()`：停止并 join 后台线程、丢弃内存 delta、不重扫 chunk（既有 `shutdown()` 语义保留给 CLI/测试等需要落盘 delta 的调用方）。丢弃的增量在下次启动时由 `reconcile_worker` 比较目录 mtime 自动发现并重扫，不会永久丢失；回归测试 `shutdown_fast_discards_pending_delta_and_next_start_reconcile_recovers_it` 覆盖该路径。
- **可靠退出**：隐藏窗口下 `ViewportCommand::Close` 依赖额外一帧处理，实测不会及时结束进程；`AppEvent::Quit` 改为停录屏/保持唤醒、`engine.shutdown_fast()`、`TrayControl::request_tray_cleanup_and_wait(300ms)`（等待托盘线程移除图标、注销热键并销毁窗口）后直接退出，日志记录「Craftools 退出」，单次触发即可在约半秒内结束。

## ADR-025 设置页索引状态卡片重设计与玻璃边框抗锯齿

- **索引状态卡片**：标题行改为图标底座 + 标题 + 状态徽章（索引就绪/扫描中/索引异常）+ 右对齐主按钮「重建索引」；原一行拥挤的胶囊统计改为四列等宽嵌入玻璃指标瓦片（索引条目/文件/目录/缓存体积），数值使用千分位分组（`util::format_count`）与 15.5px 强调字号，标签使用 10.5px 弱化文字；跳过排除项徽章与操作说明合并到底部提示行并使用 `horizontal_wrapped` 自动换行，避免窄宽度挤压。扫描进度与引擎错误保留独立提示行。排除规则滚动区按每行 26px + 间距 6px = 32px 取 `max_height(160)` 精确完整显示 5 行，修复原 170px 高度露出第 6 行半截文字的问题。
- **边框锯齿**：根因是玻璃底板渐变与方向性亮边使用自定义 `Mesh`，不经过 epaint 圆角描边的羽化处理，且每角固定 6 段采样，在 10–16px 圆角与 1x DPI 下出现多边形折线与阶梯锯齿。修复为 `corner_segments(radius) = clamp(ceil(radius * 1.6), 8, 32)` 自适应采样，并在渐变底板外圈与亮边最外圈新增 0.85px 透明羽化环（外扩轮廓顶点 alpha=0，内圈保持原色），使边缘按 alpha 平滑过渡；同时保留 `SetWindowRgn` 裁剪与 DWM 圆角偏好（实测移除区域裁剪的像素结果一致，故保留现有窗口命中测试行为）。
- **原因与验证**：用户反馈设置页索引状态区域需要重新设计、界面边框锯齿明显。调试版暗色设置页真机截图确认新卡片布局、完整 5 行排除规则与平滑边框；新增 `format_count` 千分位单测、`rounded_perimeter_uses_dense_segments_for_smooth_corners` 与 `glass_shapes_include_transparent_feather_fringe_for_antialiasing` 几何回归，UI 离屏光栅化覆盖深/浅主题与 1.25×/1.5× 缩放。

## ADR-026 截图窗口感知、Ctrl+C 复制退出、目录选择与顶栏 logo 缩小

- **窗口感知**：新增 `craftools-capture::winpick`，按 `EnumWindows` 的 z 序枚举顶层窗口，过滤不可见、最小化、`WS_EX_TOOLWINDOW`、DWM cloaked 与系统壳层窗口（Progman/WorkerW/任务栏/开始菜单宿主），以 `DWMWA_EXTENDED_FRAME_BOUNDS`（失败回退 `GetWindowRect`）作为不含阴影的可选区域；浮层按光标位置高亮候选窗口并显示强调色描边，按下鼠标时暂存候选窗口，未明显拖动（≤4px）抬起则直接选中整个窗口，拖动超过阈值转为自由框选并在端点接近窗口边缘 6px（缩放后至少 4px）时吸附。窗口枚举不包含浮层自身类（`CraftoolsCaptureOverlayWnd`），避免全屏置顶浮层挡住真实窗口；点击整窗后复用 `complete_selection` 统一处理录屏选区回传、自动复制与工具条初始化。增补 `winpick::pick_window_at` / `snap_point_to_edges` / 壳层类过滤与 `overlay_window_rect` 纯函数单测。
- **Ctrl+C**：`on_key_down` 在非文字编辑、非录屏选区模式下捕获 `Ctrl+C`，调用与工具条「复制」共用的 `copy_selection_and_close`，复制当前选区合成图成功后关闭浮层；失败保留界面并提示。文字编辑中不拦截，避免影响后续文本操作。
- **保存目录选择**：设置页两个目录输入框右侧各增加文件夹图标按钮，复用 `windows` 0.58 的 `IFileOpenDialog`（`FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST`）并仅为现有 `windows` 依赖启用 `Win32_System_Com` feature（不新增 crate）；对话框以当前配置目录为起点，选定目录后写回输入框并立即保存配置，取消则不变。主线程可能已由窗口框架初始化 COM，仅在本线程成功 `CoInitializeEx` 时配对 `CoUninitialize`。
- **顶栏 logo**：主界面品牌区底座 20px→17px（圆角 6→5、图标 12→10），设置页侧栏底座 26px→23px（圆角 8→7、图标 15→13、标题 16→15px），整体更紧凑而不改变布局结构。
- **验证**：`cargo test --workspace` 149 通过（7 ignored）、`cargo clippy --workspace --all-targets` 无 error；调试版真机确认暗色设置页路径按钮、系统文件夹对话框打开并选中临时目录后配置即时写入（随后已恢复原配置）、主界面/设置 logo 缩小、Notepad 窗口悬停高亮、单击选中 1910×1018 整窗工具条正常、`Ctrl+C` 后剪贴板得到 1910×1018 图片且浮层关闭；拖动边缘吸附仅纯函数单测覆盖，尚未人工拖拽验证，浅色主题与多显示器/高 DPI 尚未人工验证。

## ADR-027 统一更名 Craftools、TopUtils 品牌接入与多分辨率图标

- **更名与数据迁移**：crate 目录/包名、二进制 `Craftools.exe`、单实例互斥量 `Local\Craftools_SingleInstance`、日志 `craftools.log`、更新器仓库 `KrisShin/Craftools` 与资产名 `Craftools-v<version>-win-x64.zip` 全部由旧名统一改为 Craftools；索引 chunk MAGIC 由旧 8 字节改为 `CRFTCHK1`，旧缓存因 MAGIC 不匹配自动重建。`paths::migrate_legacy_data_dir()` 在 `main` 最早阶段（日志与单例之前）把 `%LOCALAPPDATA%\Tools10` 迁移到 `%LOCALAPPDATA%\Craftools`：优先目录重命名，失败时递归复制后清理旧目录；新目录已含用户数据（config/index/packs/update/notes.json）则保持两者不动，避免覆盖现有数据；若新目录仅有零散文件（如日志）则只搬迁旧目录缺失的顶层项并清理空旧目录。
- **TopUtils 品牌**：参照 `toputils-web` 品牌规范（产品应用需展示品牌名与官网，应用图标右下角叠加统一 TopUtils 白色圆形角标）。窗口标题、托盘提示、托盘气泡与界面顶栏显示 `Craftools · TopUtils`；设置页「关于」展示内嵌品牌图标、`TopUtils · 顶尖工具` 与 `https://toputils.top` 链接（点击经 `ShellExecuteW` 打开）。
- **图标资源**：由根目录母版 `logo.png`（998×995 RGBA）缩放后在右下角叠加 TopUtils 角标，生成 `assets/icons/craftools-{16,20,24,32,40,48,64,128,256,512,1024}.png` 与 9 帧 PNG 压缩 ICO（16/20/24/32/40/48/64/128/256）。`crates/craftools-app/build.rs` 不引入新依赖，查找 Windows SDK `rc.exe` 编译 `.rc`（图标资源 ID 1 + VERSIONINFO：CompanyName=TopUtils、ProductName=Craftools、OriginalFilename=Craftools.exe、MIT）并通过 `cargo:rustc-link-arg-bins` 链接进 exe；缺失 SDK 时只告警跳过。运行时 `winutil::app_icon()`/`apply_window_icon` 设置窗口与任务栏图标，托盘优先使用同一资源（失败回退系统图标），`IconCache::brand_logo` 使用 `include_bytes!` 内嵌 64px 图标绘制到顶栏与关于页。
- **验证**：`cargo check --workspace`、`cargo test --workspace` 152 通过（7 ignored，新增旧目录迁移、已有新目录不覆盖与仅含日志的新目录补齐 3 个测试）、`cargo clippy --workspace --all-targets` 无 error；调试版构建验证 `Craftools.exe` VersionInfo 为 `Company=TopUtils / Description=Craftools · TopUtils / Product=Craftools / Version=0.1.0` 且可提取 32×32 关联图标；ICO 结构由 `file` 确认为 9 图标 Windows 资源。
