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

- **决定**：主程序不链接 ONNX Runtime、不包含 OCR 模型。`craftools-packs` 提供 manifest、下载（多镜像/本地导入）、SHA-256 校验、原子安装/卸载、依赖关系与进度。MVP 只交付包管理器本体与 UI 入口，OCR 推理引擎放到后续里程碑。截图 OCR 最初直接使用 Windows 内置 `Windows.Media.Ocr`（见 ADR-016），现已由 ADR-052 接入组件包 PP-OCRv6 作为默认引擎，系统 OCR 保留为未安装/加载失败时的回退。组件包资产（ONNX Runtime 1.20.1 CPU、PP-OCRv6 Mobile、MI-GAN）打包为 zip 后托管在魔搭社区仓库 `KrisShin/Craftools-Packs`，内置清单记录真实 URL 与 SHA-256；与 Bead 的 `Bead-OCR` 方案一致，国内可直连下载，不依赖 GitHub Releases。
- **原因**：主程序保持 10 MB 级体积；引擎/运行时/模型解耦，按需下载到 `%LOCALAPPDATA%\Craftools\packs\`。

## ADR-008 预览使用系统能力

- **决定**：图片预览解码 PNG/JPG/GIF/BMP/ICO/WebP（MVP 用 `image` crate，后续可换 WIC）；文本/代码直接读文件头；视频不在内嵌播放器中解码，显示文件信息并用系统默认播放器打开（`ShellExecuteW`）。PDF、Office、压缩包等不在 MVP 范围。

## ADR-009 保持唤醒用 `SetThreadExecutionState`（同 PowerToys Awake）

- **决定**：在 `craftools-core::awake` 中用独立工作线程调用 `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED [| ES_DISPLAY_REQUIRED])`，提供“仅保持系统唤醒（屏幕可关闭）”和“保持系统与屏幕唤醒”两种模式，支持定时/无限期；定时模式以 `GetLastInputInfo` 的系统空闲时间计时，鼠标/键盘活动会重置计时，停止活跃满设定时长后自动关闭，界面不显示倒计时。托盘菜单可勾选开关，设置页可配置。退出/关闭时恢复 `ES_CONTINUOUS`，进程退出后系统自动清除请求。
- **原因**：这不修改系统电源计划或睡眠超时（用户不需要也不希望改注册表/电源设置），只影响本次请求期间；与 PowerToys Awake 原理一致。线程每 30 秒重申一次状态以增强健壮性；按空闲时间到期更符合“人离开后保持唤醒”的实际使用预期。
- **当前实现**：设置页可选无限期 / 30 分钟 / 1 / 2 / 4 / 8 小时；托盘右键二级菜单标题固定为「保持唤醒」，子项只显示关闭 / 30 分钟 / 1 / 2 / 5 小时 / 永久并勾选当前项；选择时长立即单次生效，选择「关闭」只停止临时阻止并恢复系统原有电源行为、保留上次时长供下次恢复；状态栏只显示“保持唤醒”绿色徽章（不再显示倒计时），设置页显示“空闲 N 分钟后自动关闭”，退出自动恢复。Windows 没有“保持唤醒 N 分钟”原生设置；直接改电源计划/睡眠超时会影响全局、需要权限且异常退出时可能无法还原，因此继续使用 `SetThreadExecutionState` + 空闲计时，而不是改写系统电源设置。

## ADR-010 内置单色 SVG 图标（`craftools-icons`）

- **决定**：新增 `crates/craftools-icons`（当前 45 个自绘 24×24 单色 SVG，`include_str!` 嵌入；MVP 首版为 25 个）并用 `resvg`（`default-features = false`，去掉文本/字体依赖）运行时按需光栅化为预乘 RGBA 白色位图。egui 端通过 `TextureHandle` 缓存并用 `.tint()` / `image_tint_follows_text_color` 着色；截图浮层 GDI 端按目标颜色预乘转换后经 `AlphaBlend` 绘制进工具条按钮（`draw::draw_svg_icon`）。
- **原因**：保持图标为矢量源文件（45 个 SVG 源码）、任意 DPI 下可由光栅化尺寸保持清晰，且按钮/工具条共用同一套 SVG 资产。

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

- **决定**：`craftools-capture::ocr` 通过 WinRT `Windows.Media.Ocr`（`OcrEngine::TryCreateFromUserProfileLanguages` + 预乘 BGRA `SoftwareBitmap` + `RecognizeAsync()`）识别选区原图，小图最近邻放大、超大图降采样；`ocr_available()` 为 false 时工具条不显示 OCR 按钮（能力不可用不展示）；结果经 `copy_text_to_clipboard` 写入剪贴板，异常时提示并保持浮层；该复制交互已由 ADR-051 改为独立结果窗口（可编辑文本域 + 大爆炸分词点选），只给既有 `windows` 0.58 增加 WinRT features，不新增 crate。该引擎现由 ADR-052 降为组件包不可用时的回退路径。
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

## ADR-028 启动器品牌标识细化与截图浮层颜色/历史/联动交互

- **启动器标识**：空状态中心改为绘制 52px 品牌 logo（保留液态玻璃下的柔和底光），搜索框左侧改为仅绘制 16px 搜索图标、去掉玻璃底色胶囊。`IconCache::brand_logo` 改为从内嵌的 16/20/24/32/40/48/64/128/256 多分辨率帧中按「`size × pixels_per_point` 最接近」挑选源帧，避免把高分辨率图缩小到 17px 顶栏后发糊；新增 `brand_logo_picks_frame_matching_rendered_pixel_size` 单测。
- **截图颜色区**：保留最近使用的 3 个颜色（去重、最新在前，初始为预设红/黄/绿），右侧新增连续色带滑块：色带按黑(0)→红→黄→绿→青→蓝→品红→白(1) 分段线性插值（`color_band_rgb` / `nearest_color_band_pos`），两端包含纯黑与纯白；拖动色带实时更新当前颜色并作用于已选标注，松开时记录到最近颜色。绘制侧在 `canvas::paint` 增加分段渐变圆角填充 `fill_rounded_rect_hgradient_stops`，GDI 工具条直接按同一组 stop 光栅化色带，保证滑块显示与取色一致。
- **撤销/重做**：`Overlay` 维护 `undo_stack`/`redo_stack`（标注快照，上限 64）；绘制完成、删除、移动/缩放首次产生位移、改色/改粗细、文字提交/编辑均先入栈再修改，`reset_after_history_change` 清理选中与草稿；新选区开始时清空历史。工具条新增 `Icon::Redo`（自绘 `redo.svg`，图标库 44→45 个），撤销/重做按钮在对应栈为空时禁用。
- **快捷键联动**：`Esc` 在文字编辑态先取消编辑，否则走工具条 `Cancel`；存在已完成选区且未处于文字编辑时 `Enter` 或 `Ctrl+C` 走工具条 `Copy`（复制截图并退出浮层），与按钮路径共用同一 `on_toolbar` 实现。
- **紧凑工具条与延迟提示**：按钮默认只画居中图标（宽度为按钮高度 + 少量间距），名称与快捷键提示改为悬停后显示为工具条上方或下方的玻璃胶囊；`hide_tooltip`/`WM_TIMER` 同时失效工具条与提示矩形（提示可超出工具条边界，仅失效工具条会被 `BeginPaint` 裁剪成细条）。
- **验证**：`cargo test --workspace` 156 通过（7 ignored，新增色带黑白端点、最近颜色去重截断、色带取色往返与品牌帧选择 4 个测试）、`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error；调试版真实桌面验证：空状态 logo/无底色搜索图标/清晰顶栏 logo、截图选区绘制矩形→撤销消失→重做恢复、色带拖动与最近颜色重排、悬停提示完整显示、`Ctrl+C` 与 `Enter` 均复制含标注截图并退出浮层（验证后已恢复剪贴板并清理临时问题脚本、测试进程与临时目录）。尚未人工验证：高分屏不同缩放下的工具条提示位置与低分辨率帧切换的观感。`release-notes.md` 未发布第 53–56 条。

## ADR-029 截图工具条字重/内边距与视频编辑并入设置导航

- **工具条可读性**：`ui_font` 改为粗体，新增 `ui_font_bold` 用于悬停提示，提示宽度按提示字体重新测量避免截断；按钮高度 26→24（逻辑像素，最小 18），图标按钮横向额外内边距由 6 降为 2，工具条更紧凑。
- **视频编辑集成**：移除独立的 `View::RecordManager` 页面，设置左侧导航新增 `SettingsTab::VideoEditor`（「视频编辑」，位于「截图与录屏」之后），右侧直接渲染原录屏管理编辑器；界面由双列改为适配设置右侧内容宽度的单列卡片（预览与信息 + 导出设置），由设置页外层 `ScrollArea` 统一滚动。录屏完成 `open_record_manager` 改为切到设置页「视频编辑」标签；「截图与录屏」卡片保留「最近一次录屏编辑」入口。
- **主动上传视频**：视频编辑页顶部常驻「选择视频 / 选择其他视频」按钮，空态提供「选择视频文件」主按钮；通过 `IFileOpenDialog`（`SetFileTypes` 过滤常见视频扩展名，起始目录为当前视频所在目录或录屏保存目录）选择文件后调用 `craftools_record::probe` 校验并加载首帧预览，失败时保留原有视频并在页面与 Toast 显示错误。上传视频与原录屏共用 `RecordManagerState`、预览、裁剪与导出链路，导出命名沿用 `_clip.mp4` / `_clip.gif`。
- **验证**：`cargo test --workspace` 156 通过（7 ignored）、`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警）；调试版真机验证设置左侧出现「视频编辑」、空态按钮打开带视频过滤器的系统文件对话框，主动选择合成 MP4 后显示预览、640×360 / 2.0 秒 / 30 fps / 无音轨信息与导出设置；截图浮层工具条更紧凑、线宽数字与悬停提示（「复制 (Enter / Ctrl+C)」）明显加粗清晰（验证后恢复剪贴板、结束测试进程并清理临时脚本/视频/目录）。尚未人工验证：高 DPI / 最小窗口宽度下的单列布局、选择非法文件的错误提示与导出上传视频的完整流程（导出链路由既有测试覆盖）。`release-notes.md` 未发布第 57–58 条。

## ADR-030 无背景页脚、截图工具栏可读性与提示激活状态机

- **页脚无背景**：`ui_status_bar` 去掉 `theme::glass_card` / `glass::glass_show` 包装，不再绘制独立背景、描边、镜面高光或阴影；`TopBottomPanel::bottom` 仅保留左右 14 / 顶部 2 / 底部 5 的内边距，徽章、进度与快捷键文案直接固定绘制在窗口最外层容器底部，空白区域仍可拖动窗口。
- **工具栏可读性**：截图浮层 UI 字号 12→14px，常规 UI 字重改为 `FW_BOLD`，悬停提示改为 `FW_HEAVY` 并按该字体测量气泡宽度；提示气泡高度独立为至少 28 逻辑像素（按钮仍保持 24px），文字纯白；按钮图标尺寸 13→15px，普通图标前景提亮，禁用图标略提亮；`ButtonAction::Copy` 改用 `Icon::Check` 并始终渲染为绿色（86,222,131），`Cancel` 始终渲染为红色（255,96,104）且悬停不再铺红底。
- **提示激活状态机**：`Overlay` 新增 `tooltip_armed`。未激活时悬停按钮启动 1 秒 `HOVER_TIMER_ID` 定时器，到期后置激活并立即显示提示；激活后移动到其它按钮（`set_hover_action`）杀掉退出定时器并立刻显示对应提示；离开所有按钮时隐藏可见提示，若已激活则启动 3 秒 `HOVER_DISARM_TIMER_ID` 定时器，3 秒内回到任意按钮取消退出并立即提示，超时后清除激活状态、下次需重新悬停 1 秒。点击/拖动工具条只隐藏当前提示并取消触发定时器，不重置激活状态；开始新选区、布局重建、关闭浮层时统一 `reset_hover_state` 清理两个定时器与激活状态。
- **验证**：`cargo test --workspace` 156 通过（7 ignored）、`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error；调试版设置页经 `PrintWindow` 截图确认底部页脚已无独立背景、边框与阴影，直接贴合窗口底部。截图工具条本轮改动尚未人工视觉验证：验证过程中系统会话进入锁屏，无法截取桌面浮层；字重/字号/图标颜色与 1 秒激活、3 秒退出的定时器路径依据代码审查与编译检查，建议解锁后真机复核。`release-notes.md` 未发布第 59–60 条。

## ADR-031 外观主题入口收敛、录屏控制条光标与视频编辑预览/快捷剪辑

- **外观主题入口**：移除设置「截图与录屏」中的外观主题卡片及 `theme_action` 状态传递，主题切换只保留顶栏快捷按钮（同时其设置持久化逻辑不变）。
- **录屏控制条光标**：`craftools-app::record_ui` 的分层控制条窗口此前未注册 `hCursor` 且未处理 `WM_SETCURSOR`，光标会继承前一个窗口状态（悬停时出现系统转圈忙光标）但点击仍有效。现窗口类注册 `LoadCursorW(IDC_ARROW)` 并在控制条客户区 `WM_SETCURSOR` 显式 `SetCursor` 返回 1。
- **视频编辑预览与快捷剪辑**：`RecordManagerState` 增加异步预览帧通道（`preview_req` 单请求在途 + `preview_wanted` 最新时间，后台线程调用 `extract_frame` 后回传 BGRA）与 `playing/play_time` 播放状态；UI 每帧按 `stable_dt` 推进时间轴并在 `[trim_start, trim_end]` 内循环，播放时持续请求当前时间预览帧。预览图下方新增 10 格缩略图条（后台线程采样生成 160×90 以内缩略图并缓存纹理，`cover_uv` 按单元宽高比居中 cover 裁切），两端手柄拖动 `trim_start`/`trim_end`（保持至少 0.05s）并异步刷新预览，拖动缩略图按时间 scrub 预览；导出卡片移除「裁剪范围」起止滑杆，仅在预览下方显示当前时间与导出时长。
- **缩略图方向修复**：`craftools-record::editor::normalize_bgra` 对负 stride 的 bottom-up 视频帧逐行翻转，即使无行填充（`abs_stride == row_bytes`）也不再提前按 top-down 返回，修复部分视频预览/缩略图上下颠倒；新增 `negative_stride_bottom_up_frame_is_flipped_even_without_row_padding` 单测。
- **验证**：`cargo test --workspace` 157 通过（7 ignored）、`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警）；调试版真机验证：设置「截图与录屏」不再显示外观主题卡片；视频编辑器载入合成 MP4 后预览与缩略图方向正确，播放预览 1 秒后进度到 0.7s/2.0s 且画面变化，左手柄拖动后左侧缩略图变暗、预览切至 0.5s、导出时长变为 1.5 秒、导出设置无裁剪滑杆；F9 区域录屏控制条悬停时 `GetCursorInfo` 光标句柄与 `IDC_ARROW` 一致，停止录制后自动进入视频编辑并显示预览与缩略图（验证后删除临时录制/合成视频、恢复剪贴板并清理测试进程与脚本）。尚未人工验证高 DPI 与超长视频生成缩略图的等待观感。`release-notes.md` 未发布第 61–63 条。

## ADR-032 快捷预览扩展常见文件类型与视频解码行跨距修复

- **预览扩展**：`craftools-app::preview` 保留图片/文本的同步轻量加载，其余类型交给后台线程（`PreviewState.pending` 接收线程结果，按 (路径, 修改时间) 丢弃过期响应，纹理序号递增避免复用）；新增 `craftools-app::preview_heavy` 加载器：
  - 视频：`craftools_record::probe` + `extract_frame` 显示首帧与尺寸/时长/帧率/音轨；失败时回退 Shell 缩略图。
  - PDF：使用系统自带的 `Windows.Data.Pdf` 渲染首页（宽 1200，PNG 解码后生成纹理），失败回退 Shell 缩略图；为此在既有 `windows` 依赖上启用 `Foundation`、`Storage`、`Storage_Streams`、`Data`、`Data_Pdf` feature，不引入新 crate。
  - Office：先用 `IShellItemImageFactory::GetImage(SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)` 获取系统缩略图（对本机 PPTX 实测返回首页缩略图）；无缩略图时用 `zip` 读取 OOXML 条目文本（docx 段落/制表符/换行、pptx 按幻灯片编号排序的文本、xlsx 共用字符串/内联字符串/布尔值/工作表名，ODF 读取 `content.xml` 可见文本）。`craftools-app` 直接声明工作区已有的 `zip = { workspace = true }`（`craftools-packs` 已使用，二进制本就包含，无新增 crate 与体积增量；MIT）。
  - 音频：解析 MP3/WAV 的 ID3v2.3/v2.4 标题/艺术家/专辑与 APIC 封面（UTF-8/UTF-16/Latin-1），无封面时尝试 Shell 缩略图。
  - 压缩包：列出 ZIP/JAR/APK 前 120 个条目与解压后大小，其余标注数量。
  - 其他类型：尝试 Shell 缩略图（PSD/AI 等安装了缩略图处理器的格式），失败显示原有信息 + 打开按钮；扩展文本/代码扩展名列表，并补齐 `SVG` 等文本预览。
- **行跨距修复**：用户提供的 604×576 录屏经 `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING` 输出 RGB32 时，`IMFMediaBuffer` 实际长度为 `608*4*576`（编码宽度按 16 对齐，行跨距 2432），但 `MF_MT_DEFAULT_STRIDE` 报告 `604*4=2416`；旧 `normalize_bgra` 只信媒体类型 stride，导致每行错位 16 字节，预览/缩略图与导出 MP4/GIF 全部出现斜纹花屏（与上一轮负 stride 上下颠倒属不同问题）。现当缓冲长度可被高度整除、推算跨距 4 字节对齐且仅多出合理填充（≤4096 字节）时优先采用缓冲长度推得跨距；保留负 stride 翻转逻辑并新增 `padded_buffer_with_compact_reported_stride_is_unpacked_by_buffer_length` 单测。
- **验证**：`cargo test --workspace` 163 通过（7 ignored；新增 5 个预览单测：docx 段落/实体、xlsx 工作表与单元格、pptx 幻灯片数字排序、ODF 段落制表符、截断 UTF-8 边界；视频行跨距单测 1 个），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警）；调试版（隔离 `LOCALAPPDATA`）真机搜索并用 Tab 预览真实文件确认：PDF 首页渲染、DOCX 提取正文、PPTX 系统缩略图、ZIP 条目列表、MP4 首帧（604×576 不再花屏）、MP3 信息卡片均正常，底部打开按钮布局已修正；用用户 604×576 原视频重新导出 MP4/GIF 并用独立解码检查首帧画面正常。GIF 体积与 WebP 对比本次仅作方案讨论，未改导出代码。`release-notes.md` 未发布第 64–65 条。

## ADR-033 GIF 差分帧编码与 30 秒上限、笔记默认固定标签、AppsFolder 打包应用发现

- **GIF 导出约束与压缩**：`craftools-record` 新增 `GIF_MAX_DURATION_SECS = 30.0`、`GIF_MAX_DIMENSION = 1280` 与 `validate_export_options`，`export_recording` 在探测后先校验裁剪时长，超出 30 秒直接拒绝（GIF 最长 30 秒）；视频编辑器在裁剪范围超过 30 秒且选中 GIF 时显示红色提示并禁用「导出 GIF」按钮，后台入口同样校验。新增自研 `gif.rs`（GIF89a 写出 + 5-bit 直方图 median-cut 调色板 + LZW 编码），替代 `image::GifEncoder` 的整帧 NeuQuant 全量编码：与上次写出画布按通道容差比较，只把变化像素包围盒写成子矩形帧（Disposal=Do Not Dispose 保留旧画面），连续静止帧只累加前一帧延迟；调色板颜色数按画质分档 16/32/64/128/256（LZW 最小码宽随之 4–8 位），长边超过 1280px 时 Triangle 等比缩小。没有引入新 crate：LZW 与 GIF 容器约 300 行纯 Rust 自实现，`image` 仅用于解码校验。`editor.rs` 新增 2 个单测，`gif.rs` 新增 5 个单测（静止帧合并、变化块子矩形与合成像素、量化精度、随机噪声触发 4096 字典重置、画质分档）。实测用户 604×576 / 13.5 秒录屏导出 GIF 从约 38.6 MB 降至 832,826 字节（约 46 倍），独立解码得到 46 帧、总时长 13.04 秒、抽检平均通道差约 1.8/255。
- **笔记默认固定与「笔记」分类**：`Note` 新增 `#[serde(default)] pin_explicit`；旧版 `notes.json`（缺少该字段，含 `pinned:false` 或缺少 `pinned`）首次加载时由 `migrate_default_pins` 统一置为 `pinned=true` 并写回，之后 `toggle_note_pin` 写 `pin_explicit=true`，用户点击解除固定后即使重启也保持未固定。搜索框下方新增固定笔记标签条（`pinned_notes_strip`，位于分类标签下、结果/空状态上方常驻，点击标签直接解除固定并保存），空状态中移除旧的「点击复制」胶囊区；解除固定后笔记仍保留在「笔记」分类与搜索结果中。`query_items` 允许空查询 + `Category::Notes` 列出全部笔记并沿用置顶优先排序，`run_search`/`ui_launcher`/`clear_last_search`/`toggle_note_pin`/`delete_quick_note` 均在「笔记」分类空查询时重新查询；新增迁移持久化单测与空查询全量列表排序单测。
- **系统打包应用发现**：`load_app_entries` 在当前开始菜单 `.lnk/.url` 与 `%LOCALAPPDATA%\Microsoft\WindowsApps\*.exe` 执行别名之外，通过 Shell COM 枚举 `FOLDERID_AppsFolder`（`SHCreateItemInKnownFolder` + `BHID_EnumItems` → `IEnumShellItems`），读取 `SIGDN_NORMALDISPLAY` 本地化名称与 `SIGDN_PARENTRELATIVEPARSING` AUMID，仅收录 `Family_hash!AppId` 形式的打包应用，`path` 以 `aumid:` 前缀标记；执行别名若在对应包族镜像目录中存在同名文件（如 `wt.exe`），把别名显示名/关键词并入打包条目后移除重复项。`AppEntry` 新增 `keywords` 搜索别名，常见系统应用（便笺、终端、计算器、记事本、画图、照片、商店、相机、录音机、时钟、截图工具、媒体播放器、电影和电视、设置）补充中英文同义词。启动打包应用由 `winutil::activate_aumid` 经 `IApplicationActivationManager::ActivateApplication` 完成（失败回退 `explorer.exe shell:AppsFolder\<AUMID>`）；图标从 AUMID 包族名经 `FindPackagesByPackageFamily`/`GetPackagePathByFullName` 定位包目录，并修正 `pick_packaged_logo_variant` 只在裸文件存在时才搜索的问题——现在直接在资产目录按 stem 挑选 `targetsize-*_altform-unplated`（透明底板）或 `targetsize`/`scale` 变体，修复便笺/终端只有 targetsize 变体时无图标的问题。
- **验证**：`cargo test --workspace` 174 通过（7 ignored；本轮新增 11 个测试：GIF 7 个、笔记 2 个、应用发现/别名 2 个），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app`、`craftools-record` 无告警）；调试版（隔离 `LOCALAPPDATA`）真机验证：旧版 3 条笔记启动后自动迁移为 `pinned:true` 并写回，搜索下方固定标签条显示 3 枚标签，点击标签后标签移除且 `notes.json` 对应项变为 `pinned:false` 保持固定项在前；点「笔记」分类空查询列出全部 3 条笔记（固定在前、未固定在后）；搜索 `sticky` 显示「便笺」及图标，双击后成功启动 `Microsoft.Notes`（验证后已结束该进程）；搜索 `terminal` 显示「终端」及图标；验证后结束调试进程、恢复运行已安装版本、清理隔离目录与临时 GIF/测试文件。尚未人工验证：GIF 导出实际文件解码抽检之外的 GIF 动图浏览器观感、界面中超过 30 秒时禁用按钮的视觉走查（逻辑与单测覆盖）、中文关键词在真实输入法下的联机点击（搜索逻辑已有单测，系统枚举结果为「便笺」「终端」）。`release-notes.md` 未发布第 66–68 条。

## ADR-034 截图选区后合成复制键防护、视频 2D 跨距与对齐填充行解码、笔记描述高亮与时间指针

- **截图选区完成后误退出**：独立浮层探针与键盘低级钩子定位到选区鼠标抬起约 0.3 秒后，系统存在外部自动化/宏工具注入的 `VK_LCONTROL` + `C` 按键（`WM_KEYDOWN` 的 `lParam` 扫描码为 0，`LLKHF_INJECTED` 置位），`Overlay::on_key_down` 把它当作真实 `Ctrl+C` 执行复制并关闭浮层。现 `WM_KEYDOWN` 解析扫描码并传入 `on_key_down`，新增 `SYNTHETIC_COPY_GUARD = 1500ms` 与纯函数 `synthetic_copy_shortcut_ignored`：仅在截图选区完成后 1.5 秒内忽略扫描码为 0 的 `Ctrl+C` / `Enter`；真实键盘带硬件扫描码（Enter 0x1C、C 0x2E 等），在保护期内仍正常复制并退出，选区开始/关闭时清理时间戳。新增行为单测覆盖保护窗内外与真实扫描码分支。
- **视频编辑器花屏（770×442 等宽高对齐）**：此前只按 `IMFMediaBuffer` 长度推断跨距，适用于 604×576 这类仅宽度对齐且缓冲长度恰为 `stride*height` 的情况；770×442 经 Video Processor 输出 RGB32 时按 16 像素对齐宽高分配为 784×448（跨距 3136，缓冲 1,404,928 字节），`MF_MT_DEFAULT_STRIDE` 仍报告 3080，且缓冲长度不能被可见高度 442 整除，导致按紧凑跨距读取出现斜纹错位。现 `sample_to_bgra` 先通过 `IMF2DBuffer::Lock2D` 读取真实 2D pitch（返回后解锁，再以 `Lock` 取连续内存），失败时回退 `normalize_bgra` 的跨距推断：除 `len/h` 整除外，再搜索能整除缓冲长度、4 字节对齐且仅多出最多 64 个对齐填充行的行跨距，并保留负 stride 翻转。预览、缩略图、GIF/MP4 导出共用该解码路径。新增 `padded_frame_with_aligned_extra_rows_is_unpacked_using_padded_stride` 单测。
- **笔记高亮与详细描述**：`pinned_notes_strip` 固定标签改用 `glass_pill(..., selected=true)` 强调高亮，移除「固定笔记（点击解除）」文案；悬停提示在正文外附带详细描述。`Note` 新增 `#[serde(default, skip_serializing_if = "String::is_empty")] description`，旧 `notes.json` 无该字段时反序列化为空字符串且不影响迁移；新增 `set_note_description`、`note_detail`，`note_matches` 同时匹配正文与描述；结果行详情优先显示描述；设置页「快捷笔记」每行新增文字图标（`Icon::Text`）展开多行描述编辑器，支持保存/取消、写盘失败回滚，删除笔记时同步清理编辑状态。新增描述可选/持久化/搜索单测。
- **视频编辑器当前时间指针**：`ui_quick_trim_strip` 在缩略图、裁剪矩形与手柄之上绘制琥珀色竖线 + 顶部滑块，位置由 `timeline_ratio(play_time, dur)` 计算，播放推进、拖动缩略图 scrub 与拖动裁剪手柄时同步移动；裁剪手柄与指针共用 `timeline_ratio` 映射并夹取越界时间，新增 `playhead_and_trim_handles_share_clamped_timeline_mapping` 单测。
- **验证**：`cargo test --workspace` 178 通过（7 ignored；本轮新增 4 个单测），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app`/`craftools-record` 无新增告警；`craftools-capture` 仅既有 `smoke.rs` 等告警）；调试版（`LOCALAPPDATA` 隔离）真机验证：独立截图探针注入拖拽并确认修复后浮层不再被 0 扫描码合成 Ctrl+C 关闭；真实 770×442 录屏在视频编辑器预览/缩略图内容正确，播放 1.8 秒后当前时间指针从 0.0s 移到 0.7s 且预览同步；启动器固定标签高亮且无旧文案；设置页描述编辑器展开并保存写入隔离 `notes.json`。验证后结束调试进程、恢复运行已安装版本并清理临时目录、探针示例、截图与测试文件。尚未人工验证：多显示器/高 DPI 下时间指针与手柄重叠层次、浅色主题下高亮标签与时间指针对比度，以及非本机外部宏工具的复制键注入场景；`release-notes.md` 未发布第 69–72 条。

## ADR-035 标注期间合成复制键防护扩展、源码率封顶导出、多视频拼接与结果行悬停稳定

- **截图批注期间误退出**：`Overlay` 的合成复制键保护窗此前只在选区完成时写入时间戳，选区完成 1.5 秒后再拖拽绘制/移动/缩放标注或拖动滑条时，鼠标抬起约 0.3 秒后外部自动化注入的无扫描码 `Ctrl+C` 又会关闭浮层。现将字段改为 `pointer_released_at`，在 `on_lbutton_up` 最开头记录任意鼠标释放时刻（选区完成事务也经过此处），`synthetic_copy_shortcut_ignored` 据此在任意指针操作后的 `SYNTHETIC_COPY_GUARD = 1500ms` 内忽略扫描码为 0 的 `Ctrl+C`/`Enter`；真实键盘扫描码不忽略。独立浮层探针在选区完成后拖拽绘制标注，确认修复后浮层保持可见。
- **MP4 导出体积回退**：旧导出仅按分辨率/帧率/quality 映射绝对码率（770×442@30 质量 75 目标约 1.75 Mbps、质量 100 约 2.7 Mbps），源录屏实际视频码率约 1.61 Mbps，裁剪后重编码码率反而更高（用户导出 4.93 秒 clip 约 1.55 MB，大于 5.87 秒原视频 1.28 MB）。现 `export_mp4_clips` 按源文件大小/时长（扣除 96 kbps 音轨估算；多片段按计划片段总字节/总时长合计）估算实际视频码率，以 85% 设目标码率上限，并由 `cap_quality_to_bitrate` 将画质滑杆档位夹到不超过上限（`bitrate_bps` 保持单调查找）；画质滑杆只可进一步降低码率。实测真实 770×442 录屏质量 75/100 裁剪 4.93 秒导出均为 1,079,318 字节（原 1,281,962 字节），整段导出 1,110,854 字节。
- **多视频拼接**：`craftools-record` 新增 `export_recording_clips(sources, dest, opts)`，`export_recording` 委托为单片段特例。`plan_clips` 把全局裁剪区间映射为各片段本地起止与输出时间轴偏移（跨片段边界无缝，首尾可裁在任意片段内）；MP4 以首个有效片段尺寸（向下取偶）与帧率为输出画幅/帧率，其余片段由 `scale_frame_to_canvas` 双线性等比缩放并居中补黑边；视频帧按片段输出偏移写入并保证时间戳单调。音轨取首个可解码片段的 PCM 采样率/声道为目标，`convert_pcm16` 线性插值重采样/声道映射，无音轨片段通过空洞补齐写入静音，跨片段保持同步。GIF 同样按拼接偏移全局抽帧，统一画幅适配首段（长边上限 1280），总裁剪时长仍受 30 秒限制。应用侧 `pick_video_files` 将 `IFileOpenDialog` 加 `FOS_ALLOWMULTISELECT` 并用 `IShellItemArray` 遍历全部选中项；`RecordManagerState` 改为 `clips: Vec<VideoClip>`，标题摘要/片段列表（上移/下移/移除）/时间轴定位 `locate_timeline_time`/异步预览/10 格缩略图均基于全局时间轴解析到具体片段；支持「更换视频」与「添加视频」追加（原有裁剪为整段时自动延展到新总时长）；`combined_info` 汇总时长与是否存在音轨用于横幅与导出校验。新增多片段裁剪计划、PCM 转换、画幅适配、真实合成双片段 MP4/GIF 拼接导出与全局时间轴定位测试。
- **搜索结果列表悬停抽动**：`ui_results` 行尾操作按钮只在 `selected || hovered` 时渲染，而按钮是同一层中更靠上的子控件；旧判断 `resp.hovered()` 在指针移到按钮上时会让父行失去 hover，按钮下一帧被移除、随后指针又重新落到行上使按钮再次出现，形成抽动。现抽出 `row_hover_active(ui, resp, rect) = resp.hovered() || ui.rect_contains_pointer(rect)`（仅检查图层/clip，不排除同层子控件遮挡），整行含操作按钮内悬停稳定；新增 egui 真实布局回归测试验证指针位于子按钮上时行 hover 保持激活。
- **验证**：`cargo test --workspace` 186 通过（7 ignored；本轮新增 8 个测试：源码率上限夹取、源码率估算扣音轨、多片段裁剪计划、PCM 重采样/声道、画幅适配黑边、双片段 MP4/GIF 拼接导出、全局时间轴片段定位、结果行父子控件悬停稳定），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（新增代码无告警）；独立截图探针确认选区后绘制标注浮层不再关闭；真实 770×442 录屏导出体积经探针实测小于原视频（验证后已删除探针示例与全部临时导出文件）。尚未人工验证：设置页多选对话框与拼接列表按钮真机点击/布局、不同分辨率真实视频拼接导出观感、搜索结果列表鼠标划过的真实桌面走查；`release-notes.md` 未发布第 73–76 条。

## ADR-036 搜索置顶笔记与悬停防抖、视频时间轴换序/独立裁剪/剪断、批注抗锯齿与箭头等比缩放、笔记正文编辑

- **置顶笔记不再占用搜索首项**：此前 `launcher::query_items` 对所有 `note.pinned` 笔记无条件插入候选首项，导致搜索文件时被无关置顶笔记占用并因 `run_search` 设 `selected = 0` 默认选中；现置顶笔记只固定为搜索框下方标签，普通搜索仅在 `note_matches` 命中时展示（匹配时仍按 `pin_group` 优先于普通笔记），`note:` 前缀与「笔记」分类空查询继续列出全部笔记；同步更新 `pinned_note_is_not_injected_into_unrelated_search_results_but_matching_note_is_found` 测试。
- **搜索结果行悬停防抖与固定行高高亮**：`step_result_hover`（纯函数，`DWELL = 45ms`、`LEAVE = 90ms`）在连续命中同一行满 45ms 后才切换视觉悬停行，离开后延迟 90ms 清除；`ui_results` 仅把防抖后的行作为悬停行，行矩形固定为 `rect.shrink2(1.0, 1.0)`（不再随悬停状态扩张/收缩），底色使用 `animate_bool_with_time(MOTION_BASE)` 做颜色渐变，行尾操作区同步淡入；未生效期间以 20ms 重绘；解决鼠标上下滑动时列表“变高度”与按钮显隐造成的抽动。新增 `result_hover_switches_only_after_dwell_and_leave_is_delayed` 单测。
- **视频时间轴重做（去列表、句柄换序、独立裁剪、剪断）**：移除标题下「拼接片段」卡片；`VideoClip` 增加唯一 `id` 与 `source_in/source_out`，时间轴总时长/预览解析/`combined_info` 均按各段有效时长与源范围计算；`ui_quick_trim_strip` 按有效时长比例分块（黄/绿交替边框），顶部 16px 手柄带拖动整段跨过相邻中点即交换顺序，片段两端手柄按拖动起始像素/秒比例独立裁剪头尾（不会因布局随裁剪变化抖动），其余区域定位播放指针；「剪断」在播放指针处拆分当前片段为两段（距两端至少 0.05s，保持同一源文件与各自范围）；缩略图按源文件全时长采样一次并缓存于 `filmstrips: HashMap<PathBuf, Vec<TextureHandle>>`，各片段按其 `[source_in, source_out]` 裁切显示对应纹理区间，避免裁剪拖动时反复解码。导出侧 `craftools-record` 新增公开 `ExportSegment { path, start_secs, end_secs }` 与 `export_recording_segments`（`ExportClip` 增加独立源范围；`combined_media_info` 按裁剪后时长求和；`plan_clips` 先应用段内范围再叠加全局裁剪并累计输出偏移；源码率估算按参与计划时长加权逐段扣音轨），`export_recording_clips` 保留为全范围拼接特例。新增片段跨度、剪断两段范围、独立裁剪解析与真实合成视频按段导出时长测试。
- **截图批注抗锯齿**：GDI 的 `Ellipse`/`Rectangle`/`Polyline`/`Polygon` 无抗锯齿；现 `paint::Canvas` 新增 SDF 抗锯齿 `stroke_segment`（圆头胶囊）、`stroke_rect_aa`、`stroke_ellipse_aa`（梯度归一化椭圆距离）、`fill_triangle_aa` 与 `draw_annotation_aa`，矩形/椭圆/箭头/自由画笔统一走该路径并同时用于浮层 `compose_back` 与导出 `compose_annotated_region`；文本标注仍由 GDI 绘制以复用系统字体渲染，浮层中先直接写 DIB 内存再 `GdiFlush` 后叠 GDI 文本并再次冲刷，导出时仅在存在文本标注时通过临时 DIB/MemDc 合成文字。
- **箭头随线宽整体缩放**：`annot::arrow_geometry` 增加 `stroke_width` 参数，以默认 4px 逻辑线宽（乘 DPI `scale`）为基准计算 `thickness = (stroke / base).clamp(0.6, 6.0)`，头部长度范围按 `thickness` 等比放大（仍受 `len*0.6` 上限约束），半宽同步变化；`draw.rs` 与 `draw_annotation_aa` 传入各自线宽，命中测试与重绘边界按线宽预留头部扩大范围。新增水平/竖直/短箭头及头部随 3 倍线宽等比放大测试（DPI 2x 归一）。
- **笔记正文编辑与默认置顶**：`notes::add_note` 默认置顶，`create_quick_note`/`save_query_as_note` 新建笔记均置顶（搜索框提示更新为「保存为置顶笔记」）；`set_note_description` 由 `update_note_content(notes, id, text, description)` 取代，同时更新并裁剪正文与详细描述（正文不可为空，返回旧值用于写盘失败回滚）；结果行笔记操作区新增「编辑」按钮，`open_note_editor` 不再跳转设置页，而是填充 `CraftoolsApp::note_inline_editor: Option<NoteInlineEditor>` 并在搜索主面板内渲染 `ui_note_editor_panel`（正文 + 多行详细内容，`Ctrl+Enter` 保存、`Esc` 取消；编辑期间 `handle_launcher_keys` 让键盘输入完全归编辑框；新搜索/切分类/隐藏窗口/打开设置页时关闭编辑器）；设置页「快捷笔记」保留正文 + 描述编辑器；`app.update_note` 保存成功即时刷新搜索结果，失败恢复旧内容并保留编辑缓冲区。新增 `note_content_and_description_can_both_be_edited` 单测并更新描述持久化测试。
- **保持唤醒托盘状态同步**：旧实现仅依赖 UI 帧末尾读取 `AwakeController::status()` 写托盘快照，而 `set_for` 异步通知工作线程，设置后同帧读到旧状态、隐藏窗口/托盘操作时尤其容易让托盘菜单仍显示未开启，且托盘菜单缺少设置页的 4/8 小时选项、永久模式 `None` 与 `Some(0)` 比较不上导致无勾选。现 `AwakeController::set_for` 先乐观更新共享状态（工作线程执行失败时纠正为 Off/supported=false），`CraftoolsApp::sync_awake_tray_state` 在设置页、托盘菜单、启动器/热键切换后立即写托盘共享快照；托盘与设置页共用 `hotkeys::AWAKE_DURATION_OPTIONS`（30/60/120/240/300/480 分钟），二级菜单用纯函数 `tray_awake_item_checked` 把 `None`/`Some(0)` 归一为永久并新增 4 小时/8 小时项；`toggle_awake` 开启时同步持久化当前模式/时长配置。新增 `tray_awake_check_marks_match_settings_choices_and_normalize_permanent` 与 `toggle_and_shutdown` 即时状态断言。
- **验证**：`cargo test --workspace` 199 通过（7 ignored）、`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（本轮新增/修改代码无告警）；`release-notes.md` 未发布第 77–83 条。尚未人工验证：搜索结果列表固定行高悬停高亮的实际观感、视频时间轴顶部拖拽手柄/双色边框/独立裁剪/剪断按钮与多段导出在真机设置页的交互与视觉、截图批注抗锯齿与粗箭头在真机浮层中的观感、搜索面板内嵌笔记编辑器界面流程、设置页与托盘保持唤醒状态即时同步的真机走查。

## ADR-037 紧凑笔记编辑、托盘唤醒直接开启与可配置时长、静态悬停高亮、批注画笔预览圆

- **搜索悬停仍扩张的根因**：此前 `ui_results` 虽已固定 `row_rect = rect.shrink2(1.0, 1.0)`，但底色/操作区仍用 `animate_bool_with_time` 过渡，且 `p.glass.control_hover` 带 `blur: 5` 外投影，`glass::paint_glass` 把投影画到行矩形外；用户仍感知到扩张与动画。现完全移除 `sel_t/hov_t/actions_t` 动画与 `paint_glass`：命中/选中只在固定行矩形内以 `rect_filled` 画静态底色（选中保留静态左侧强调条），图标底块与文字高亮同样静态无阴影，操作按钮直接常显/隐藏，防抖规则保留；彻底消除任何尺寸、透明度或外投影变化。
- **紧凑内嵌笔记编辑**：`ui_note_editor_panel` 去掉内层 `glass_card` 与 `ui.set_min_height(ui.available_height())` 造成的整块空白，改为直接嵌入搜索面板的紧凑纵向布局（标题行 24px、图标 22px、字段字号 11px、正文 2 行、详细内容 3 行、间距收紧），保留 `Ctrl+Enter` 保存 / `Esc` 取消与正文非空校验。
- **托盘选择时长未开启**：设置页点「关闭」会把 `config.awake_mode` 写成 `off`；`set_awake_duration(Some(m))` 原先直接 `AwakeMode::from_label(&config.awake_mode)` 得到 `Off` 再调用 `awake.set(Off, Some(m))`，因此只改了时长配置、没有开启，托盘勾选与状态也不更新。新增纯函数 `resolve_awake_start_mode(configured, preferred)`（配置已开启用配置，否则用设置页当前模式，再否则回退 `SystemAndDisplay`，绝不返回 Off），`set_awake_duration` 用它选模式并同步写入 `settings.awake_mode/awake_minutes`、更新 `awake_active` 与托盘快照；`sync_settings_buffers` 在配置为 Off 时把设置页模式回显为默认可开启模式，`toggle_awake` 同样兜底避免 Off；关闭时保留上次时长。
- **可配置托盘唤醒选项（配置结构变更，L3）**：`craftools-core::config` 新增 `AwakeOption { minutes, enabled }`（`minutes` 用 `#[serde(default)]`，`enabled` 缺省 true）、`DEFAULT_AWAKE_DURATION_MINUTES = [30,60,120,240,300,480]` 与 `AppConfig.awake_options`（`#[serde(default = "default_awake_options")]`，`CONFIG_VERSION` 不变，旧配置自动得到默认启用列表）；`TrayAwakeState` 新增 `options` 快照，`sync_awake_tray_state` 按启用且 >0 的配置项填充；托盘二级菜单改为按配置动态生成条目，删除固定 30M/1H/2H/4H/5H/8H 菜单常量，动态 ID 从 `MENU_AWAKE_OPTION_BASE=1000` 递增并回查映射表，永久的 `Some(0)` 与关闭项固定保留；`awake_option_label` 复用新的 `awake_minutes_label`，支持天/小时/分钟组合（如 `1 天 1 小时 30 分钟`），`app::awake_duration_label` 同步复用；设置页「保持唤醒」新增选项列表（`glass_checkbox_with_icon` 启停、垃圾桶删除）与「天/小时/分」输入框 +「添加」按钮，`parse_awake_duration_input` 校验非负整数、总时长 >0 且 ≤10 年，重复项自动启用，新增后按分钟升序排列并清空输入；变更后立即 `sync_awake_tray_state` 并持久化；设置页持续时间下拉框改为列出当前启用的配置选项（并保留当前已选值）。
- **截图批注画笔预览圆**：`Overlay` 新增 `cursor: Option<(i32, i32)>`，在 `on_mouse_move` 顶部调用 `update_cursor_preview` 更新光标并对新旧预览包围盒失效重绘；`paint_chrome` 在工具条之前调用 `paint_brush_preview`，仅当选区已建立、非录屏选区、非文字工具、无文字输入/移动/缩放/滑条拖拽且光标在选区内并避开工具条/缩放手柄/已有标注时显示；`paint_brush_cursor` 以 `stroke()/2` 为半径画外圈（黑/白对比描边）表示当前线宽，中心圆点填充 `current_color`（浅色加暗描边），随粗细滑条/滚轮/改色实时变化。
- **验证**：`cargo test --workspace` 207 通过（7 ignored；本轮新增 8 个测试：旧配置缺省 awake_options、选项启停与自定义时长往返、缺 enabled 字段默认启用、动态时长菜单过滤去重、天/小时/分钟标签、天时分输入解析、托盘选时长的模式回退、画笔预览圆中心颜色/圆环半径/外部背景），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；`release-notes.md` 未发布第 78、84–88 条。尚未人工验证：紧凑笔记编辑观感、托盘右键动态唤醒菜单与新增/停用/删除交互、真实点击时长直接开启、静态悬停观感、截图浮层十字中心画笔预览圆效果（均未运行 GUI 自动化）。

## ADR-038 画笔预览圆填满与实时刷新、托盘右键菜单精简与可选功能配置

- **画笔预览圆填满与实时刷新**：上一版 `paint_brush_cursor` 仅在圆环中心画 55% 半径的彩色圆点，用户反馈填色未覆盖圆面且粗细/颜色变化要移动鼠标才刷新。现改为整个半径 `stroke()/2` 的圆面直接用不透明当前画笔颜色填充，边缘按亮度（`299R+587G+114B > 150000`）选择深/浅对比描边，外圈保留半透明暗底以在任意截图可见；新增 `Overlay::invalidate_brush_preview`，在 `set_stroke_logical`（覆盖滚轮与线宽滑条）、`update_color_from_x`、`apply_color_to_selection`、`select_recent_color`、`select_annotation` 与工具切换 `ButtonAction::Tool` 后立即失效当前光标预览区并重绘，不再依赖鼠标移动；更新 `brush_cursor_preview_ring_matches_stroke_width_and_center_uses_current_color` 断言距圆心 7px 的内部像素也被当前颜色填满。
- **托盘右键菜单精简**：`show_tray_menu` 不再使用 `hotkeys_label()` 拼接 `名称\t快捷键` 的宽菜单文本（删除该辅助函数），固定项只显示精简名称并固定为 搜索 / 截图 / [可选功能] / 保持唤醒 / 设置 / 退出；`TrayAwakeState` 新增 `menu_items: Vec<String>` 快照，由 `sync_awake_tray_state` 从 `AppConfig.tray_menu_items` 填充。
- **可选托盘菜单功能（L3 配置结构变更）**：`AppConfig` 新增 `tray_menu_items: Vec<String>`（`#[serde(default)]`，默认空 = 仅固定 5 项，`CONFIG_VERSION` 不变，旧配置兼容）；`TRAY_MENU_OPTIONAL_ACTIONS` 定义 `pin`(贴图) / `record`(录屏) / `theme`(切换主题) / `rebuild`(重建索引) / `update`(检查更新) 的配置 id、菜单紧凑名与设置页说明，`tray_menu_optional_items` 按固定顺序过滤未知 id，`tray_menu_action_id` 映射到固定菜单命令 ID（新增 `MENU_THEME/REBUILD/UPDATE` 107–109），托盘菜单据 `TrayAwakeState.menu_items` 动态插入并复用原有 `AppEvent` 事件；设置页「快捷键」新增「托盘右键菜单」分组，用 `glass_checkbox_with_icon` 勾选增删并即时 `persist_config` + `sync_awake_tray_state` + 状态提示。
- **验证**：`cargo test --workspace` 210 通过（7 ignored；本轮新增 3 个测试：旧配置缺省 tray_menu_items 为空、选中项往返持久化、可选菜单项按配置顺序过滤并忽略未知 id；更新画笔预览圆内部填充断言），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；`release-notes.md` 未发布第 88–90 条。尚未人工验证：预览圆填满与滚轮/滑条实时刷新、托盘右键菜单宽度与固定项顺序、设置页勾选添加/移除可选功能后托盘菜单即时变化（未运行 GUI 自动化）。

## ADR-039 内存占用口径统一为专用工作集（与任务管理器一致）

- **问题**：页脚此前用 `GetProcessMemoryInfo` 的 `PROCESS_MEMORY_COUNTERS.WorkingSetSize`（总工作集 218.1 MB），把共享的 AMD OpenGL 驱动/系统 DLL 代码页与索引 mmap 文件页都算进“本程序内存”；任务管理器“内存”列显示的是活动专用工作集（129.4 MB），两处数字不一致，容易误判优化目标。
- **改动**：`winutil::process_working_set_bytes` 改为 `process_private_working_set_bytes`，使用 `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize`（传入 EX2 结构大小；若系统未返回该字段则回退 `WorkingSetSize`）；`app.memory_bytes` 与页脚/注释同步为“专用工作集（与任务管理器内存列同口径）”，缓存策略仍为 1 秒。新增测试 `reported_memory_is_private_working_set_not_total_working_set` 校验返回值大于 0 且严格小于总工作集（若回退到总工作集则失败）。
- **口径影响**：按 129.4 MB 基准重新划分后，33 MB 活跃索引 mmap（文件页）与 DLL/GL 驱动代码（共享页）不再计入该指标；主要构成为中文字体 msyh.ttc 18.8 MB + 字形图集、OpenGL/AMD 驱动私有系统内存、应用/egui 堆与瞬时缓冲（截图三缓冲 2560×1440 约 42 MB、预览大图峰值约 33 MB 等）；GPU 专用显存 86 MB 亦独立于该指标。优化优先级据此调整为：低风险峰值/缓存项（预览降采样、截图缓冲减份、缩略图/Shell 图标缓存上限、旧 `.t10c` 清理）→ 索引 CRC 延迟（主要降总工作集与启动耗时，不直接降任务管理器数字）→ 渲染后端探针（唯一可能显著降低驱动私有内存与显存的方向，需 L3 依赖确认）；字体换小字号可省约 9.5 MB 但影响观感，列为可选。
- **验证**：`cargo test --workspace` 211 通过（7 ignored；新增 1 个测试），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；`release-notes.md` 未发布第 91 条。尚未人工验证：新口径页脚在真机界面的显示值（未运行 GUI 自动化；API 口径已由与系统计数的对照测试覆盖）。

## ADR-040 低风险内存优化第一版（预览纹理上限、截图双缓冲、缓存上限、旧索引清理）

- **背景**：在 129.4 MB 专用工作集基准下，先把不影响主体架构与观感的低风险项落地，压低使用时峰值与长期会话的缓存增长，为后续评估字体与渲染后端争取观察数据。
- **预览纹理上限 2048 → 1024**：`preview::MAX_TEX_DIM` 改为 1024（`fit_dimensions`/`load_image`/BGRA 帧/PDF/Shell 缩略图统一受益），预览窗口宽度通常不超过约 820 逻辑像素，1024 在 1.0×/1.25× 缩放下接近点对点、1.5× 下仅轻微放大，同时把纹理与 `ColorImage` 峰值从约 16.8 MB 降到 4.2 MB 级别；未改变 `image::open` 完整解码路径，超大原图解码阶段的瞬时内存仍存在。
- **截图浮层由 3 份全屏缓冲减为 2 份**：删除 `Overlay.dark`，不再预存压暗版整屏；`compose_back` 每帧用 `dim_screen_into` 从 `screen` 直接写入后台 DIB 并压暗，再覆盖选区亮图。2560×1440 下减少约 14.1 MB、4K 下约 33.2 MB；代价是每帧多一次全屏乘算，换取内存明显下降（单测覆盖系数与 alpha）。
- **缓存上限**：`IconCache.shell` 增加最近使用队列（`lru_touch`），最多 256 个 Shell 图标纹理（约 4 KB/个）按 LRU 淘汰；视频编辑 `filmstrips` 增加 `filmstrip_order`，最多 32 个源视频（每源 10 张 160×90 纹理约 0.56 MB），在 `start_filmstrip` 清理不在时间轴上的源、加载新源时淘汰最久未用源。
- **旧索引清理**：`craftools-index::engine::cleanup_chunks_dir` 除 `.craftoolsc` 与 `.tmp` 外也清理未被新 manifest 引用的旧 `.t10c` 文件（当前安装目录遗留约 33 MB 磁盘空间）；不会删除 manifest 引用的 chunk 或无关文件。
- **验证**：`cargo test --workspace` 216 通过（7 ignored；新增 5 个测试：预览 1024 上限与缩放尺寸、浮层压暗写入与 alpha、Shell 图标 LRU、胶片条源视频 LRU、旧 `.t10c`/孤儿 `.tmp` 清理且保留引用 chunk），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警，无新增告警）；`release-notes.md` 未发布第 92 条。尚未人工验证：截图浮层拖动/绘制时的帧率观感与压暗效果、1024 预览纹理在高 DPI 下的清晰度、真机任务管理器数值变化（未运行 GUI 自动化）。

## ADR-041 最小 glow 探针与系统字体只读映射（消除双份字体内存）

- **探针**：新增独立探针 `demo/glow_probe`（不依赖主程序，自带 `[workspace]`，不自动清理；用现有 eframe/egui 0.32 + windows 0.58 依赖，不引入新 crate），匹配主窗口 NativeOptions（860×580、无边框、透明、置顶），对比可选字体与加载方式，并由进程内 `PROCESS_MEMORY_COUNTERS_EX2` 采样专用工作集、外部 `Get-Counter` 采样 GPU Process Memory。
- **实测结论（专用工作集 / GPU 专用显存）**：
  - 空白 glow 窗口基线：约 **44.7 MB**（透明/不透明、可见/隐藏相近；首次异常 56.3 MB 复测未重现），GPU 专用 **85.2 MB**、共享 2.5 MB；即 85+ MB 显存几乎全是 AMD OpenGL 驱动/上下文基线，与业务内容无关。
  - + `msyh.ttc`（`FontData::from_owned`，当前实现）：**82.9 MB**（字体使私有常驻增加约 38.2 MB；字体文件 18.8 MB，因 epaint 对 `Cow::Owned` 走 `FontVec::try_from_vec_and_index(bytes.clone())` 再克隆一份，运行期约两份字体字节）。
  - + `simhei.ttf` owned：**63.4 MB**（约 2× 9.3 MB = 18.7 MB 增量）；换小字体可省约 19.5 MB，但改变中文字体观感。
  - + `msyh.ttc` leaked（`Box::leak` 后 `FontData::from_static`，走 `FontRef` 借用）：**67.3 MB**（较 owned 省约 15.6 MB，仍有一份私有字体字节）。
  - + `msyh.ttc` mmap（`CreateFileMappingW(PAGE_READONLY)` + `MapViewOfFile(FILE_MAP_READ)` 后 `FontData::from_static`）：**45.2 MB**（较 owned 省 **37.7 MB**，与空白基线仅差 0.5 MB；字体页为文件后备页不进专用工作集，字形图集开销很小）。
  - 按 116.2 MB 真机基线推算：主程序 = glow+msyh 基线 82.9 MB + 应用自身约 33.3 MB；改用字体 mmap 后预计真机空闲降至约 **78–80 MB**。
- **实现**：`craftools-app` 启用已有 windows crate 的 `Win32_Security` feature（不新增第三方 crate），`app::map_font_static` 用只读文件映射把系统字体变成 `'static` 切片并故意不解除视图（进程退出由系统回收），`load_static_font` 在映射失败时回退为读取后 `Box::leak`（仍单份）；`setup_fonts` 改用 `FontData::from_static`。字形渲染路径与字体外观不变（离屏视觉回归快照通过）。
- **验证**：`cargo test --workspace` 217 通过（7 ignored；新增 `system_font_is_mapped_readonly_as_static_slice` 校验映射长度与字体头），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；`release-notes.md` 未发布第 93 条。隔离实测（`target/debug/Craftools.exe`，`LOCALAPPDATA` 指向用户数据副本的临时目录，测完停止测试进程并删除临时目录，未触碰真实配置）：冷启动隐藏窗口稳态专用工作集 **53.4 MB**（GPU 专用 82.1 MB）；复制真实数据并 `--settings` 显示设置页为 **74.2–78.1 MB**（稳态约 76 MB，GPU 专用 85.2 MB）；空索引根 + `--settings` 为 60–67 MB；符合探针预测的 78–80 MB 区间。真实发布包安装后的任务管理器数值仍待重新打包后确认。

## ADR-042 开机启动（HKCU Run 键 + MSIX StartupTask）与微软商店版 MSIX

- **开机启动（L3 配置结构变更）**：参照 StatViewer 的 `platform/windows/autostart.rs`，新增 `craftools-core::autostart`。非打包版写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，值名 `Craftools`、值为带引号的当前 exe；读取时按当前 exe 路径去引号、忽略大小写比对，防止别的副本占用同名自启项被误判为已开启。打包版（exe 路径含 `\windowsapps\`）改走 WinRT `windows::ApplicationModel::StartupTask`（`TaskId=CraftoolsStartup`），`RequestEnableAsync` 可被任务管理器「启动应用」或组策略拒绝，因此 `sync()` 返回执行后的真实状态而调用方以它回填配置。`AppConfig` 新增 `start_with_windows: bool`（`#[serde(default)]`，`CONFIG_VERSION` 不变，默认 **false**；未照搬 StatViewer 新装默认开启，避免静默写入自启项）。设置页「启动器与书签」新增卡片；应用启动时打包版把配置意图同步到 StartupTask，非打包版只回读 Run 键真实状态、不擅自恢复。windows crate 只在 `craftools-core` 增加 `Win32_System_Registry`/`Win32_System_Com`/`ApplicationModel`/`Foundation` 特性，不新增第三方 crate。
- **微软商店版 MSIX**：新增 `scripts/build-msix.ps1`，复用 `target\release\Craftools.exe`，用 Windows SDK `MakeAppx.exe` 打 `Output\Craftools-v<version>-win-x64.msix` 并写入 `SHA256SUMS.txt`；清单声明 `rescap:runFullTrust`、`Windows.Desktop` MinVersion 10.0.17763.0、`uap5:startupTask`（`Enabled="false"`，由设置页开关启用），`Assets\` 由 `assets/icons/craftools-1024.png` 生成 50/150/44 徽标；`Identity Name`/`Publisher` 为参数，默认用 `KrisLyu.Craftools` + 与 StatViewer 相同的发布者 CN 占位，提交商店前需替换为合作伙伴中心预占值。新增 `scripts/install-msix-local.ps1`（自签名/`-DeveloperMode`/`-Uninstall`）仅用于本地侧载测试，商店上架由商店签名。运行时按 AGENTS.md 第 7 条：打包副本「关于与更新」不展示检查更新/下载按钮，`start_update_check`（含 `cmd:检查更新`、热键、托盘可选菜单）直接提示「由商店自动更新」，因为 WindowsApps 下无法自我替换 exe。打包副本的 `%LOCALAPPDATA%\Craftools` 写入被系统重定向到 `LocalCache\Local\Craftools`，与 NSIS 版数据目录不同；两者单实例互斥量（`Local\Craftools_SingleInstance`）共享。
- **验证**：`cargo check --workspace`、`cargo test --workspace` 235 通过（7 ignored；新增 6 个测试：旧配置缺 `start_with_windows` 默认关、开启往返持久化、WindowsApps 路径判定、Run 值引号/大小写比对、指向其他副本不视为启用、临时子键注册表读写往返且不触碰真实 Run 键并清理）、`cargo clippy --workspace --all-targets` 无新增告警；`scripts/build-msix.ps1` 与 `scripts/install-msix-local.ps1` 经 PowerShell 解析器语法检查通过。未执行 `--release` 完整构建、MSIX 实际出包与本地侧载（需单独授权的打包/管理员证书信任或开发者模式），也尚未人工验证设置页开机启动开关与商店版关于页。`release-notes.md` 未发布第 96–97 条。

## ADR-043 保持唤醒模式/时长/开启状态持久化到 config.json

- **问题**：保持唤醒原先只把 `awake_mode`/`awake_minutes` 当作“上次选择”在开启时写配置，进程内的活跃状态不落盘，升级/重装（安装器结束并重启进程）后保持唤醒直接失效；设置页未开启时改选模式或持续时间也不写配置，重启即丢失；托盘「关闭」与热键关闭不更新持久化状态。
- **改动（L3 配置结构变更）**：`AppConfig` 新增 `awake_enabled: bool`（`#[serde(default)]`，默认 `false`，`CONFIG_VERSION` 不变）；`awake_minutes` 注释明确为持久化的选择时长。`set_awake_duration`、`toggle_awake`、设置页 `awake_action` 三处开关入口统一写入 `awake_enabled` 并 `persist_config`；设置页改选模式/时长（无论是否已开启）立即写入 `awake_mode`/`awake_minutes` 并保存。启动时 `restore_awake_plan(enabled, mode, minutes)` 只在 `awake_enabled` 为真且模式有效时返回恢复计划（`Some(0)` 与 `None` 统一无限期），`CraftoolsApp::restore_awake` 调用 `awake.set` 恢复并同步托盘；主循环用 `awake_active.swap` 检测从开启变为关闭（定时空闲到期或 `SetThreadExecutionState` 失败），写回 `awake_enabled=false` 并提示，防止已到期的状态在下次升级/重启时被误恢复。
- **取舍**：定时模式仍按系统空闲时间计时，恢复后从当前空闲时间重新计时（不保存墙钟截止时刻，因为“有输入就重置”的语义与墙钟无关）；正常退出不主动清除开启意图，使其在升级/重装后自动恢复，用户主动关闭才写回 `false`。
- **验证**：`cargo check --workspace`、`cargo test --workspace` 238 通过（7 ignored；新增 3 个测试：旧配置缺 `awake_enabled` 默认关且 `awake_minutes` 为 None、开启状态+模式+时长往返持久化、恢复计划仅在开启且模式有效时返回并归一化 0 分钟为无限期），`cargo clippy --workspace --all-targets` 无新增告警；`release-notes.md` 未发布第 98 条。尚未人工验证：升级/重装后保持唤醒自动恢复、定时空闲到期后配置写回 false（未运行 GUI 自动化与安装器测试）。

## ADR-044 结果列表紧凑化与悬停零位移

- **问题**：结果列表行高 44px、表头 26px 偏松，且悬停/选中状态此前通过条件渲染行尾操作区并各自计算坐标，存在为悬停样式预留空间、状态间内部位置不一致的风险（悬停时文字/控件位移、列表抽动）。
- **改动**：`ui.rs` 新增 `RESULT_ROW_H = 38.0`、26px 图标底板（图标 14px）、24px 表头，名称/位置表头与文字起点统一为 `12 + 26 + 10 = 48px`；抽出纯函数 `result_row_layout(rect, kind)` 返回 `ResultRowLayout`（高亮、图标、文字起点与基线、行尾操作区、大小/修改时间右对齐坐标、名称最大宽度），只由行矩形与条目类型决定，悬停/选中/普通三态共用同一份坐标。高亮矩形改为 `rect.shrink2(1.0, 0.0)`，铺满整行高度、不预留纵向扩张空间。行尾操作按钮始终按固定矩形创建，非激活行仅 `set_opacity(0.0)`；悬停只替换行底色、图标底色、说明文字颜色与操作区透明度，不再条件性新增/移除控件。`ui_render_tests::demo_row` 同步为 38px 行高与 26px 图标。
- **高亮增强与悬停/滚动跟手**：`result_row_highlight(p, selected)` 在 `control_hover.top`/`control_active.top` 上按 0.68/0.38 比例叠加强调色（悬停填充 alpha 深色约 84、浅色约 123，描边 alpha 140；选中填充与描边更强），高亮矩形内描 1px 强调色细边；`rect_filled`/`rect_stroke` 仍画在同一固定矩形，零几何变化。移除 ADR-036 引入的 45ms/90ms 悬停防抖（`result_hover_debounced/pending`、`step_result_hover` 及相关字段与测试）：悬停直接由 `row_hover_active` 即时判定，配色与操作区透明度用 `animate_bool_with_time`（80ms）过渡，egui 在动画中自动 `request_repaint`。滚动卡顿根因是应用空闲限流在无输入事件的帧里 `sleep(66ms)`，把 egui 滚轮指数平滑的后续帧和悬停颜色过渡帧压到约 15fps，且 `smooth_scroll_delta` 被 `ScrollArea` 消费清零后无人请求下一帧；现抽出 `should_idle_throttle(dragging, repaint_in_flight, has_events, scrolling)`，仅在四者均为空时限流，并在结果区本帧消费过 `smooth_scroll_delta` 时主动 `request_repaint()` 连续出帧。
- **验证**：`cargo test -p craftools-app` 80 通过、`cargo test --workspace` 242 通过（7 ignored；新增/替换 4 个测试：紧凑行高容纳图标与两行文字且高亮无纵向内缩、元数据列与表头对齐且与名称区不重叠、相邻行相对几何完全一致、深浅主题下高亮比普通玻璃悬停更醒目且选中强于悬停；用 `idle_throttle_skips_when_scrolling_or_animating_and_applies_only_when_idle` 替换原悬停防抖测试）；全工作区 `cargo test --workspace` 与 `cargo clippy --workspace --all-targets` 无新增告警；`release-notes.md` 未发布第 99 条。尚未人工验证：真机悬停高亮观感与滚轮滚动流畅度（未运行 GUI 自动化）。

## ADR-045 长截图分块匹配、大选区工具条内收、工具图标加粗与保存通知定位

- **长截图误报「未找到重叠」**：旧算法对整行计算单一哈希，选区右侧滚动条滑块随滚动移动、固定侧栏/页眉页脚不随内容滚动，都会让每一行哈希都不同；固定侧栏较宽或滚动条滑块较长时命中率低于 50% 阈值，导致一直提示「未找到重叠」。高 DPI 小数像素滚动（相邻行在垂直方向混叠）也会让精确哈希全失效。现改为每行切分最多 24 个水平块（`BlockSig { hash, weight }`，权重规则见 ADR-047），纯色/平滑渐变块权重 0 不参与比较，一行中一致块权重占比 ≥60% 且一致总权重 ≥3 即视为同一行（`ROW_MATCH_NUM/DEN = 3/5`），滚动条/固定侧栏/光标闪烁最多破坏少数块；同位置有内容块匹配 ≥40%（至少 3 块，`STATIC_MATCH_NUM/DEN = 2/5`）时返回 `Unchanged` 并推进上一帧签名，避免光标/动图变化误报无重叠。精确匹配失败后用每行 64 点横向亮度剖面（仅比较有内容块覆盖的列）与相邻旧行 1/2 混合做容错匹配（单点容差 3、行内 ≥65%、整体 ≥70%，按匹配行数最多、误差最小、位移最小择优）。失败帧不修改结果状态，可继续小幅滚动重试。
- **工具条靠近鼠标释放点**：`toolbar_layout_rect(sel, anchor, ...)` 接收选区完成时的鼠标释放点（`Overlay.sel_release`：拖拽为释放端坐标，整窗单击为点击位置）。小选区按释放点所在选区上/下半边优先放在外侧上方/下方，水平以释放点居中并钳制到屏幕边距；选区面积 ≥ 屏幕一半（`area * 2 >= screen_area`）或上下外侧都放不下、且内部能容纳（宽高各内缩 8 逻辑像素）时，工具条放进选区内部靠近释放点：水平以释放点居中并钳制在选区内部，垂直优先释放点下方、其次上方，放不下再回退到释放点所在半区的角落。工具条只在浮层绘制，最终合成仍从原始截屏裁剪，不进入图片。
- **截图工具条图标发虚**：`craftools-icons` 新增 `rasterize_with_stroke_width(icon, size, stroke_width)`，将 SVG 的 `stroke-width="2"` 替换为指定值后光栅化；`craftools-capture::draw` 的 `cached_icon` 改用 2.8 描边宽度（+40%），缓存键仍为 `(icon, px)`。仅影响 GDI 截图工具条，egui 界面与录屏控制条仍用原始 2.0 描边。
- **保存通知点击定位**：`CaptureAction::Notice`（跨 crate 契约，见 ARCHITECTURE §3.3）追加 `reveal: Option<PathBuf>`；截图「保存」成功与长截图保存成功携带文件路径，主窗口隐藏时经托盘气泡显示「已保存到 …」。`TrayControl` 新增 `notify_saved(title, text, path)`，在共享槽保存待定位路径；托盘窗口过程处理 `NIN_BALLOONUSERCLICK`（0x0405）时取走路径并在后台线程调用 `winutil::reveal_in_explorer` 打开资源管理器并选中文件；`NIN_BALLOONHIDE`/`NIN_BALLOONTIMEOUT` 清空旧路径，普通 `notify` 清空路径避免串台。录屏保存完成进入视频编辑页后也发送「录屏已保存到 <路径>」气泡。
- **验证**：`cargo test --workspace` 全部通过（craftools-app 82、capture 69 含 7 ignored、core 33、icons 3、index 8+12、packs 25、record 29；新增滚动条滑块、固定侧栏、小数像素混叠、光标闪烁不误报、工具条靠近释放点（小选区外侧/大选区内部右下与左上/全屏）、图标加粗覆盖率、气泡点击路径消费与超时清理等测试）；`cargo clippy --workspace --all-targets` 无新增告警。尚未人工验证：真实浏览器/资源管理器滚动拼接、真机工具条位置与加粗观感、点击 Windows 托盘气泡定位文件（未运行 GUI 自动化）。

## ADR-046 长截图动图容错、四角框选、上一屏重叠标记与滚轮事件辅助

- **问题**：长截图选区里只要有动图/视频/光标闪烁等持续变化的区域，整帧永远不会完全相等，旧轮询一直等不到稳定帧或把局部变化当成新内容去匹配，最终打断拼接并误报「未找到重叠」；同时长截图期间缺少明确的选区边界提示，用户滚动时也不知道当前屏与上一屏重叠了多少、还能滚到哪里；仅靠定时抓帧也会在快速滚动中错过最佳采样时机。
- **动图容错**：`scrollshot::frames_mostly_same` 在同位置有内容块匹配 ≥40%（至少 3 块）时判定画面仍停在同一位置；`on_long_poll` 用它代替整帧相等来累计稳定帧，`push_frame_with_sig` 也先用它拦截局部动画变化并推进 `last_sigs`，既不触发拼接也不报无重叠；真正滚动后仍靠分块行匹配忽略动图区域、用其余静态行完成重叠定位。
- **四角框选标记**：新增 `long_corner_metrics`（臂长 16 逻辑像素、粗 4 逻辑像素，按 DPI 缩放并设最小 3px/10px）、`long_corner_rects`（位于选区四角外侧的窗口矩形）与 `long_corner_arm_rects`（窗口本地坐标的两条臂）；长截图开始时在选区四角显示 4 个 `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE` 分层窗，用 `SetWindowRgn` + `CombineRgn(RGN_OR)` 裁剪成 L 形并绘制强调蓝色，位于选区之外且被无 `CAPTUREBLT` 的 BitBlt 排除，不进入抓屏与最终合成；停止/关闭长截图时隐藏/销毁。
- **上一屏已有标记**：`ScrollStitcher::overlap_preview(sig, hint)` 在非静止帧上计算 `height - shift` 作为选区顶部与上一张已拼接帧重叠的行数（会复用精确/容错匹配与滚轮提示），无重叠/反向/失败/刚拼接后返回 `None`。`on_long_poll` 仅在重叠行数变化时调用 `update_long_overlap_windows` 更新三块位于选区内、可穿透的分层覆盖窗：顶部淡蓝遮罩（窗口 alpha 44）、分界线（alpha 232）与「上一屏已有」圆角标签（alpha 236，按文字宽度与 DPI 定位在分界线右上方/下方并钳制在选区内），让用户直观看到当前滚动位置与已覆盖区域；这些空层窗同样不参与 BitBlt 抓帧，停止/完成时隐藏。
- **滚轮低层钩子与位移估算**：系统滚轮增量是「格数/滚动量」而不是各应用的像素位移（浏览器平滑滚动、不同控件步长与行高各异），不能直接作为拼接位移。实现改为：长截图开始时在当前线程安装 `WH_MOUSE_LL` 低层钩子，回调只读取 `MSLLHOOKSTRUCT.mouseData` 高字的带符号 wheel delta、通过 `PostMessageW(WM_APP_LONG_WHEEL)` 投递给浮层后立即 `CallNextHookEx`（不在钩子里做耗时操作，避免 Windows 超时移除钩子）；安装失败不阻塞，仍由 140ms 轮询兜底。浮层收到 `WM_APP_LONG_WHEEL` 后向下滚动时按 `SPI_GETWHEELSCROLLLINES` 估算预期位移（`delta/120` 格 × 系统行数 × 20 逻辑像素 × DPI，最低 0.5 倍；整页滚动按选区高度 90%），存入 `wheel_hint`（1.5 秒有效），立即调用一次 `on_long_poll` 刷新重叠标记并重置轮询计时。`wheel_hint` 只传入 `find_scroll_shift_exact/fuzzy` 作为多候选匹配数相同时的择优提示，真实位移始终以选区像素行匹配结果为准；向上滚动不设提示。
- **验证**：`cargo test --workspace` 全部通过（craftools-app 82、capture 69 含 7 ignored、core 33、icons 3、index 8+12、packs 25、record 29；新增动图无滚动不误报、动图+滚动仍可拼接、`frames_mostly_same` 忽略动图但检测滚动、`overlap_preview` 返回 70 行、四角 L 形标记位于选区外且臂交叠厚度正确、滚轮位移估算含 DPI/整页滚动）；`cargo clippy --workspace --all-targets` 无新增告警。尚未人工验证：真实含动图网页长截图滚动、四角与「上一屏已有」覆盖层在真机上的位置/配色/透明度观感、低层滚轮钩子在真实滚轮与触摸板下的响应和退出清理（未运行 GUI 自动化）。

## ADR-047 长截图区块内容权重与自动滚动

- **问题（区块权重）**：此前 `BlockSig` 只区分纯色/渐变（亮度极差 < 12 权重为 0）与有内容，所有有内容块等权。大片留白上的一根细分隔线、竖线或只有几个像素的小装饰也会以完整权重参与匹配，与整块文字/图标等价，容易产生错误位移候选或让关键内容块的不同被稀疏块稀释。现改为 `BlockSig { hash, weight }`（0–4）：先用 32 档亮度直方图取块内主导背景，统计与背景亮度差 ≥ 16 的墨迹像素，并要求存在相邻亮度差 ≥ 12 的锐利边缘；纯色/平滑无边缘块权重 0；单线或 ≤2 个墨迹像素权重 1；墨迹覆盖率 5–15% 的小装饰权重 2；15–30% 权重 3；≥30% 的密集内容权重 4。`exact_row_matches` 改为按权重比较：每个有内容块取两侧较大权重作为比较权重，哈希一致计为一致权重，要求一致权重占比 ≥60% 且一致总权重 ≥3（`MIN_ROW_WEIGHT`）；因此单根线或孤立小装饰无法单独支撑一行匹配，密集块不一致也不会被多个小装饰块“凑数”通过。`row_has_content` 要求至少一个权重 ≥2 的块且总权重 ≥3，容错剖面只采样权重 ≥2 的块，避免纯线行参与位移搜索与静止判定。
- **问题（自动滚动）**：长时间手动滚动需要替代方案，且“每次固定翻选区高度一半”与“触底自动停止、任意键/动鼠标中断后可继续”需要可恢复的状态机。控制条新增「自动/暂停/继续/已停止」按钮（`AutoScrollState::{Idle, Running, Paused, Finished}`，按钮宽度 50 逻辑像素，状态栏 170 逻辑像素；运行中绿色、暂停橙色、结束灰色禁用）。点击开始/继续时把光标移到选区中心（外框/四角/重叠标记均可穿透），通过 `SendInput` 注入向下滚轮；为兼容部分应用对单次超大 delta 的截断，按每格 120 拆分为多个滚轮事件。
- **自动滚动位移约 1/3 选区高度**：`auto_scroll_target_shift = round(height / 3)`。早期按 1/2 目标时，系统每格滚轮估算（`SPI_GETWHEELSCROLLLINES`）常低于浏览器等应用的实际像素步长，容易一次滚过整个可见区导致无重叠。现在初始估算保守按每行 36px × 系统行数 × DPI、每格至少 96px × DPI，宁可首轮少滚；每轮拼接成功后用实测 `shift / 实际发送 wheel 单位` 校准 `auto_px_per_unit`（常规 0.7 实测 + 0.3 旧值平滑，夹取 0.01..100），若实测位移超过目标 1.25 倍则直接采用实测值并再放大 8%，使下一轮立即缩小；发送前把目标位移写入 `wheel_hint`（自动运行中钩子回传的滚轮消息不再覆盖该提示，也不逐个触发整帧抓取）。成功后等待 140ms 再发下一轮，使每轮尽量稳定在约 1/3 选区高度并保留足够重叠。
- **触底与上限**：发送滚轮后 950ms 内画面仍停在基准位置（含动图容错判定为同位置）记一次未滚动，连续 2 次（`AUTO_SCROLL_MAX_NO_CHANGE`）判定已触底或无法继续，置 `Finished` 并提示“已滚动到底部，自动滚动已停止”，按钮禁用不可恢复；达到高度上限同样置 `Finished`。自动滚轮导致 `NoOverlap` 时暂停自动滚动，并把 `auto_px_per_unit` 放大 1.6 倍以缩小下一次继续时的步长；`on_long_poll` 记录发送时间与单位数，`Appended` 时校准并清零未滚动计数。
- **中断与继续**：长截图期间额外安装 `WH_KEYBOARD_LL`，自动运行中标记 `LONG_AUTO_ACTIVE`；鼠标/键盘低层钩子回调仍只做 `PostMessageW(WM_APP_LONG_USER_INPUT)` 后立即返回，忽略 `LLMHF_INJECTED` 的自动滚轮；启动/继续后 260ms 内忽略鼠标事件，避免启动点击的抬起与光标归位立刻触发暂停。收到任意真实按键或鼠标移动/点击后置 `Paused`、保留已截取内容并提示“已暂停，可继续或手动滚动”；暂停期间手动滚轮继续按原逻辑抓帧拼接，点击「继续」从当前位置恢复自动滚动。自动运行中第一次 `Esc` 只暂停（同步置 `esc_was_down` 防止轮询误取消），暂停/普通状态下 `Esc` 才取消长截图；停止/关闭/销毁时卸载两个钩子并清除 `LONG_AUTO_ACTIVE`/事件目标。
- **上一屏覆盖区常亮与缩放跟随动画**：初版重叠窗每次轮询变化都反复 `ShowWindow`/`InvalidateRect`，自动滚轮步进时呈现为出现-消失-再出现的闪烁，且高度按 140ms 轮询阶跃跳变。现改为绿色系独立分层窗（遮罩 alpha 70、分界线 236、深绿圆角「上一屏已有」标签 240，与蓝色选区边框区分），首次出现后长截图期间保持常亮：拼接完成时 `overlap_rows` 清空也不再隐藏覆盖窗，只保留上次覆盖高度。新增 `LONG_OVERLAP_TIMER_ID`（16ms）与 `step_long_overlap_animation`，用指数阻尼 `advance_overlap_rows` 让显示高度平滑跟随目标重叠行数（向上增长/回退均不越界），仅在尺寸变化时 `SetWindowPos`，只在首次显示时创建标签圆角 region 并显示/无效化，其余时间不重复隐藏或全窗重绘；停止/取消/完成时由 `reset_long_overlap_animation` 统一复位隐藏。
- **验证**：`cargo test --workspace` 全部通过（craftools-app 82、capture 75 含 7 ignored、core 33、icons 3、index 8+12、packs 25、record 29；新增目标位移为选区 1/3、保守初始滚轮估算、覆盖高度平滑跟随不跳变不越过目标，以及此前的权重、动图、重叠、四角、自动滚动换算/按钮/布局测试）；`cargo clippy --workspace --all-targets` 无新增告警。尚未人工验证：真实浏览器/资源管理器/应用中的自动滚动步长与触底判定、`SendInput` 滚轮在不同应用（含平滑滚动、整页滚动、UWP）下的实际位移和校准收敛、鼠标/键盘中断与继续、`Esc` 暂停/取消交互、绿色覆盖窗的常亮观感与 60fps 缩放动画流畅度（未运行 GUI 自动化）。

## ADR-048 选区边缘/四角拖拽改选区与长截图固定顶/底栏容忍

- **问题（选区调整）**：普通截图只在选区四角绘制了圆形手柄，但手柄只服务于选中标注的缩放；建好选区后若要微调范围只能取消重框。现新增 `SelHandle`（N/S/W/E/Nw/Ne/Sw/Se）与 `SelectionResizeDrag`：`selection_handle_at` 按 DPI 判定角（容差 12 逻辑像素，最低 8px）与边（7 逻辑像素，最低 5px），角优先于边；普通截图在工具条与注解手柄都未命中时，拖动选区边缘/角实时调用 `resize_selection_rect` 更新选区（钳制在屏幕内、最小 4px、不翻转），显示对应缩放光标，同步更新工具条位置与释放点；长截图模式下外边框与四角窗改为可接收鼠标消息（移除 `WS_EX_TRANSPARENT`，重叠覆盖窗保持穿透），悬停显示缩放光标，按住拖拽实时更新选区/HUD/四角位置并暂停抓帧与自动滚动，松手若选区变化则停止当前拼接并按新选区立即重启长截图抓取首帧（旧拼接结果尺寸已不适用）。
- **问题（固定顶/底栏）**：长截图选区框进聊天窗口群名标题栏或输入框时，这些固定栏在滚动中保持同位置一致，但会作为不匹配行计入重叠区；当固定栏占比稍大，匹配行不足有内容行一半就会持续提示「未找到重复」。现新增 `detect_fixed_chrome`：从顶/底边界向内统计同位置逐行一致（无内容或 `exact_row_matches`）的连续行，单侧最多 40% 高度且至少含 2 行有内容行，去除后至少保留 8px 可滚动区，否则不启用；精确匹配、容错匹配、`frames_mostly_same` 与 `overlap_preview` 均跳开固定栏行，位移上限与最小重叠按可滚动高度计算。`frames_mostly_same` 在整帧 40% 阈值由边界固定栏凑够时，改用去除固定栏后的中部匹配或是否存在有效滚动位移，避免把含大固定栏的真实滚动误判为静止动图。
- **底栏剔除与追加范围**：首次识别到底部固定栏（如输入框）时，从 `ScrollStitcher` 首帧结果末尾裁掉固定栏行并在后续拼接中保留该高度；后续只追加新帧可滚动内容区底部的 `shift` 行（`content_bottom - shift .. content_bottom`），避免固定输入框每滚一轮被重复拼进长图并丢失同样行数的新内容；顶栏只保留在长图顶部一次。`overlap_preview` 的绿色覆盖高度改为 `height - fixed_bottom - shift`，不把底栏算作重叠内容。
- **验证**：`cargo test --workspace` 全部通过（craftools-app 82、capture 79 含 7 ignored、core 33、icons 3、index 8+12、packs 25、record 29，共 271 通过 7 ignored；新增选区角/边命中与缩放指针手柄、单边拖拽只动该边、屏幕钳制与最小 4px 不翻转、固定群名顶栏+输入框底栏的位移匹配/底栏裁剪/重叠覆盖高度测试）；`cargo clippy --workspace --all-targets` 无新增告警。尚未人工验证：普通截图与长截图拖拽选区边缘/四角的真机手感与光标切换、微信聊天记录实际滚动截图（固定群名+输入框）的匹配与导出长图、以及高 DPI/多显示器下的边框命中区域（未运行 GUI 自动化）。

## ADR-049 长截图分类式拼接：固定栏探测、有符号偏差位移估计与无重叠首尾直连

- **问题**：真实聊天/浏览器页面里，选区常同时包含固定群名标题/标签/地址栏（顶栏）、输入框/悬浮 dock（底栏）、固定侧栏、滚动条或较宽动画列，且正文常是白底稀疏文字。旧算法直接按精确块哈希和固定容差（单点 3、行内 65%、整体 70%、权重占比 60%）匹配整段重叠：固定栏计入重叠区会把匹配比例拉低；白底大片空白列会稀释错误位移的代价；固定侧栏/动画列会让哈希与固定比例同时失效，最终频繁提示「未找到重复」而完全无法拼接。仅按滚轮高度硬接则受应用步长、平滑滚动与 DPI 影响，并会漏掉/重复内容，不可靠。参考开源项目 `long-screenshot`（MIT，移动端长截图）的公开思路：**先判断固定头尾栏，再在内容区全范围扫描重叠并核对接缝，实在没有重叠就首尾直连**，但按其增量拼接模型在 Rust 中独立重新实现，不复制其代码。
- **固定栏分类（先于内容匹配）**：`detect_fixed_chrome` 先按整列同位置平均亮度差找出确实随滚动变化的采样列（排除固定侧栏列），再逐行比较同位置剖面平均亮度差 < 6（白底稀疏行不会被大片背景稀释）。固定带内允许连续 4 行动态图标/时间/光标等非固定行，且带内至少一半行真正固定，并要求固定带内至少 2 行含纹理（暗色稀疏页面底部大片纯背景行同位置差也是 0，不能单独撑起固定栏或触发底部裁剪），防止边缘偶然空白行被当成底栏。半透明悬浮输入框/dock 的背景随内容变化，灰度差测不到，改用水平强边（相邻剖面差 >25）位置的边缘 Jaccard（≥0.40、至少 4 条边、允许 1 行断点、连续 ≥3 行，带 2.5% 圆角/阴影留白）；宽度不足 32 采样点或中部内容行平均 Jaccard ≥0.30（存在固定侧栏）时禁用 Jaccard 避免误判。灰度差已逐行给出精确边界时直接采用，不再叠加 Jaccard 留白，避免把紧邻固定栏的正常内容行误裁掉。单侧最多 30% 高度、中间内容至少保留 30%。精确匹配、位移估计、容错匹配、静止判定与 `overlap_preview` 全部在去栏后的内容区工作。
- **有符号偏差位移估计**：位移求解顺序为精确块哈希 → 有符号偏差剖面位移估计 → 固定容差剖面兜底。`FrameSig` 除亮度剖面外记录每行相对行中位亮度的有符号偏差（`deviation`）：纯背景列为 0，文字列保留亮/暗极性；只比较偏差绝对值 ≥4 的采样列。每行先以采样列差值中位数扣除行级偏移（同时归一化整体亮度漂移与固定侧栏改变各行中位数带来的基准跳变），再允许与相邻旧行 1/2 混合以覆盖高 DPI 小数像素滚动。逐行者扫描所有候选位移（偏差度量在错开 1 行时误差迅速升高、谷底很窄，粗步长会直接跨过真实位移）：每候选统计各采样列平均误差并保留误差最低的 50% 列（忽略固定侧栏、滚动条、宽动画列）；行距按可滚动高度取 4/2/1，最多 32 个剖面采样列。取误差最低的最多 8 个谷底（间隔 ≤4 去重）各自 ±6 精化，按 `0.6*mean + 0.4*median` 排序，滚轮提示在 `max(scrollable/4, 32)` 内且与最优分差 <4 时优先提示轨迹。
- **接缝复核与静止判定**：对最优位移 ±24 内检查新帧内容区顶部最多 100 行有纹理行的接缝行误差中位数；中位数 ≤16 直接采信，或中位数 ≤0.6 倍 ±2..4 邻域最小值为深坑时采信并吸附到该行；接缝全为平坦留白时退回全局中位数 ≤16 且有效行 ≥4。全局 `mean > 40 且 median > 16` 直接拒绝。静止判定 `frames_mostly_same` 只统计两侧任一有纹理（偏差 ≥4）的采样列，平均绝对差 <8 才视为同一行：不能对整行所有列求平均，否则暗色评论区/白底稀疏文字页中文字只占少数列，滚动后不同文字行的差异会被大片纯背景列稀释到阈值以下，被误判成「未滚动」而让自动滚动提前提示到底。并保留固定栏中部复核，避免宽固定侧栏以块权重占比制造「未滚动」误判；容错兜底也改为有符号偏差 + 行偏移 + 有效列，单点容差 3、行内 13/20、整体 7/10。固定底栏只在确认滚动或直连后才裁剪，避免静止帧误裁结果末尾。
- **无重叠首尾直连与底栏处理**：内容区确实没有有效位移时不再返回 `NoOverlap` 拒绝拼接，而是 `ScrollAppend::DirectConcat`：从新帧顶栏下沿起向下最多 6% 高度找第一行有纹理内容（`entryRow`，跳过顶栏与顶部留白），把该行到内容区底部（跳过底栏）接到结果底部；首帧固定底栏只裁一次，顶栏只保留一次；纯色/无纹理帧仍返回 `NoOverlap`，超限返回 `HeightLimit` 并保持原结果。成功后更新 `last_sigs`，结果提示「无重叠，已首尾直连 · N px」（不再作为失败红色告警）；自动滚动中遇到直连时暂停并把每单位像素估计放大 1.6 倍，供用户继续时缩小步长。
- **提示窗排除出抓屏**：Windows 11 DWM 下 `BitBlt` 即使不带 `CAPTUREBLT` 仍会把置顶分层提示窗画进抓屏结果，导致「上一屏已有」绿色遮罩/分界线/标签被追加进最终长图（尤其覆盖区高度动画尚未跟上时，遮罩会落入新帧底部追加区）。现对长截图控制条、外边框、四角标记与重叠遮罩/分界线/标签全部调用 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`：屏幕上保持可见，BitBlt 抓屏显示底层真实页面内容（已用临时桌面探针验证：绿底上叠加红色分层窗，设置前抓到红色，设置后抓到绿色底层）；同时固定栏探测新增纹理行要求，避免纯背景空白行被误判为底栏。
- **验证**：`cargo test --workspace` 全部通过（craftools-app 82、capture 86 含 7 ignored、core 33、icons 3、index 8+12、packs 25、record 29，共 278 通过 7 ignored；scrollshot 25 个测试含固定群名顶栏+输入框底栏、半透明 dock 边缘 Jaccard、首尾直连跳过新帧顶/底栏且后续仍可重叠拼接、暗色稀疏页面滚动不误判静止、底部纯背景空白行不被当固定底栏、白底±8亮度漂移归一化、右侧 45% 动画列、左侧 45% 固定侧栏、小数像素、动图静止不误拼等）；`cargo clippy --workspace --all-targets` 无 error，`scrollshot.rs` 无告警（其他文件既有告警不变）。尚未人工验证：真实微信聊天记录/浏览器页面长截图的固定栏边界（尤其半透明悬浮 dock 的 Jaccard 阈值）、首尾直连后长图接缝观感、自动滚动在直连后的继续步长、以及本次修复在 B 站评论区真机上的完整效果（未运行完整 GUI 自动化；仅用独立桌面探针验证 WDA 抓屏排除行为）。

## ADR-050 批注画笔光标合批与托盘搜索/截图快捷键列

- **问题**：画笔粗细预览圆原先画在浮层缓冲的 `paint_brush_cursor`，系统 `IDC_CROSS` 光标由硬件通道叠在最上层。Windows 十字光标对底图做反相混合，红圆与白色十字重合处会显示成绿色；且圆只随 `WM_MOUSEMOVE` 触发整屏重绘，落后于即时移动的系统光标，看起来不跟随鼠标。
- **方案**：把白色十字（带深色描边）与画笔预览圆栅格化到同一张预乘 BGRA 位图（`render_brush_cursor_image`），用 `CreateIconIndirect` 创建透明 `HCURSOR`（`create_brush_cursor`），热点在位图中心；绘制顺序为十字在下、深色外沿 + 当前颜色整圆 + 对比描边在上，圆天然覆盖十字且不经过系统反相。`Overlay` 通过快捷键 `(线宽, DPI, 颜色)` 缓存光标，键变化时先 `SetCursor` 新句柄再 `DestroyCursor` 旧句柄；鼠标移动、`WM_SETCURSOR` 与粗细/颜色/工具变化都走 `apply_cursor` 选择自定义光标或系统指针，不再在 `paint_chrome` 绘制预览圆，也去掉了移动鼠标时的预览失效重绘。光标由系统光标通道绘制，位置与十字严格同步。
- **托盘菜单**：固定项「搜索」「截图」用 `tray_menu_label_with_hotkey` 生成 `名称\t绑定`，Win32 菜单将制表符后内容右侧对齐显示为快捷键列；绑定从托盘线程持有的 `HOTKEY_CFG` 读取，为空时只显示名称；其他固定项与可选功能不加宽列。
- **验证**：`cargo test -p craftools-capture brush_cursor`（中心与圆内像素为当前红色、圆外十字臂仍为白色、边缘透明；1/4/24px 线宽均能创建非空光标句柄）、`cargo test -p craftools-app tray_menu_labels_show_search_and_screenshot_hotkeys` 通过；需真机观察自定义光标观感与托盘菜单快捷键列（未运行 GUI 自动化）。

## ADR-051 截图 OCR 结果窗口（大爆炸分词）与二维码识别

- **问题**：截图 OCR 原先识别成功后直接复制到剪贴板并关闭浮层，用户无法先检查/编辑；系统 OCR 对中文会在字与字之间插入空格，且丢失换行；截图页也缺少二维码识别入口。
- **方案（OCR 文本清理）**：`ocr::recognize` 按 `OcrResult::Lines()` 逐行读取并保留换行（需 `Foundation_Collections` feature），`tidy_ocr_text` 去掉与中文/全角标点相邻的 OCR 分隔空格，保留英文单词间空格；超大选区按 `OcrEngine::MaxImageDimension` 动态降采样。
- **方案（结果窗口）**：`CaptureAction::TextRecognized` / `QrDecoded` 把结果交给主程序新增的独立 egui 视口（`ocr_result.rs`）：上半部为可编辑多行文本域，下半部为“大爆炸”词块（中文常见词/双字切分、ASCII 单词与 URL 整体成块、标点单列），支持点击、Shift+点击连选、Ctrl+点击加选、按住拖动连选，复制全文/复制选中按原文间隙恢复英文空格与换行；二维码内容支持打开 http/https 链接。结果窗口使用标准可激活窗口以支持文本编辑与 IME。
- **方案（二维码）**：`craftools-capture::qr` 使用纯 Rust `rqrr` 0.11（默认关闭 image feature，MIT/Apache-2.0/ISC，约 38 KB 源码；依赖 g2p、lru）解码选区 BGRA 灰度图，依次尝试正常、反色与 ≤480px 时 2× 最近邻放大；未找到时保持浮层并提示。替代方案 WinRT BarcodeScanner 依赖扫码硬件，不适用桌面截图。
- **迁移（D2D 前端阶段 3）**：结果窗口已从 egui 子视口迁移为 `craftools-ui::recognize` 的原生 D2D/DComp 独立窗口（标题栏可拖动、最小 420×340、置顶、支持编辑/IME/大爆炸词块与滚动），分词与选中拼接算法迁至 `craftools-ui/src/recognize.rs`，应用侧 `ocr_result.rs` 只保留窗口线程生命周期管理；交互与行为与原 egui 版一致，主窗口隐藏在托盘时仍可独立显示。
- **验证**：`cargo test -p craftools-capture`（92 通过，7 ignored；含 tidy_ocr_text 中文去空格/英文保留、二维码夹具正常/反色解码与无码返回 None）、`cargo test -p craftools-app ocr_result`（分词与选中文本拼接）、`cargo test --workspace`、`cargo clippy -p craftools-capture -p craftools-app --all-targets` 无新增告警；尚未人工验证真机截图 OCR 结果窗口的交互手感与二维码实拍识别。迁移后由 `craftools-ui` 的分词/选中/离屏交互测试覆盖，测试命令见阶段 3 验证记录。

## ADR-052 组件包 PP-OCRv6 ONNX 推理接入并替代系统 OCR 默认路径

- **问题**：组件包下载到 `%LOCALAPPDATA%\Craftools\packs` 后此前只有解压与安装状态，没有运行时代码加载 `onnxruntime.dll` 与 PP-OCRv6 模型，因此下载前后截图 OCR 结果完全相同；系统 OCR 依赖语言包，小字/低对比度/中文分词效果不稳定。
- **方案（动态加载 ORT）**：不新增第三方 crate。`craftools-capture::ort` 通过 `LoadLibraryExW(LOAD_WITH_ALTERED_SEARCH_PATH)` + `GetProcAddress("OrtGetApiBase")` 按 ONNX Runtime 1.20.1 C API 固定槽位调用创建环境/会话、`Run`、读取输出形状与数据；同目录 `onnxruntime_providers_shared.dll` 随 altered search path 解析；所有 ORT 句柄用 RAII 守卫释放，失败时连同已创建对象与 DLL 句柄一起清理。相比引入 `ort` crate，避免新增依赖与编译期版本锁定，组件包升级 DLL 即可生效。
- **方案（PP-OCRv6 链路）**：`ppocr.rs` 从 packs 目录发现 `onnxruntime-cpu/*/onnxruntime.dll` 与同版本 `ppocr-mobile/*/{det,rec}_small.onnx`（三者齐全才启用，首次 OCR 懒加载并缓存，用户安装后下次截图即生效）。检测前处理按最长边 960 缩放并向上对齐 32、BGR/ImageNet 归一化；后处理为概率阈值 0.3、8 连通域、均值阈值 0.5 与 DB 外扩公式。识别前处理高度 48、等比宽度、右侧补 0 到至少 320 宽、BGR 归一化到 [-1,1]；字典从识别 ONNX 内嵌 metadata `character` 解析（最小 protobuf 读取器），类别排列 blank(0)+字典+空格，贪心 CTC 解码；按视觉行排序合并并统一 `tidy_ocr_text`。取舍：屏幕文字以水平排版为主，检测框先用轴对齐外接框，未实现旋转最小外接矩形与方向分类器，倾斜/竖排文字可能漏检。
- **方案（回退与可观测）**：`ocr::is_available()` = 组件包完整安装或系统 OCR 可用；`recognize_with_engine()` 优先 PP-OCRv6，未安装/加载失败/推理失败写 WARN 回退 `Windows.Media.Ocr`。`CaptureAction::TextRecognized { text, engine }` 把实际引擎名带到独立结果窗口提示行（“识别引擎：PP-OCRv6 / 系统 OCR”）；日志记录引擎加载（含 ORT 版本）与每次识别的字符数/耗时，便于确认实际运行。
- **验证**：单测覆盖 packs 路径发现、ONNX metadata 字典解析、字符表/CTC、检测缩放与连通域后处理、行合并、ORT 缺失 DLL 错误；`#[ignore]` 真实模型测试覆盖白底中文/英文样张、深色主题彩色/小字/低对比度样张与长行（本机安装组件包，忽略测试手动运行，结果与样张完全匹配）；`cargo test --workspace`、`cargo check --workspace --all-targets`、`cargo clippy -p craftools-capture -p craftools-app --all-targets` 通过且本次修改文件无新增告警。尚未人工验证真机截图浮层触发 OCR 的完整交互（未运行 GUI 自动化）。

## ADR-053 系统主题跟随与原生启动器窗口（D2D 前端阶段 4）

- **问题**：主题原先只有固定 `dark`/`light` 两种偏好，无法跟随 Windows 设置 › 个性化 › 颜色 › 应用模式；阶段 4 需要把启动器主界面从 eframe/egui 迁移到 `craftools-ui` 的原生 D2D/DComp 窗口，同时保留设置页、预览、托盘与热键功能不中断。
- **方案（主题偏好与跟随）**：`config.theme` 保持字符串字段不新增字段，新增合法值 `system`（同时接受 `auto`/`follow` 旧式手写别名），默认仍为 `dark` 以兼容已有配置；新增 `ThemePreference::{System,Dark,Light}` 负责解析、`as_str` 与按系统浅色状态 `resolve`，`config.theme` 只在用户显式选择时写入，系统变化触发的自动切换不覆写偏好。`craftools-core::system_theme` 只读查询 `Personalize\AppsUseLightTheme` DWORD（非零=浅色），读取失败按深色兜底；`main.rs` 启动独立监听线程每 700ms 轮询，仅在变化时经 `Emitter` 发送 `AppEvent::SystemThemeChanged` 唤醒主循环（隐藏时同样可触发），避免 WinRT `ColorValuesChanged` 在传统 Win32 进程中的丢事件问题。设置页新增「外观」页提供跟随系统/深色/浅色三选一，并显示当前系统主题与生效主题；顶栏、托盘与热键「切换主题」以当前解析后的主题切到相反的固定主题并持久化，避免跟随系统模式点击后立刻被系统拉回。新增 `craftools_ui::ThemeSync`（原子快照）由应用写入、原生窗口线程只读：OCR 结果窗口与启动器窗口在主题变化时实时重建调色板、更新 DWM 深色/亚克力属性并重绘，识别窗口不再固定为打开时的主题。
- **方案（原生启动器窗口）**：新增 `craftools-ui::launcher`（`LauncherModel` 视图快照 + `LauncherCommand` 上行命令 + `LauncherBridge` 共享桥 + `draw_launcher_window` 纯绘制函数 + `run_launcher_window` 独立线程窗口）。窗口 860×580、最小 640×420、置顶、可调整大小与拖动；包含品牌顶栏与快捷按钮（关闭/设置/主题/录屏/贴图/截图/保持唤醒）、搜索框（原生 `TextEditor`、IME、+笔记/置顶/清空）、分类胶囊、置顶笔记胶囊条、空状态语法标签与快捷操作、结果列表（选中/悬停高亮、行尾打开/定位/复制/编辑/置顶/删除、双击激活、键盘上下/PageUp/PageDown 与 Tab/Space 预览、Ctrl+Enter 定位、Ctrl+Shift+C 复制路径）、笔记内嵌编辑（正文+描述，Ctrl+Enter 保存、Esc 取消）、状态栏徽章/扫描进度与 Toast。所有新图标（顶栏动作、分类、行图标、行操作、按钮与 Toast）统一登记在 `craftools-ui/src/icon.rs` 的 `IconSlot` 表中。应用侧 `launcher_window.rs` 只负责线程生命周期与唤醒回调；主循环消费 `LauncherCommand` 驱动既有 `run_search`/`execute_item`/笔记与录屏/唤醒/主题动作，并通过 `LauncherModel` 回推结果；隐藏 eframe 主窗口只保留独立预览子视口。`winutil` 增加启动器窗口前台判定与按可见窗口选择预览定位矩形；`WindowHost::show/focus` 沿用 `AttachThreadInput` 置前以解决热键/托盘从后台线程唤起时的前台锁。
- **取舍与已知差异**：设置页、视频编辑与独立预览仍由 eframe 承载，待阶段 5/6 迁移后再移除 eframe（阶段 7）；原生启动器结果行暂用统一 `IconSlot` 文件类型图标，未接入 `shell_icons` 系统 Shell 图标；搜索/选中与笔记编辑在阶段 4 首次以桥接线程实现，后续阶段清理旧 egui 启动器代码。
- **验证**：`cargo test --workspace` 409 通过、13 ignored（capture 真机冒烟 12 + 剪贴板 1），0 失败；新增 `craftools-core::system_theme` 注册表转换/稳定性测试 2 个、`craftools-app::theme::preference_tests` 3 个、`craftools-ui` 内部启动器/桥/图标映射测试 4 个、`tests/launcher_window.rs` 12 个（深/浅离屏像素、空状态与笔记分类、输入与待回显保护、方向键/Page、Enter/Tab/Esc/Ctrl+Enter、行操作、双击、置顶解除、笔记编辑、滚轮误位命中、列表模式空格预览不插入空格）；`cargo clippy --workspace --all-targets` 无新增告警（仅 capture/icons 既有 `chunks_exact`、app `record_ui` 既有告警）；`examples/launcher_window.rs --visible --hold 3 --shot ...` 真机探针确认 860×580 DPI 96、DWM backdrop/dark/corner 全部生效、region_fallback=false，离屏与真机截图已人工查看（深/浅/空状态/真机）；未人工验证：完整 app 内热键唤起原生启动器与设置页往返、真实中文输入法候选窗定位、预览桥接、多显示器/高 DPI（100/125/150/200）与 Win10 1809–21H2 回退、系统主题在真实 Windows 设置面板切换时的 watcher 全链路（单测覆盖解析/同步槽，未修改系统注册表）。

## ADR-054 原生设置窗口与视频编辑器（D2D 前端阶段 5）

- **问题**：阶段 4 已迁移启动器，但设置页（9 个分页、动态配置、热键录制、保持唤醒选项、组件包管理与更新）和视频编辑（预览、胶片缩略图、时间轴裁剪/换序/拆分、导出设置）仍由 eframe/egui 承载；主题跟随与原生启动器已共用 `ThemeSync`/`IconSlot`，继续保留双套 UI 会产生重复布局、egui 纹理搬运与内存峰值。
- **方案（原生设置窗口）**：新增 `craftools-ui::settings`，提供 `SettingsModel` 只读快照、`SettingsCommand` 上行命令、跨线程 `SettingsBridge`（模型代际 + 命令队列 + 显隐请求 + `modal_active` 模态保护 + 关闭请求）与 `draw_settings_window`/`run_settings_window` 窗口循环；窗口 980×680、最小 760×520、置顶、可调整大小与拖动，使用 `WindowHost`、DWM 玻璃/圆角与 `ThemeSync` 实时切换深浅主题。左侧 9 个分页 + 顶栏（返回/品牌/标题/版本/主题切换/关闭）+ 底部状态栏；全部卡片/控件/胶囊/徽章使用既有即时模式控件与统一 `IconSlot` 图标（新增返回、主题三态、分页、按钮与视频工具图标，均登记在 `icon.rs` 表内）。文本编辑（目录、排除规则/白名单、书签、组件包 zip 路径、保持唤醒自定义时长、笔记正文/描述）由原生窗口本地持有，仅在失焦或点击动作按钮时提交最终文本，避免逐键回显；应用通过 `text_sync_nonce`/`awake_input_nonce`/`tab_nonce` 通知缓冲区/页签重置，周期快照不覆盖正在编辑的文本。应用侧 `settings_window.rs` 管理独立线程与关闭，`settings.rs` 负责 `sync_settings_model` 与 `handle_settings_command` 驱动既有配置/索引/热键/保持唤醒/组件包/更新逻辑，命令处理仍全部在主线程完成。
- **方案（视频编辑与图像管线）**：新增 `craftools-ui::image`，`BgraImage` 以 `Arc<Vec<u8>>` 共享 BGRA 像素，`ImageCache`（上限 96，LRU 淘汰）按图像 id 缓存 D2D 位图并支持 UV 裁剪/透明度绘制。`record_manager.rs` 移除 egui 渲染与纹理/ColorImage 分支，预览与胶片缩略图直接产出 `BgraImage`，由原生窗口逐帧取用；时间轴裁剪手柄/换序/拖动定位在原生 UI 状态中即时更新并回传 `VideoSetTrim`/`VideoScrub`/`VideoMoveClip`，播放/拆分/格式/画质/GIF 帧率/音轨/打开/定位/导出等通过 `SettingsCommand` 回到应用线程执行；添加视频/更换视频的文件对话框期间设置桥接 `modal_active=true`，避免失焦自动隐藏抢走对话框。应用主循环仅在原生设置窗口可见时推进 `record_manager.tick(dt)` 并在内容变化时重新同步快照（忙时 33ms 节流），不再依赖 egui 纹理上传；`render.rs` 的离屏设置渲染改为直接调用 `draw_settings_window`，保持既有 UI 快照测试可用。
- **取舍与已知差异**：独立预览窗口与 Markdown 预览在阶段 6 前仍由 eframe 承载，阶段 7 再移除 eframe/egui；旧 egui 设置页绘制代码仍保留在 `render.rs` mock 场景中供无窗口测试使用，真实应用路径已切换到原生窗口。系统文件夹/视频选择对话框通过阻塞调用在应用线程执行，期间原生设置窗口保持显示但不响应失焦隐藏；状态栏提示与 Toast 统一由 `SettingsModel.status` 同步。热键录制、文本输入与时间轴拖动均在原生即时模式状态内完成，不依赖 egui 输入状态。
- **验证**：`cargo test --workspace` 425 通过、13 ignored（capture 真机冒烟 12 + 剪贴板 1），0 失败；其中 `craftools-ui` 内部新增 `image`（BgraImage/UV/缓存）与 `settings`（模型默认、图标映射、桥接往返与命令队列、模型/图像缓存）单测，`craftools-ui/tests/settings_window.rs` 新增 10 个行为测试（9 分页深/浅离屏渲染像素层次、导航点击切页与去重、模型 nonce 强制切页、截图目录编辑失焦保存、热键录制 Ctrl+F10/Esc 取消及非录制状态忽略、Esc 返回启动器、时间轴空白定位、裁剪手柄范围钳制、顶部手柄跨中点换序、播放/拆分/GIF 格式胶囊与滚轮滚动）；`cargo check --workspace --all-targets` 与 `cargo clippy --workspace --all-targets` 无新增告警（仅 capture/icons 既有 `chunks_exact` 与 app `record_ui` 既有告警）；离屏快照已人工查看全部 9 分页深/浅（`craftools-ui/demo/d2d_baseline/settings/` 18 张），布局/控件/文字无截断或重叠；未人工验证：真实应用内从启动器/托盘/录屏进入原生设置窗口与返回往返、系统文件夹/视频选择对话框模态保护、热键录制后全局热键重新注册、导出视频/GIF 全链路、多显示器与高 DPI（100/125/150/200）缩放、真实中文输入法与滚动条惯性。
## ADR-055 原生独立预览窗口、Markdown 渲染与移除 eframe/egui（D2D 前端阶段 6+7）

- **问题**：阶段 5 后设置/视频编辑、启动器、OCR/识别均已迁到原生窗口，但独立预览与 Markdown 仍由 eframe/egui 子视口承载，主程序也必须同时链接 eframe/egui/glow/winit 与 OpenGL；两个 UI 栈并存使安装版隐藏常驻时仍初始化 OpenGL 与隐藏主窗口，加上启动器/设置/预览窗口线程在创建时即急切初始化 D3D11/D2D/DComp `GfxDevice`，实测专用工作集约 117 MB，与独立原生探针约 20 MB 差距明显。
- **方案（阶段 6 原生预览与 Markdown）**：新增 `craftools-ui::preview`（`PreviewModel`/`PreviewContent`/`PreviewLayout`/`PreviewCommand`/`PreviewBridge`、`draw_preview_window`、`run_preview_window`）与独立线程窗口（标题 `Craftools · 预览`，默认 640×560，置顶、`WS_EX_NOACTIVATE` 不抢焦点、标题带拖动、右上关闭）。应用侧 `preview.rs` 改为纯数据层（按路径+修改时间缓存，图片/文本同步读取，视频帧/PDF/Office/音频/压缩包走后台线程，产出共享 `BgraImage` 并维护内容版本号），`preview_window.rs` 管理线程、按启动器所在显示器工作区计算物理像素布局并映射选中项；预览窗口只回传关闭/打开本地文件/打开链接命令，Markdown 相对链接按文档目录解析且在应用线程用系统默认程序打开。`craftools-ui::markdown` 从旧 `app/markdown.rs` 移植纯解析器（标题、段落、强调/斜体/行内代码/删除线/链接、围栏代码块、引用、列表/任务项、分隔线、管道表格、HTML 容器只保留文本），原生渲染以 DirectWrite 主布局计算换行与行高、按行内样式逐段绘制并缓存排版计划（内容/宽度/主题变化才重建），链接命中区域点击回传 URL，长行/表格自动换行提供垂直滚动。
- **方案（阶段 7 移除 eframe/egui）**：`craftools-app` 的 `eframe`/`egui` 依赖与 `Cargo.lock` 中 glow/winit/epaint 等孤岛依赖移除；删除旧 egui 模块 `ui.rs`/`glass.rs`/`icons.rs`/`markdown.rs`/`shell_icons.rs`/`ui_render_tests.rs`，`theme.rs` 只保留 `ThemePreference`/`ThemeMode` 纯类型，`winutil.rs` 精简为 Shell/剪贴板/内存统计/DPI/前台查询与线程消息唤醒。主线程改为 Win32 线程消息驱动的 `CraftoolsApp::run_event_loop`：`init_event_loop_thread` 记录线程 id 并建立消息队列，跨线程唤醒统一 `PostThreadMessageW(WM_APP_WAKE)`（热键/托盘、系统主题监听与各原生窗口桥共用），主循环 `pump_thread_messages` 派发消息、`tick` 处理事件/窗口命令/预览同步/录屏/保持唤醒/失焦隐藏，再按 16–800ms 动态节流 `wait_event_loop`。`render.rs` 的 `--render` 与离屏测试改为直接调用原生 `draw_launcher_window`/`draw_settings_window`，不再经 egui 软件光栅化。
- **方案（延迟创建设备）**：`WindowHost` 新增 `new_auto`（`WindowInner` 的 `gfx`/`surface` 改为 `Option`），窗口线程创建时只建立 Win32 窗口与 DWM 属性，首次 `show`/`show_no_activate` 时才创建 `GfxDevice` 与呈现目标；启动器、设置、预览、识别窗口循环改用 `new_auto`。保留 `WindowHost::new` 为既有探针/示例入口。
- **之前错在哪 / 现在为什么对**：旧 Markdown 渲染在测试中发现 `IDWriteTextLayout::GetLineMetrics(None, &mut count)` 查询行数返回 `E_NOT_SUFFICIENT_BUFFER` 并写入所需行数，按错误提前返回会让行内样式列表为空、整段 Markdown 不可见；现忽略查询返回值并按 count 二次取行。旧代码把对不透明调色板色的 `scale_alpha` 当透明度使用（该函数只缩放预乘亮度不改 alpha），导致浅色主题表格斑马行与分隔线变成不透明黑块；新增 `with_opacity` 按直通 RGB + alpha 重建颜色，各主题预览快照恢复正常。批量删除旧 egui 路径避免之后误把隐藏 eframe 主窗口再引入，隐藏常驻不再占用 GL/D3D 设备内存。
- **取舍与已知差异**：原生预览继续使用统一 `IconSlot` SVG 图标；原生启动器的系统 Shell 图标提取已在 ADR-056 重新落地到 `craftools-ui::shell_icon`，旧 egui 视图测试不再存在；Markdown 解析器单测已完整迁入 `craftools-ui::markdown`。预览窗口不抢焦点，键盘关闭/切换仍由启动器侧处理，关闭按钮/打开按钮/滚动条与链接点击在窗口内完成。离屏 `render.rs` 出图走 D2D/WIC，不再与旧 egui 布局逐像素一致，官网图需要时重新生成。
- **验证**：`cargo check --workspace --all-targets --offline`、`cargo check -p craftools-app --features render --all-targets --offline` 通过；`cargo test --workspace --offline` 403 通过、13 ignored（capture 真机冒烟 12 + 剪贴板 1），0 失败，其中新增 `craftools-ui/tests/preview_window.rs` 5 个行为测试（图片/文本/Markdown/目录信息/空态深/浅离屏出图、关闭按钮、打开按钮、文本与 Markdown 滚轮滚动）、`markdown` 13 个解析器/链接点击单测与 `window::tests::hidden_auto_host_defers_graphics_device_until_surface_is_created`；`cargo clippy --workspace --all-targets --offline` 本次修改文件无新增告警（仅既有的 capture/icons `chunks_exact`、app `record_ui` 自动解引用与 core config 测试告警）；已人工查看 `craftools-ui/demo/d2d_baseline/preview/` 10 张离屏快照（深/浅主题 Markdown/文本/图片/目录/空态），文字、表格、代码块、任务项与滚动条无截断。未人工验证：完整应用真机热键唤起/托盘/失焦自动隐藏、独立预览窗口拖动与多显示器/高 DPI 摆放、真实中文 IME 与 Markdown 相对链接点击打开本地文件、安装版隐藏常驻内存对比（未执行 `--release` 打包或 GUI 自动化）。

## ADR-056 启动器真实图标与应用格子、进程树内存归属修复、截图工具条锁定

- **问题**：D2D 迁移后启动器结果行全部退化为 `IconSlot` SVG 占位图标且顶栏/空态用 `Sparkles` 冒充品牌 Logo；搜索 `weixin` 时精确同名文件夹压在「微信」应用之前，应用与文件混在纵向列表中；任务管理器把 Craftools 显示的 900+ MB 归因于启动器用 `ShellExecuteW` 把外部应用创建成 Craftools 子进程，外部应用（及微信等孙进程）持续运行后其专用工作集被合并计入 Craftools 进程组（实测 Craftools 自身仅 83.6 MB 专用工作集，进程树其余 834 MB 来自打开后常驻的微信与 Clash Verge）；截图选区完成后拖动边缘/角调整大小会反复改写释放点并重排工具条导致工具条跳动。
- **方案（进程树内存归属）**：`winutil::shell_open` 改为用当前 exe 拉起隐藏短命代理 `--internal-shell-open`，代理调用原 `ShellExecuteW` 后退出；目标程序继承的父进程是已退出的代理而非 Craftools，任务管理器不再把它并入 Craftools 分组。代理分支在 `main` 最前端、日志/单实例/界面初始化之前处理，不影响普通启动；`open_url` 复用同一路径。
- **方案（品牌 Logo 与 Shell 图标）**：`IconCache` 内嵌 `assets/icons/craftools-*.png` 16–256 多分辨率帧，按 `size × dpi` 选最近帧解码为预乘 BGRA 绘制（`Ui::brand_logo`），替换启动器顶栏/空态、设置关于页及控件/样式示例的玻璃底 + Sparkles 占位；新增 `craftools-ui::shell_icon`（从旧模块移植）通过 `SHGetFileInfoW` + `SHGetImageList(SHIL_EXTRALARGE)` 提取 48px HICON 或打包应用清单徽标 PNG，回退 32px large icon；`IconCache` 按扩展名/路径缓存 Shell 位图（256 项 LRU），`LauncherRow.shell_icon` 携带文件/应用来源路径，绘制失败回退 SVG 字形。仅向已有 `windows` 依赖增加 Controls/Storage FileSystem/Packaging Appx 特性及 app 的 Storage FileSystem 特性，未引入新 crate。
- **方案（应用格子与关键词）**：原生启动器把 `RowKind::App` 条目固定提取到结果区顶部单排格子（`app_grid_columns` 按宽度取 8–10 列，默认 10 列；图标上名称下；`visible_item_order` 截断超额应用并保留全部非应用条目在下方列表；键盘导航/点击/双击复用原始条目下标），应用不再以列表行重复出现；`query_items` 中应用排在命令前；扫描开始菜单 `.lnk` 时用 `IShellLinkW` 解析目标路径，把目标文件名与父目录名并入应用搜索关键词（中文名「微信」因此可由目标 `Weixin.exe`/`Weixin` 命中）。
- **方案（截图工具条固定）**：`Overlay` 新增 `toolbar_fixed_origin`，`update_toolbar` 首次经 `toolbar_place_rect` 计算后锁定左上角；选区边缘/角拖拽的移动、抬起与捕获丢失路径不再改写 `sel_release` 或重排工具条，仅重绘选区；开始/完成新框选、取消过小选区与关闭浮层时清空锁定。
- **之前错在哪 / 现在为什么对**：曾把任务管理器「Craftools」进程组汇总误认为 Craftools 自身占用，实测组内 Craftools 行 83.6 MB、其余为已打开应用进程树；用代理断开进程树后新打开应用不再被合并统计。Shell 图标与品牌 PNG 在 D2D 迁移时被统一 SVG 图标表替代，本次恢复真实图标并用 48px 系统图像列表与预乘 BGRA 保证小尺寸清晰；应用格子在列表之上且超额应用不入列表，从根本上消除同名文件夹抢占应用首屏；工具条锁定实际像素原点，不再随选区边缘/鼠标移动漂移。
- **验证**：`cargo check --workspace --all-targets --offline`、`cargo clippy --workspace --all-targets --offline`（本次改动无新增告警）、`cargo test --workspace --offline` 421 通过、13 ignored（capture 真机冒烟 12 + 剪贴板 1）、0 失败；新增测试覆盖品牌帧解码与选帧、Shell 图标 LRU/预乘转换/真实快捷方式与 html 关联图标/打包别名、快捷方式目标关键词（含本机真实微信快捷方式，存在时运行）、应用格子单排上限与点击/键盘导航、工具条调整选区保持不动；调试版真实启动代理验证打开 Notepad 时父进程为已退出代理（随后已结束测试进程）；离屏启动器快照已查看顶栏品牌 Logo 正常显示。尚未人工验证：重启到新构建后在任务管理器观察进程组数值、真实启动器搜索结果/应用格子观感与多 DPI 下 48px 图标清晰度、真实截图拖拽选区时工具条不跳动（本次未运行 release 安装或 GUI 自动化）。

## ADR-057 局域网互传 M2：LocalSend 配置、生命周期、托盘与设置页接入

- **问题**：M1 已在独立分支提供 `craftools-drop` 能力层（LocalSend v2.2 兼容），但主分支既无该 crate，也没有配置字段、服务生命周期、托盘入口与设置界面，用户无法启用互传或处理接收确认；同时设置页长页面滚动时下半部分卡片会被整块裁掉（`Ui::scroll_area` 的裁剪矩形在滚动变换之后压栈，D2D 按当前变换换算裁剪区，导致可视裁剪区随滚动偏移上移）。本次把 LocalSend M2 接入当前 D2D 前端（未合并独立分支中的拼音搜索等无关提交）。
- **方案（依赖与能力层）**：引入 `crates/craftools-drop`（M1 协议层原样拷入），工作区成员增加 `craftools-drop`，并显式声明 `rcgen 0.13.2`（MIT OR Apache-2.0，配置 `default-features=false, features=["ring"]`）与 `rustls 0.23`（Apache-2.0/MIT/ISC，项目已由 `ureq` 传递引入，本次固定 `ring`/`std`/`tls12` 供互传 TLS 服务端/客户端复用）为 workspace 依赖；新增 `yasna` 仅由 rcgen 传递。评估：互传需要自签 ECDSA P-256 证书与 TLS 双向指纹 pin，复用纯 Rust `rcgen`+`rustls` 比直接调 Schannel 证书/服务端 API 更可控且无额外本地运行时，不引入 UI/WebView/管理员权限依赖，沿用交接文档 §7 的许可证筛选结论。
- **方案（配置与路径）**：`AppConfig` 新增 `drop_enabled`（默认 false）、`drop_device_name: Option<String>`、`drop_port`（默认 53317）、`drop_receive_dir: Option<String>`、`drop_require_confirm`（默认 true）、`drop_pin: Option<String>`、`drop_encryption`（默认 true），全部 `#[serde(default)]`、`CONFIG_VERSION` 保持 1，旧配置回退安全默认；`paths` 新增 `drop_data_dir()`（`data_dir/drop`）与 `default_drop_receive_dir()`（`%USERPROFILE%\Downloads\Craftools`）。应用侧 `drop.rs` 负责名称（未配置时取计算机名）、端口（0 归一为默认）、接收目录与 PIN 校验；PIN 仅允许 4–8 位数字或空串（空串视同未启用），非法 PIN 拒绝启动并提示，而不是静默降级关闭 PIN 保护。
- **方案（服务生命周期与事件泵）**：`CraftoolsApp` 持有 `DropState`（服务句柄、世代号、状态、快照、待确认请求、最近发送尝试、PIN 提示与最近结果）。`DropService::start` 与 `shutdown` 均放到后台控制线程：重启时先递增世代号并交出旧服务，旧服务在控制线程中 `shutdown()` 后再启动新服务；每条服务使用独立 mpsc，并派发转发线程把 `DropEvent` 包装为 `AppEvent::DropEvent` 唤醒主循环，`AppEvent::DropStarted` 携带后台启动结果；主线程忽略过期世代的事件与结果，过期服务在后台关闭。总开关、接收确认、加密即时保存并重启；名称/端口/接收目录/PIN 通过「保存并应用」或目录选择器校验后保存并重启，避免逐键或每次失焦就重启服务。退出时 `shutdown_drop_blocking` 在后台线程显式关闭并最多等待 1.2 秒，不阻塞退出也不留下监听端口。
- **方案（设置页与接收确认）**：`SettingsTab` 新增「局域网互传」（左栏 10 个分页，新增 `send` SVG 与 `IconSlot::SettingsNavDrop`/`ButtonSendText`）；页面包含总开关、状态行（Listening/PortInUse/Stopped/启动中/启动失败映射）、设备名/端口/接收目录/PIN/确认/加密配置与「保存并应用」，总开关关闭时隐藏设备与发送入口，服务启动中/端口占用/启动失败时展示说明并隐藏入口，不展示二维码/网页分享或 AirDrop 暗示。服务运行后展示附近设备（别名/型号类型/IP/协议/最近发现时间）、刷新按钮、每设备「发送文件…」、按 session 聚合的发送/接收进度与取消、401 后的 PIN 补输卡片、最近发送/接收结果与「打开所在文件夹」。收到 `IncomingRequest` 时切到该页并置前设置窗口，在窗口内用模态遮罩展示发送方/文件列表/大小/倒计时与整单「接受并保存 / 拒绝」（Esc 拒绝），不伪造逐文件选择；`SettingsBridge` 新增 `incoming_modal_active` 标志，待确认期间阻止失焦自动隐藏。结果文案只做纯文本截断；连接失败错误附加「请检查 Windows 防火墙是否允许专用网络」提示；发送失败 401 不自动重试（缺失 PIN 也计入接收端限流），只提示用户补输 PIN 后重新发起。
- **方案（托盘与通知）**：`TRAY_MENU_OPTIONAL_ACTIONS` 新增 `"drop"`（显示名「互传」，默认不勾选、不绑定全局热键），`TrayAwakeState` 新增 `drop_available`，仅当服务处于 Listening 时在托盘菜单展示；点击通过 `AppEvent::OpenDrop` 打开设置「局域网互传」页。接收完成时隐藏窗口发托盘气泡（带首个文件定位，点击仅定位不打开文件）并记录结果条，接收失败/发送失败仅在隐藏时气泡提示，完成结果仍写入页脚状态与结果面板。
- **之前错在哪 / 现在为什么对**：
  1. `Ui::scroll_area` 原顺序为先 `SetTransform(-offset)` 再 `PushAxisAlignedClip(viewport)`，D2D 在压栈时把视口裁剪矩形也按 -offset 平移，滚动越多可视区域越向上缩，长设置页（本次互传页）滚动后下方内容整块空白；改为先在当前变换下压栈裁剪、再设置滚动位移，并在离屏测试中增加滚动后内容区亮度跨度断言。
  2. 交接文档建议从 `snapshot().active_incoming` 重建确认框，但该字段在接受后（含 `require_confirm=false` 自动接收）直到传输结束前都保持存在；若据此弹框会误弹确认。改为仅由 `IncomingRequest` 事件建立待确认状态，在接受/拒绝/完成时清除；设备、进度与状态仍完全由快照重建。
  3. 401 重试只使用用户刚刚提交的 PIN 并产生新的 transfer_id，不在 UI 侧循环自动重试，避免触发接收端 60 秒 5 次的限流。
- **取舍与已知限制**：逐文件接受/拒绝、设备手动添加 IP、历史持久化、网页互传/二维码（M3）均未实现；刷新按钮的「刷新中…」仅短时提示（crate 暂无扫描完成事件/快照字段）；接收确认与 PIN 提示都在设置窗口内呈现，不新增独立通知窗口；不修改防火墙规则、不提权。
- **验证**：`cargo check --workspace --all-targets --offline`、`cargo check -p craftools-app --features render --all-targets --offline` 通过；`cargo test -p craftools-drop --offline` 24 + 9 通过；`cargo test --workspace --offline` 472 通过、13 ignored、0 失败（新增覆盖配置默认/旧配置回退/往返、PIN 与端口校验、drop options 构造、状态文案映射、进度聚合、错误/防火墙提示、设备信息映射、设置页互传页运行态与启动/端口冲突态深/浅离屏出图、滚动后内容不误裁剪、接收确认模态与 Esc 拒绝、托盘可选菜单顺序）；`cargo clippy -p craftools-drop --all-targets --offline` 零告警，`cargo clippy --workspace --all-targets --offline` 本次修改文件无新增告警（仅既有 icons/capture `chunks_exact`、capture 未初始化警告、core 既有测试字段重赋值与 app `record_ui` 自动解引用告警）；`cargo run -p craftools-drop --bin drop_selftest --offline` 5 项 PASS（回环发现、多文件中文名、PIN 401/成功、拒绝 403、等待确认取消）；离屏快照人工查看互传页深/浅运行态（顶部与滚动态）及接收确认模态，布局/截断/可滚性正常。尚未人工验证：Android/iPhone 官方 LocalSend 与真机局域网互发现和双向发送、接收确认/拒绝/超时、真实 PIN 401 补输、端口占用/防火墙弹窗、多网卡与刷新扫描、≥1 GiB 大文件进度、应用内托盘/文件对话框/目录选择全链路（未运行 GUI 自动化，未执行 `--release` 或安装包构建）。

> 后续调整见 ADR-058：用户可见名称统一为 LocalSend；托盘可选菜单不再要求服务先启用或处于 Listening，点击直接切换开启/关闭并显示绑定热键；新增 `drop` 全局热键动作。

## ADR-058 LocalSend 快捷开关与品牌统一、深浅主题玻璃统一与系统强调色跟随、Shell 图标异步提取

- **问题**：① 搜索 `weixin` 时若 Shell 图标提取（`SHGetFileInfoW`/`SHGetImageList`）遇到慢速图标处理器或系统图像列表争用，会在 UI 绘制线程同步阻塞整帧，启动器表现为卡死；② 原生 D2D 迁移后浅色主题未请求 Acrylic 模糊且不透明度高于深色、高光与描边更重，深浅观感不一致；③ 主题只跟随系统深浅色，未跟随 Windows 系统强调色；④ LocalSend 功能在界面与文档中仍叫「局域网互传」，托盘可选菜单项只有服务已 Listening 才显示、点击只能打开设置页，且没有全局快捷开关。
- **方案（Shell 图标异步化）**：`craftools-ui::shell_icon` 新增进程级单 STA 工作线程（`craftools-shell-icons`），通过 mpsc 队列承接 `request_shell_icon`，以 LRU 上限 256 缓存完成结果；`IconCache` 新增 `shell_pending`、`has_pending_shell_icons` 与 `poll_shell_icons`，绘制路径只查缓存并发起异步请求，首帧/未就绪/失败均回退 SVG 字形；四个原生窗口处理器实现 `WindowHandler::wants_repaint`（有挂起 Shell 图标即 true），在主循环中按需触发下一帧重绘消费结果，不再在 `paint` 内同步等待 Shell API。
- **方案（玻璃统一与系统强调色）**：`WindowHost::apply_dwm` 对深/浅主题都请求 `DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`（系统按 `DWMWA_USE_IMMERSIVE_DARK_MODE` 着色），并把 `material.rs` 深/浅液态玻璃主窗口、面板、悬浮层与控件调整为同一低不透明度层级（浅色大幅降低白底 alpha 与镜面高光/内发光，暗色略降主窗口与面板 alpha）。`craftools-core::system_theme` 新增 `read_system_accent_rgb`（读取 DWM `AccentColor` 的 Win32 COLORREF 低字节 R/中字节 G/高字节 B，失败回退 Explorer `AccentColorMenu`，并过滤 `[0,0,0]`）；应用主题监听每 700ms 同时读取深浅色与强调色，`ThemeSync` 新增 `accent: Option<[u8;3]>` 原子快照字段并跨线程传给所有原生窗口；`Palette::with_accent_rgb` 按深/浅主题夹取亮度后派生强调色渐变（色相 +16° 的次色）与对比度安全的文字色，`GlassSystem::with_accent` 用该强调色重算选中控件/开关/焦点色，读取失败保留品牌蓝调色板。
- **方案（LocalSend 改名与快捷开关）**：用户可见名称（设置分页/卡片/开关/提示、托盘标题与菜单项、通知、文件对话框、状态与日志）统一为 LocalSend；`HotkeyConfig` 新增 `drop: String`（`#[serde(default)]`，默认空串不抢组合键；`HOTKEY_ACTIONS` 扩为 11 项），`hotkey_event("drop") => AppEvent::ToggleDrop`。`TRAY_MENU_OPTIONAL_ACTIONS` 的 `drop` 显示名改为 LocalSend，移除 `drop_available`/Listening 门槛：`TrayAwakeState.drop_enabled` 仅控制 `MF_CHECKED`，选定后菜单项常驻并在绑定热键时以制表符列显示快捷键；点击或热键均调用 `toggle_drop_enabled` 翻转并持久化 `config.drop_enabled`、后台启停 `DropService`，窗口隐藏时托盘气泡反馈，不再打开设置页。
- **之前错在哪 / 现在为什么对**：曾把 Shell 图标提取视为毫秒级同步操作直接放在 `paint` 中，任一路径的慢速 Shell 图标处理器都会冻结整个启动器窗口；改由独立 STA 线程异步提取并以挂起结果驱动重绘，UI 线程的每帧耗时不再取决于 Shell 回调。浅色过去为 `DWMSBT_NONE` 且使用更高不透明度和更强高光，深色则叠了 Acrylic，两者透出与对比自然不一致；现在两侧共用同一模糊类型与低不透明度分级。强调色之前写死品牌蓝，现在系统强调色经只读注册表读取并同步所有窗口，固定深/浅色偏好下也能跟随强调色变化。LocalSend 的「先启用才能出现在托盘菜单」让快捷开关形成循环依赖，现已改为菜单常驻、状态勾选、点击/热键直接启停。
- **取舍与已知限制**：Shell 图标首帧显示 SVG 占位，后台就绪后自动替换，不再为等真实图标阻塞窗口；单 STA 串行满足 Shell 图像列表线程要求，极端慢图标处理器只会延迟该项替换而不阻塞 UI。系统强调色依赖读取当前用户 DWM/Explorer 注册表值，读取失败时回退品牌蓝；Windows 高对比度模式下的强调色不另行映射。LocalSend 全局热键默认不绑定，需在设置页「快捷键」录制；托盘菜单项仍需在「托盘右键菜单」分组勾选后才显示，不默认塞入所有用户菜单。
- **验证**：`cargo check --workspace --all-targets --offline`、`cargo check -p craftools-app --features render --all-targets --offline`、`cargo clippy --workspace --all-targets --offline`（仅既有告警）通过；`cargo test --workspace --offline` 481 通过、13 ignored、0 失败，新增/更新覆盖 Shell 图标后台延迟提取与下一帧消费（首帧 <900ms 且挂起、随后清空）、深浅玻璃同透明度层级与低高光、系统强调色派生/选中控件重着色/缺省回退品牌色、强调色跨线程快照读写、Win32 COLORREF 字节序与注册表读取稳定、`drop` 热键序列化往返/旧配置缺省空串、托盘可选 LocalSend 顺序与热键直通事件、设置导航 LocalSend 名称；离屏快照已人工查看设置页 LocalSend 深/浅态与外观页系统主题/强调色文案，布局截断正常。尚未人工验证：真实桌面恢复窗口的 Acrylic 模糊与深浅观感对比、系统设置切换强调色后各原生窗口实时变色、真实托盘右键点击 LocalSend 启停与勾选状态、绑定 `drop` 热键后的真实全局热键触发（未运行 GUI 自动化，未执行 `--release` 构建或安装测试；已运行的调试版/安装版进程未作干预）。

## ADR-059 内存回收、LocalSend 文字消息与紧凑界面、通知关闭模式与紧凑托盘菜单

> 后续调整见 ADR-060：接收模态改为按内容自适应高度并使用低不透明度主题着色玻璃，托盘菜单改用系统原生菜单字体，外观页新增背景不透明度与背景模糊滑块。

- **问题**：① 用户反馈启动约 14 MB、使用一段时间后膨胀到约 87 MB 且不回收；审计发现隐藏窗口长期保留各自 D3D11/D2D/DComp 设备、呈现目标与位图缓存，预览/视频图片缓存无字节上限，Shell/SVG 图标与文本格式缓存缺少清理入口。② LocalSend 收到内容时设置窗口仍以 980×680 原窗口叠加全屏深色遮罩，用户看到巨大的黑色背景窗口。③ 需要关闭全部系统通知的模式。④ LocalSend 文字消息此前按普通 `.txt` 文件走上传/确认，没有内联预览与复制。⑤ LocalSend 设置页/设备/传输卡片较松散，不符合轻量快捷观感。⑥ 托盘右键菜单需要保持内容不变但排版更紧凑。
- **方案（窗口与缓存内存生命周期）**：`WindowHost::hide()` 在 `ShowWindow(SW_HIDE)` 后调用 `WindowHandler::on_hidden` 并释放 `surface`/`gfx`，再次显示延迟重建；`GfxDevice::new` 用线程局部标记只调用一次 `CoInitializeEx`，避免反复重建累加 COM 引用。`ImageCache` 增加总像素字节预算 24 MiB 与 96 项双重 LRU 上限（单图超过预算则不缓存），`IconCache.bitmaps` 与已有 `shell` 位图缓存限 512/256 项 LRU；`UiState::clear_graphics_cache` 清理 DirectWrite 文本格式缓存。预览窗口在图片 id 切换、切到非图片内容或隐藏时清空图片/文本/Markdown 排版缓存；设置窗口离开视频编辑页或隐藏时清空视频位图；启动器/识别/设置/预览处理器在 `on_hidden` 清空图标与格式缓存。
- **方案（紧凑接收对话框与文字消息）**：设置窗口运行循环检测 `model.drop.incoming`，打开模态时保存原 `bounds_px` 并通过 `WindowHost::centered_bounds_px` 收缩到 `incoming_dialog_size`（文字消息 640×520，多文件 640×500，普通单文件 640×420），关闭后恢复原 bounds；模态改为窗口内嵌卡片，不再绘制全屏遮罩。协议层识别 LocalSend v2.2 文字消息：单个文件且 `preview` 为 ≤64 KiB 非空文本、MIME 为 `text/plain`（或空 MIME 的 `.txt`），接受后直接把文本写入接收目录（`.craftools-part` 原子发布，不覆盖同名文件）并对 `/prepare-upload` 返回 HTTP 204 让发送端跳过上传；`IncomingRequest::inline_text_preview`/`is_inline_text_message` 与 `DropEvent::IncomingFinished.inline_text` 把内容透传到应用与界面。模态显示可选滚动文字预览和「接收并复制」，普通文件保持原列表与「接受并保存」；结果卡片显示接收文本预览与「复制文字」，普通文本文件（≤64 KiB UTF-8 且无 NUL）接收后也读取预览供复制；文件类型用 `friendly_file_kind` 映射为文字/图片/音频/视频/PDF/压缩包/Office 等标签。
- **方案（通知关闭模式）**：`AppConfig` 新增 `notifications_enabled: bool`（`serde(default)` 默认 true，`CONFIG_VERSION` 不变，备份/损坏配置逻辑不变）；`CraftoolsApp::notify_tray_reveal` 作为唯一系统气泡出口在开关关闭时提前返回，截图/录屏/保持唤醒/LocalSend 等全部路径共用该闸门。设置页「外观」新增「系统通知」卡片和「关闭通知模式」复选框（`SettingsCommand::SetNotificationsEnabled` 即时写配置并更新状态栏）；错误提示框与界面内 Toast 不属于系统通知。
- **方案（紧凑界面与托盘菜单）**：LocalSend 页顶部卡片把状态徽标/指纹与总开关合并一行，设备名与端口同行、PIN 与接收确认同行、HTTPS 开关与关闭提示同行；设备行高 56→46、进度行高 54→46、圆角与间距收紧，所有控件 ID 与命令保持不变。托盘右键菜单内容、顺序、勾选、快捷键列与「保持唤醒」二级菜单完全不变，改用 `MF_OWNERDRAW` 自绘：`show_tray_menu` 创建菜单字体（微软雅黑 UI，12 DIP 按窗口 DPI 缩放）并把每项文案/快捷键宽度/勾选/子菜单标记存入线程局部 `Vec<Box<TrayMenuDrawItem>>`（Box 保证 Win32 菜单持有地址稳定），`wnd_proc` 处理 `WM_MEASUREITEM` 返回 24 DIP 行高与按文本测量的宽度，`WM_DRAWITEM` 用系统 `COLOR_MENU`/`COLOR_HIGHLIGHT` 配色与 GDI 绘制矢量勾选、快捷键右对齐列和子菜单箭头；菜单关闭后释放字体与自绘数据。
- **之前错在哪 / 现在为什么对**：① 以为隐藏窗口只停泊不占资源，实际 `surface`/`gfx` 与纹理一直留在进程内，首次唤起后图形设备常驻；现在隐藏即释放并在显示时重建，位图缓存有字段级预算和主动清理。② 模态复用了设置大窗口的绘制流程并盖一层深色遮罩，看起来像大黑窗；现在窗口本身收缩为贴合内容的紧凑对话框。③ 通知只有分散的 `TrayControl` 调用，没有总闸；现在集中在 `notify_tray_reveal`，不会漏掉新路径。④ 文字消息若按普通文件处理需要发送端上传正文，且协议规定发送端在 204 时跳过上传；现在接收端从 `preview` 取原文并返回 204，不依赖发送端再连接。⑤ 普通 Win32 菜单不暴露行高/内边距，改换字体或缩短文案会违反「内容不变」；自绘只改变度量与绘制，不改菜单项集合。⑥ 托盘菜单指针不能直接指向 `Vec<T>` 元素，因为构造过程中 Vec 扩容会移动地址；用 Box 固定地址并在菜单销毁后统一释放。
- **取舍与已知限制**：文字消息识别上限 64 KiB 与官方旧版预览上限一致，超过上限仍按普通文件下载接收；`preview` 被当作原始 UTF-8 而非 base64（官方图片预览为 base64，因此仅对单文件 text/plain 判定，不把图片预览误判为文字）；普通文字文件预览只读取 ≤64 KiB，不完整时显示省略提示，内联消息完整文本仍受 64 KiB 限制。通知关闭只屏蔽托盘气泡，不拦截错误消息框；Windows 原生菜单主题跟随系统菜单配色，不做暗色主题自定义重绘。界面改动为 L1 UI 布局，托盘菜单/配置为 L2；未修改 `docs/ARCHITECTURE.md` §3 的跨 crate 对外接口契约，仅新增 LocalSend 协议模型字段与设置命令，配置兼容旧版本。
- **验证**：`cargo check --workspace --all-targets --offline` 通过；`cargo test --workspace --offline` 492 通过、13 ignored、0 失败（含 0 失败的 `craftools-drop` 27 单元 + 9 loopback、`craftools-ui` 设置窗口 16、config 22、image 缓存字节上限、隐藏窗口释放 `gfx`、托盘菜单高度/宽度/快捷键拆分、文字消息协议 204 与通知配置往返）；`cargo clippy --workspace --all-targets --offline` 仅剩既有告警（本次修改文件无新增告警）；离屏快照人工查看 LocalSend 深/浅运行态、滚动后卡片与文字消息弹窗布局正常。尚未人工验证：真实桌面下隐藏/再唤起后的任务管理器内存回落曲线、真实 LocalSend 客户端互发文字消息与接收确认小窗、通知关闭模式在真实托盘气泡路径的实测、自绘托盘菜单在 100%/125%/150% DPI 与实际鼠标悬停/二级菜单展开下的观感、接收文字后剪贴板与「复制文字」按钮真机点击（未运行 GUI 自动化，未执行 `--release` 构建或安装测试）。

## ADR-060 接收模态背景块与托盘菜单字体修复、背景不透明度与模糊滑块

- **问题**：① 用户反馈接收文字消息时预览已出现，但小卡片外仍有一块明显的灰色圆角背景块；期望深/浅主题下都为「低不透明度的有色背景 + 低模糊」。② 托盘右键菜单自绘字体从系统菜单字体变成自定义微软雅黑 UI + ANTIALIASED_QUALITY，用户可见字体变样。③ 用户提出在设置「外观」里提供背景不透明度和模糊的手动滑块。
- **方案（接收模态）**：`incoming_dialog_size` 按内容估算高度（文字按预览换行行数，短消息约 640×289；文件按数量，上限约 460）；设置窗口有 `WM_GETMINMAXINFO` 的 760×520 最小跟踪限制，直接 `SetWindowPos` 会被系统夹回大窗而 D2D 呈现目标只画 640×289，剩余区域露出 DWM 背景形成大黑/灰块；现在模态打开时先 `WindowHost::set_min_size(0, 0)` 解除限制、再 `set_bounds_px`，随后把最小尺寸设为模态尺寸，关闭时先恢复 `MIN_WIDTH`/`MIN_HEIGHT` 再恢复原 bounds，内容高度变化时重新居中。卡片边距从 28 减至 10 并填满窗口，去掉旧的固定大窗背景。窗口与卡片材质改用 `modal_glass_spec`：深色窗口顶 34/底 50、卡片顶 62/底 86，浅色窗口顶 26/底 40、卡片顶 54/底 74，并混入主题强调色形成有色低不透明度玻璃；`modal_recessed_spec` 为预览/文件框提供着色凹槽；两者 alpha 都乘以 `glass_opacity_factor`，`modal_glass_spec` 再叠加 `glass_blur_veil` 当前模糊磨砂层，阴影改为低模糊 6/偏移 2。次要文字改用 `text_secondary` 保证浅色与深色下的可读性，不再绘制全屏遮罩。
- **方案（托盘菜单字体）**：`make_tray_menu_font(dpi)` 通过 `SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, ..., dpi)` 读取当前 DPI 下的 `lfMenuFont`，用 `CreateFontIndirectW` 创建系统原生菜单字体；该入口不可用时回退 `SystemParametersInfoW`，再回退 ClearType 质量的微软雅黑 UI（12 DIP）；不再使用 ANTIALIASED_QUALITY 自选字体。菜单项内容、顺序、高度与自绘逻辑不变。
- **方案（背景不透明度与模糊滑块）**：L3 配置新增 `background_opacity: u8`（默认 50）与 `background_blur: u8`（默认 60），均 `#[serde(default)]`，`CONFIG_VERSION` 不变；`Palette` 增加 `glass_opacity: u8`、`glass_blur: u8` 与 `with_glass_tuning(opacity)`/`with_glass_blur(blur)`：`glass_opacity_factor` 在 50 时返回 1.0，0 时 0.15，100 时 3.2，用支持放大 alpha 的自定义 `rescale` 仅调整背景材质（window/panel/floating/recessed）及配套 rim/specular/inner glow；模糊则用 `glass_blur_veil` 在 window/panel/floating/recessed 顶/底叠加冷色磨砂薄雾（深色冷灰蓝、浅色白雾，alpha 随 0–100 线性增强），不改变强调色和控件。`ThemeSnapshot`/`ThemeSync` 携带 opacity/blur 并经 `set_glass_tuning` 跨线程同步到各原生窗口。DWM 背景在 `WindowOptions.backdrop_blur` 和 `WindowHost::set_dwm(dark, backdrop, blur)` 中映射：0→`DWMSBT_NONE`，1–100 统一 `DWMSBT_TRANSIENTWINDOW`（Acrylic；失败回退 `DWMSBT_MAINWINDOW` Mica），避免 40% 阈值处两档跳变。设置页「外观」新增「背景外观」卡片与两个 `ui.slider`（「背景不透明度」0–100%，「背景模糊」0–100% 并显示关闭/轻/中/强），`SettingsCommand::SetBackgroundOpacity`/`SetBackgroundBlur` 实时更新配置、主题同步、写盘并显示状态栏提示。
- **之前错在哪 / 现在为什么对**：① 此前窗口虽然缩小到 640×520，但卡片只占中间一小块，其余窗口仍是较大的中性灰玻璃，看起来仍像多余背景块；现在窗口高度贴合内容且卡片填满窗口，整体就是低不透明度有色玻璃小窗。② 自绘菜单为了可控行高而创建了自定义字体与抗锯齿参数，改变了系统菜单观感；现在按 DPI 直接使用 Windows 原生 `lfMenuFont`，保留紧凑行高的同时恢复原字体。③ 背景材质此前写死低不透明度；第一次实现又把模糊映射到 1–39 Mica / 40–100 Acrylic，只在 40% 处可见跳档且低透明度时下方仍露出未被 D2D 覆盖的 DWM 背景（即用户看到的灰色块）。现在先解除设置页最小尺寸限制使窗口与呈现目标一致、DWM 1–100 统一 Acrylic 并用连续磨砂层体现百分比，两个滑块都能实时作用于全部原生窗口。
- **取舍与已知限制**：Windows DWM 不暴露连续模糊半径，1–100 的百分比通过叠加在 Acrylic 上的磨砂薄雾连续体现而非改变原生模糊半径（0 关闭原生模糊且不叠加磨砂）；Acrylic 失败时回退 Mica（不提供实时模糊但保留背景材质）。背景不透明度超过 50% 时 alpha 最高放大到 3.2 倍并在 255 处夹取，100% 在低 alpha 材质上仍可能透出少量背景；只缩放背景材质，不改变控件与文字透明度。配置字段新增与跨 crate 接口调整属于 L3；不涉及 `docs/ARCHITECTURE.md` §3 索引/更新器契约，旧配置通过默认值兼容。模态与滑块 UI 为 L1 布局，菜单字体/DWM 映射为 L2。
- **验证**：`cargo check --workspace --all-targets --offline` 通过；`cargo test --workspace --offline` 502 通过、13 ignored、0 失败（含 config 44、palette 连续模糊与不透明度测试、theme_sync 调参传递、`window` 真实隐藏窗口验证最小尺寸钳制与解除、`settings_window` 19 项覆盖紧凑模态/深浅着色玻璃/长文本高度/滑块交互、文字消息协议 204）；`cargo test -p craftools-drop --offline inline_text` 3 项通过模拟本地发送端检测文字消息、直接返回 204 且不上传、确认前后 HTTP 行为；离屏快照查看深/浅文字消息紧凑模态（640×289 级）、文件模态与外观页滑块布局。`cargo clippy --workspace --all-targets --offline` 仅剩既有 `record_ui.rs` 告警，本次修改文件无新增告警。尚未人工验证：真实桌面下系统菜单字体在 100%/125%/150% DPI 与二级菜单展开的观感、DWM Acrylic 实际模糊/磨砂层与滑块拖动时的真实窗口刷新手感、与真实 LocalSend 客户端互发文字消息的完整 GUI 接收确认（已安装进程占用单实例互斥量，未启动调试版做真机 GUI 模拟，未运行 GUI 自动化、`--release` 构建或安装测试）。

> 后续调整见 ADR-061：接收模态去掉外圈边框容器，DWM Acrylic 统一关闭，背景模糊改为 0–100 连续磨砂层；其中磨砂层方案随后被 ADR-062 的 WinRT HostBackdrop 实时背景模糊取代。


## ADR-061 接收模态去外框与背景模糊连续化

- **问题**：① 接收确认小窗外仍有一圈包住内容卡片的外窗玻璃边框容器；② 背景模糊滑块 0 为完全透明（自绘玻璃透出清晰桌面），1% 起启用 DWM Acrylic 后骤变为不透明磨砂，且不透明度滑块无法影响系统背板。
- **方案**：`draw_settings_window` 在模态打开时不再绘制整窗外玻璃，`draw_drop_incoming_modal` 让唯一内容卡片填满窗口并把原外窗+卡片叠加后的着色 alpha 合并到卡片（深色顶 88/底 119，浅色顶 75/底 102），去掉外圈边框与阴影；`WindowHost::apply_dwm` 统一写回 `DWMSBT_NONE` 并令 `backdrop_applied=false`，不再在 0 与 1 之间切换 Acrylic/Mica；`glass_blur_veil` 提高上限（深色 140、浅色 160 alpha）且保持 1% 起步微增，`Palette::with_glass_blur` 让 0–100 连续递进，100% 仍保留一定透色。
- **之前错在哪 / 现在为什么对**：DWM 系统背板材质自身不透明度不可调，任何 >0 的模糊都会让窗口由透明桌面突然变成不透明磨砂，且与外部不透明度滑块脱节；改用统一逐像素透明玻璃 + 按百分比叠加的磨砂层后，0 与 1% 平滑衔接，两个滑块共同作用于所有原生窗口。代价是不再获得系统级实时桌面模糊，模糊观感由磨砂层深浅连续模拟（Windows 未提供可调节半径与透明度的公开 DWM 模糊接口）。
- **验证**：`cargo test -p craftools-ui --offline` 全绿（含 settings_window 20 项）；新增 `glass_blur_tuning_rises_smoothly_from_zero_without_an_opaque_cliff`、`native_backdrop_is_disabled_at_every_blur_value_to_avoid_opacity_cliff`、`modal_blur_slider_moves_smoothly_from_zero_to_one_percent`；离屏快照检查深/浅文字消息模态只剩单张卡片无外圈边框。尚未人工验证：真实桌面上滑块拖动与窗口透明/磨砂观感（未运行 GUI 自动化）。

> 后续调整见 ADR-062：磨砂薄雾只让背景发白、未模糊被遮挡内容，改为窗口最底层 WinRT HostBackdrop 实时背景模糊。

## ADR-062 底层 WinRT HostBackdrop 实时背景模糊

- **问题**：ADR-061 关闭 DWM Acrylic 后改用 D2D 磨砂薄雾，模糊只让背景发白，被遮挡的桌面内容仍然清晰；用户要求模糊应作用在窗口最底层的透明背景层，深色默认黑灰、浅色默认灰白，且不透明度与模糊两个滑块都控制这一层，0→1% 不出现断崖。
- **方案**：`gfx::WindowSurface` 的呈现从旧 `IDCompositionDevice` 改为 WinRT `Windows.UI.Composition`（每线程 `CreateDispatcherQueueController(DQTYPE_THREAD_CURRENT, DQTAT_COM_NONE)` + `Compositor::new()` + `ICompositorDesktopInterop::CreateDesktopWindowTarget(hwnd, true)` + 相对尺寸 1×1 的 `ContainerVisual` 根节点）。合成树自底向上为：底层 `SpriteVisual`（`CreateHostBackdropBrush()`，`Opacity = backdrop_layer_opacity(opacity, blur)`）→ 由 `CreateCompositionSurfaceForSwapChain(&swapchain)` 承载的 D2D 内容层（着色玻璃 + 界面控件）。窗口设置 `DWMWA_USE_HOSTBACKDROPBRUSH=1`（失败时 `host_backdrop_supported=false`，底层模糊层保持 0 并退化为透明着色玻璃），DWM `DWMSBT_NONE` 保持关闭。`backdrop_layer_opacity(opacity, blur)` 用 `1-(1-blur/100)²` 连续显影实时模糊并乘以 `min(glass_opacity_factor(opacity), 1)`；D2D 保留原黑灰/灰白着色玻璃底板（深色 28,32,42→18,21,30、浅色 255,255,255→244,246,250），随不透明度偏好缩放，不再叠加任何磨砂白雾。`WindowOptions` 新增 `backdrop_opacity`，`WindowHost::set_dwm(dark, backdrop, opacity, blur)` 与启动器/设置/预览/识别四个原生窗口循环同步两个参数；`Palette::with_glass_blur` 仅记录偏好。
- **之前错在哪 / 现在为什么对**：DWM Acrylic 在 0→1% 产生不透明断崖且不接受自绘不透明度；关闭后仅叠加半透明白雾只是把内容洗白，没有真正模糊窗口背后像素。改为 WinRT HostBackdrop 后，底层直接采样并实时模糊窗口背后的桌面内容，视觉不透明度连续可调：0% 不显影、1% 极轻微、60% 明显模糊、100% 完全模糊；深/浅主题底板分别保持黑灰与灰白，不透明度同时控制底板厚度与底层显影，两个滑块的作用集中在同一背景层。
- **取舍与已知限制**：`HostBackdropBrush` 只提供固定半径的系统实时模糊，无法直接设置高斯半径；1–100% 通过模糊层与背后清晰内容的连续混合显影模拟（探针实测不透明度 0→1.0 时窗口区域相邻像素对比度 20.84→0.30），并非改变系统模糊半径。需要 Windows 10 1809+ 的 `Windows.UI.Composition` 桌面接口；`DWMWA_USE_HOSTBACKDROPBRUSH` 不可用的系统无实时模糊但窗口与着色底板仍正常显示。`windows` crate 新增 `System`、`Win32_System_WinRT`、`Win32_System_WinRT_Composition`、`UI_Composition`、`UI_Composition_Desktop` 特性（同一 crate，无新依赖包）。
- **验证**：`cargo test -p craftools-ui --offline --lib`（含新增 `backdrop_layer_opacity_follows_opacity_and_blur_preferences` 校验隐藏宿主底层视觉不透明度随选项与 `set_dwm(dark, backdrop, opacity, blur)` 更新）、`settings_window`（替换为 `modal_tint_stays_stable_when_blur_changes_because_real_blur_lives_in_host_layer`，校验 D2D 卡片不再随模糊变白）、`palette::backdrop_blur_layer_reveals_real_blur_gradually_without_opacity_cliff`、`native_backdrop_is_disabled_at_every_blur_value_to_avoid_opacity_cliff` 通过；真机短探针（`style_gallery --visible` 临时覆盖高对比棋盘背景并覆盖 0/1/60/100 模糊与 0/50/100 不透明度，截图确认实时模糊连续、深色黑灰/浅色灰白底色、圆角与 D2D 内容正常，随后已还原示例与清理临时文件）确认实际渲染链路。尚未人工验证：实际安装版中拖动设置页滑块时的连续手感、启动器/预览/识别窗口真实切换与隐藏后重建、Windows 10 1809–22H2 上的 HostBackdrop 兼容性（未运行完整 GUI 自动化或 `--release` 构建）。
