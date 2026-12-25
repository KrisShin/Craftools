# MVP 里程碑与并行开发分工

> 留档说明：§1–§5 为 MVP 阶段的并行分工与验收基线，§6–§7 为当时实测与修复记录；**当前实现以代码、测试与 `docs/ARCHITECTURE.md` / `docs/INDEX_FORMAT.md` / `README.md` 为准**，用户可见变更见 `docs/release-notes.md`。

## 1. 里程碑

| 里程碑 | 内容 | 状态 |
| :--- | :--- | :--- |
| M0 | 文档、独立仓库、workspace 骨架、接口契约 | 本次 |
| M1 | 五个功能 crate 并行实现（index / capture / record / packs / app） | 本次并行 |
| M2 | 主控集成、编译、修复、单元测试、真机冒烟 | 本次 |
| M3 | 打包脚本、示例组件包 manifest、更新器接线、git 提交 | 本次收尾 |
| M4（后续） | 录屏系统声音、OCR worker、滚动截屏、更多预览格式等（麦克风音轨已实现） | 部分完成 |

## 2. 并行开发分工（文件所有权互不重叠）

| 负责方 | 目录（只允许改自己目录内文件） | 任务 |
| :--- | :--- | :--- |
| 主控 | `Cargo.toml`、`crates/craftools-core/**`、`docs/**`、`README.md`、`scripts/**` | 文档、core、契约、集成、修复、提交 |
| Agent-index | `crates/craftools-index/**` | 索引构建/快照 mmap/查询引擎/RDCW 增量/启动对账/CLI/单测 |
| Agent-capture | `crates/craftools-capture/**` | 区域截图浮层、基础标注、剪贴板/保存 PNG、贴图窗口 |
| Agent-record | `crates/craftools-record/**` | WGC 或 GDI 采集 + Media Foundation SinkWriter H.264 → MP4 |
| Agent-packs | `crates/craftools-packs/**` | manifest、下载/本地导入、SHA-256、安装/卸载、内置清单 |
| Agent-app | `crates/craftools-app/**` | 托盘、全局热键、egui 启动器/设置/预览、接线各 crate |

规则：

- 每个 crate 只在自己的 `Cargo.toml` 中添加依赖（可使用 workspace 依赖，如 `anyhow = { workspace = true }`；workspace 中没有的库自行在 crate 内声明版本并固定）。
- 编译/测试时使用独立的 `CARGO_TARGET_DIR`（如 `target/agent-index`）避免并发争用。
- 统一使用 `windows` 0.58 系列（workspace 已声明基础 features，各 crate 按需追加 `features = [...]`）。
- 不改动其它 crate 与根 `Cargo.toml`；如确需新增 workspace 依赖，在交付说明里列出，由主控合入。
- 不复制任何上游 Tools3000 源码；注释和实现保持原创。

## 3. 各模块 MVP 验收标准

### 3.1 craftools-index

- `cargo test -p craftools-index` 通过；`craftools-index-cli build --root D:\WorkSpace --data <tmp>` 能生成 manifest + chunk；`search` 能命中中文名/英文名。
- 真机全盘（C:\ + D:\）默认排除下：首次构建完成时间与缓存体积接近预算（约 9–30 s，约 34 MiB 量级；使用 20 B 记录布局，允许 ±30% 误差）；热加载后查询首屏 < 16 ms（可用 `--bench` 输出）。
- 运行中新建/删除/改名文件 1 秒内可搜到。
- 不 panic、不请求管理员权限。

### 3.2 craftools-capture

- 调用 `start_region_capture` 显示全屏浮层，可框选区域；Esc 取消；完成后可复制到剪贴板（CF_DIB）并保存 PNG；工具条提供 矩形 / 箭头 / 文字 / 撤销 / 复制 / 保存 / 贴图 / 取消（文字可简化为单行弹入）。
- `pin_image_from_clipboard` 能把剪贴板图片以置顶无边框窗口显示，可拖动、滚轮缩放、Esc 或双击关闭、右键菜单可复制/保存/关闭。
- 不阻塞调用线程；多显示器/高 DPI 至少正确支持主显示器与缩放 100%/125%/150%。

### 3.3 craftools-record

- `Recorder::start` 后在后台采集并编码，`stop` 生成能被 Windows 播放器播放的 MP4（H.264）。
- 提供可运行的自测（生成 2 秒测试画面写出 MP4 并检查文件 > 10 KB）；优先 WGC + Media Foundation；如果 WGC 在 MVP 工时内风险过高，可先实现 GDI BitBlt 采集 + MF SinkWriter，并在说明中注明。
- 无音频；`audio_loopback = true` 时至少不报错或明确返回“MVP 不支持”。
- 录制中再次启动应返回错误而不是并发录制；停止后线程退出干净。

### 3.4 craftools-packs

- 内置 manifest 至少包含：`onnxruntime-cpu`（runtime）、`ppocr-mobile`（ocr-model）、`mi-gan-inpaint`（可选模型）三条示例定义（URL 可先用占位或本地文件示例）。
- 支持 http(s) 下载（ureq）与 `file://`/本地路径；进度回调；SHA-256 校验失败不安装；先解压/安装到临时目录再原子重命名到 `packs/<id>/<version>/`；写入 `packs/state.json` 记录已安装清单；卸载删除目录并更新 state。
- `install_from_file` 支持 zip 本地导入；单元测试用本地 zip 覆盖安装/校验失败/卸载流程。

### 3.5 craftools-app

- 启动后：单实例检查；托盘图标 + 右键菜单；注册 4 个全局热键；启动索引引擎并开始构建。
- `Alt+Space` 显示无边框置顶搜索窗（居中偏上），输入即时搜索；结果列表显示名称、所在目录、大小、修改时间；键盘操作完整；状态栏显示条目数/扫描进度/缓存大小；Esc 或失焦隐藏。
- 预览：选中条目后右侧面板显示图片缩略图（按比例缩放）或文本前 64 KB；视频显示首帧与元信息，PDF 渲染首页，Word/Excel/PowerPoint 优先系统缩略图或正文文本，ODF 提取正文，音频显示 ID3 标签/封面，ZIP 列出条目，其他类型尝试系统缩略图并保留「用系统程序打开」。
- 设置视图：索引根目录、排除规则开关与自定义规则、重建索引、保存目录、录屏帧率、组件包安装/卸载、快捷键列表、关于与检查更新。
- `F1` / `F3` / `F9` 分别调用 capture / pin / record crate 并正确处理返回错误（状态提示）。
- 中文界面（硬编码中文文案即可，MVP 不做 i18n）。

## 4. 构建与验证命令

```powershell
# 各 crate 独立检查（并行阶段）
cargo test -p craftools-index
cargo check -p craftools-capture
cargo check -p craftools-record
cargo test -p craftools-packs

# 集成
cargo build --workspace
cargo test --workspace
cargo build --release -p craftools-app
```

## 5. 已知风险与应对

| 风险 | 应对 |
| :--- | :--- |
| Media Foundation / WGC 的 Rust COM 调用复杂 | 允许 GDI BitBlt 采集兜底；先保证能生成有效 MP4 |
| egui 隐藏窗口与热键唤起的焦点问题 | 用 `ViewportCommand::Visible/Focus`；失败时退化为最小化/居中显示新窗口 |
| 中文输入法/字体在 egui 中显示为方块 | 启动时从 `C:\Windows\Fonts` 加载 `msyh.ttc`/`simhei.ttf` 到字体表 |
| 索引并发与 mmap 生命周期 | chunk 文件只读映射，替换前确保旧映射释放；delta 与快照分离 |
| 子代理并行修改冲突 | 严格按目录所有权与独立 `CARGO_TARGET_DIR` |

## 6. MVP 验证记录（2026-12-21）

- 工作区测试：`cargo test --workspace` 共 67 通过（core 2、index 6+11、capture 15 + 6 ignored、record 7、packs 24、app 2）。
- 构建：`cargo build --release -p craftools-app` → `Craftools.exe` 6,531,584 字节（6.23 MB）；`scripts/package-release.ps1 -Mirror` → `Output/Craftools-v0.1.0-win-x64.zip`（3,282,558 字节）+ `SHA256SUMS.txt`。
- 真机索引（C:\ + D:\，默认排除）：805,910 条（681,834 文件 / 124,076 目录），35 个 chunk，34.41 MiB；完整重建约 9 s；热加载 17–20 ms；查询首屏 3.7–6.0 ms。
- 启动后行为：重建结束（约 8 s）后空闲 CPU 以 0.00 单核秒/秒运行，私有内存稳定 ~196 MB，manifest 不再被重复改写。
- 修复记录：早期版本启动对账/监听阶段会把排除目录（`Cache`、`Code Cache`、`Temp` 等）内的变化误判为“未知目录”并整棵展开进 delta（实测一次误展开 3.3 万条并触发整块重扫与自改写），导致 CPU 100%、内存上涨、manifest 反复重写。现已：
  1. 在 watcher 入队与 `process_dirty_dir` 入口对“根以下路径”做排除规则检查（大小写不敏感，根路径本身的祖先目录不参与匹配）；
  2. 对账时跳过快照中保留下来的排除目录条目；
  3. 引擎自动把 `data_dir` 加入路径前缀排除，应用另将 `%LOCALAPPDATA%\Craftools` 整体排除；
  4. `stats.entries` 修正为同时扣除被 delta 覆盖的快照条目。
  回归测试：`excluded_dir_changes_ignored_without_delta_explosion`、`index_data_dir_inside_root_is_auto_excluded`。

## 7. 增量更新（2026-12-21 晚）

- 新增 `craftools-icons`：25 个自绘单色 SVG 图标 + `resvg`（无文本特性）光栅化；启动器/设置页按钮、小节标题、预览打开按钮、截图浮层工具条均接入图标（见 ADR-010）。
- 新增保持唤醒（ADR-009）：`craftools-core::awake` 工作线程调用 `SetThreadExecutionState`，模式（仅系统/系统+屏幕）与时长（无限期、30 分、1/2/4/8 小时）；设置页分区、状态栏绿色咖啡图标+倒计时、托盘菜单勾选开关；退出/到期自动恢复。
- 新增 `--settings` 启动参数（ADR-011）。
- 测试总数 72 通过（新增 craftools-icons 2、awake 2、util 时长格式 1 等）；Release `Craftools.exe` 7,215,104 字节（约 6.88 MB），空闲 CPU 0.00、私有内存稳定约 199 MB。
- 界面真机截图验证：启动器（搜索图标/设置按钮/关闭按钮）、设置页各小节与保持唤醒开关（开启后状态栏与设置页均显示保持唤醒中，日志记录开启/关闭）、截图工具条 8 个按钮图标均正常显示（egui 与 GDI AlphaBlend 两条渲染路径）。
- 仓库迁移：独立仓库已从 `D:\WorkSpace\Craftools\craftools` 迁移到 `D:\WorkSpace\Craftools` 根目录，旧 fork 克隆文件已清理（上游参考仍保留在 `D:\WorkSpace\Tools3000-reference`）；迁移后在新路径重新构建 Release 并运行全部 72 个测试通过。

## 8. 增量更新（2026-12-23，v0.1.0 tag 之后）

- 界面重构（见 `docs/release-notes.md`「未发布」）：命令面板式启动器、深/浅双主题、DWM 亚克力 + 液态玻璃高光、设置页左侧导航 + 分组卡片；内置 SVG 图标由 25 个扩充到 41 个。
- 启动器增强：`app:` / `cmd:` / `bm:` / `content:` 前缀搜索与分类过滤、Tab/Space 打开独立预览窗口；4 个全局热键可自定义并热重载、中文 IME 组合期防误触、托盘右键二级菜单。
- 打包：新增 NSIS 单用户安装包 `scripts/build-installer.ps1` + `scripts/installer.nsi`，生成 `Output\Craftools-v0.1.0-win-x64-setup.exe`。
- 健壮性：更新器强制按 zip 资产名校验 `SHA256SUMS.txt` 并在替换/启动失败时回滚；索引落盘失败不吞错、重扫失败保留 delta、目录读取失败不误判空目录、watcher 出错重试；组件包切换保留旧版本备份并拒绝 zip-bomb；GDI 对象遵循 `HGDI_ERROR` 契约。
- 修复：设置页卡片使用 `ui.set_width(f32::INFINITY)` 导致外层 ScrollArea 内容宽度为无穷、滚动条布局算出 NaN，鼠标悬停时触发 egui `hit_test.rs` panic（Release 下 `panic = "abort"` 表现为闪退）；现改用 `ui.available_width()` 有限宽度并去掉进度条无限宽度。液态玻璃改为由 `CraftoolsApp::clear_color` 返回调色板 `glass_bg`（此前未覆盖 eframe 默认 70% 不透明明清屏色），并降低液态玻璃底色/卡片不透明度。
- 界面重设计（本轮）：主窗口圆角（`SetWindowRgn` + 14px 圆角区域，尺寸变化时同步）；液态玻璃改为透明清屏 + `theme::paint_window_glass` 绘制圆角玻璃底板（顶部镜面高光/斜向反光条/外缘亮线/内缘折射柔光），`普通毛玻璃` 作为兜底（关闭液态玻璃或 `DWMWA_SYSTEMBACKDROP_TYPE` 不可用时自动启用）；修复设置页横向布局内 `available_height` 偏小导致的底部空白条（进入横向布局前取中央面板尺寸）；`theme::badge` 改为按文字 galley 实际宽度 + 全圆角绘制；修复托盘右键「设置」不弹窗（`winutil::show_main_window` / 托盘线程 `ShowWindow + SetForegroundWindow`）；截图浮层新增 `craftools-capture::paint`（DIB 缓冲上的抗锯齿圆角/渐变/描边混合），工具条、选区框、四角手柄、尺寸胶囊、输入框与提示胶囊统一为深色圆角玻璃风格。
- 验证口径：`cargo test --workspace` 共 84 个测试通过（新增 `craftools-capture::paint` 3 个圆角绘制回归测试）、`cargo clippy --workspace --all-targets` 无 error（存在既有 f32 字面量回退告警）；craftools-capture 另有 6 个 `#[ignore]` 真机冒烟测试需显式 `--ignored` 运行。尚未人工验证项见 `README.md`「当前状态」。
- 本轮反馈修复（调试版真机验证）：托盘隐藏态气泡反馈、主窗口原生拖动、Microsoft Store 应用别名搜索与排序、提高玻璃不透明度、10 项全局动作快捷键自定义（修复 Win 修饰键误加）、截图圆形/自由画笔/Shift 直线/粗细滑动条+滚轮/标注再编辑与失焦锁定/区域录屏/Windows OCR、44 个内置图标。

## 9. 增量更新（2026-12-23 第二轮反馈）

- 录屏（ADR-019）：`F9` 或截图工具条「录屏」先进入选区标记并复用选区，3 秒倒计时（Esc 取消），选区边框按倒计时/录制/暂停切换琥珀/红/橙色，悬浮控制条支持停止、暂停/继续、麦克风与点击位置标记（无 waveIn 设备隐藏麦克风按钮）；`craftools-record` 新增麦克风 PCM→AAC 音轨、暂停与点击圆环叠加，编码器失败回退纯视频；调试版真机验证选区/倒计时/暂停/继续/点击开关/停止保存/截图选区复用/F9 停止/Esc 取消，本机 `waveInGetNumDevs=0` 故麦克风音轨分支未做硬件实测。
- 截图标注（ADR-020）：角手柄可拖动缩放（Alt 中心、Shift 等比，最小 8px），文字不显示手柄；`GetCursorInfo` 验证边框十字箭头、角手柄对角缩放、选区十字、选区外箭头均正确。
- 启动器（ADR-018）：Shell 文件/目录/应用图标与 Store 应用徽标提取（`FindPackagesByPackageFamily` + 清单资产）、保留上一次结果开关、快捷计算与快捷笔记（`notes.json`、`note:` 前缀与「笔记」分类、设置页管理）；托盘「保持唤醒」主菜单项显示当前选项。
- 验证：`cargo test --workspace` 全绿、`cargo clippy --workspace --all-targets` 无 error 且 craftools-app 无告警；调试版真机验证图标/计算/笔记/开关/选区缩放/录屏流程，并已按所有者要求重新打包安装。

## 10. 增量更新（2026-12-23 第三轮反馈）

- 窗口拖动（ADR-021）：`winutil::begin_window_drag` + 主循环每帧 `tick_window_drag` 按光标增量 `SetWindowPos`，不再进入阻塞重绘的系统模态移动循环；调试版实测顶栏拖动窗口位置从 850,430 连续跟随到 918,464。
- Shell 图标（ADR-021）：查询路径统一反斜杠修复开始菜单 `.lnk` 混合分隔符；文件优先按真实路径获取关联图标再回退扩展名；exe/lnk/ico 等按完整路径缓存；真壳层测试串行化避免并发共享图像列表图标干扰。
- 置顶笔记：`Note.pinned`（`#[serde(default)]`）、置顶优先排序、搜索框图钉保存当前输入、置顶笔记在 `note:`/「全部」/「笔记」中常显顶部、空状态可复制胶囊、结果行与设置页置顶切换/删除；修复 `app:`/`cmd:`/`bm:`/`note:` 前缀互斥过滤。
- 界面：设置页索引隐藏根目录，仅保留索引状态/重建索引/跳过搜索黑名单；快捷键列表固定行高垂直居中；暗色主题启用 `DWMWA_SYSTEMBACKDROP_TYPE=DWMSBT_TRANSIENTWINDOW` Acrylic 模糊并下调各层 alpha，浅色保持 `DWMSBT_NONE`。
- 验证：`cargo test --workspace` 130 通过 / 7 ignored、`cargo clippy --workspace --all-targets` 无 error 且 craftools-app 无告警；调试版真机验证暗色模糊与新透明度、窗口逐帧拖动、置顶笔记保存与结果顶部常显、空状态胶囊与底部按钮、真实应用/快捷方式图标、设置页索引与快捷键布局。

## 11. 增量更新（2026-12-23 第四轮反馈）

- 界面：顶栏与页脚更紧凑（字号、边距、按钮缩小）；页脚新增本程序工作集内存实时显示；搜索框右侧「+笔记」将当前输入保存为普通笔记（不清空、不置顶）。
- 配置与安装：保存配置同时写本地备份 `config.backup.json`，主配置缺失自动恢复、解析失败仍回退默认不覆盖；升级/覆盖安装与卸载保留 `config` 与 `notes.json`。
- 录屏（ADR-022）：控制条新增系统声音（WASAPI loopback，默认开，可静音/恢复）与暂停/麦克风独立开关，混为单 AAC 音轨；修复 UI 线程 STA 下 `CoInitializeEx(MTA)` 返回 `RPC_E_CHANGED_MODE` 被误判为不可用的问题。
- 录屏管理（ADR-022）：录制完成自动进入管理页，支持首帧/起点预览、起止裁剪、MP4/GIF 格式、导出画质、GIF 帧率 5–30 与排除音轨；`craftools-record::editor` 使用 Media Foundation SourceReader 解码重编码；单测覆盖探测/方向/裁剪导出 MP4/GIF/音轨保留与排除；调试版真机验证控制条默认系统声音开、停止后进入管理页、裁剪与导出 MP4/GIF 及排除音轨 MP4。
- 验证：`cargo test --workspace` 136 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error、craftools-app 无告警。

## 12. 增量更新（2026-12-23 第五轮反馈）

- 归类 A 界面/布局：设置页索引不展示根目录（已在上一轮完成并复核）；顶栏/页脚进一步收紧，页脚始终显示内存占用；搜索框精确预留右侧按钮宽度，640 宽度下「+笔记」/图钉/清空完整显示。
- 归类 B 交互：重新唤起启动器清空旧输入并聚焦；中文 IME 组合与上屏保护窗口内吞掉 Enter，避免失焦与首项选中；截图复制后关闭面板。
- 归类 C 窗口/系统：托盘左键动作可配置（设置-快捷键，含 9 种动作，旧配置默认启动器）；主窗口无边框工具窗口样式 + 禁用 DWM 过渡 + 原生隐藏/显示，消除收起闪现；PowerShell/cmd/Anaconda 图标回归测试。
- 验证：`cargo test --workspace` 139 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error、craftools-app/craftools-record 无告警；调试版真机验证紧凑顶栏/页脚与内存、640 宽搜索栏按钮完整、真实 cmd/PowerShell/Anaconda 图标、托盘消息模拟左键打开设置页、重新唤起清空输入、截图复制关闭面板并写入剪贴板、窗口无边框样式与隐藏/唤起。中文 IME Enter、收起闪现瞬间、托盘真实鼠标点击尚未人工逐项确认。

## 13. 增量更新（2026-12-24 第六轮反馈）

- 修复首次启动只显示空白灰色半透明窗口 / 闪现：首帧通过主窗口子类化拦截 eframe/winit 的强制显示（`SWP_SHOWWINDOW` / `WS_VISIBLE`），并先用屏幕外停放作兜底、首次唤起还原居中原位，同时发送 `Visible(false)` 同步 winit 状态；调试版 2ms 轮询启动全程未出现 `vis=True`，Alt+Space 唤起后位置恢复 850,430 且界面完整渲染，`--settings` 仍正常可见启动。
- 修复托盘右键「退出」缓慢且需重复触发：根因为退出时同步 `flush_delta` 重扫大顶层 chunk 耗时约 7.5 s；新增 `SearchEngine::shutdown_fast()` 丢弃内存 delta 并停止线程（下次启动对账恢复），退出流程等待托盘清理完成后直接退出；调试版实测单次触发（含热键脚本约 0.4 s）即结束进程并记录「Craftools 退出」。
- 验证：`cargo test --workspace` 140 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error、craftools-app/craftools-index 无告警；新增测试 `shutdown_fast_discards_pending_delta_and_next_start_reconcile_recovers_it`。托盘右键菜单的真实鼠标点击尚未人工验证（与退出热键共用 `AppEvent::Quit`）。

## 14. 增量更新（2026-12-24 第七轮 UI 反馈）

- 设置页「索引状态」卡片重新设计：状态徽章与右上「重建索引」按钮整合标题行；四列嵌入玻璃指标瓦片显示千分位条目/文件/目录与缓存体积；跳过排除项徽章与说明合并底部提示行；排除规则滚动区改为 160px 完整显示 5 行。
- 玻璃边框抗锯齿：自定义渐变底板与方向性亮边按圆角半径自适应加密圆弧采样（8–32 段/角）并增加 0.85px 透明羽化环；修复卡片、按钮、输入框、复选框、徽章等圆角边框锯齿。
- 验证：`cargo test --workspace` 143 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error、craftools-app/craftools-index 无告警；新增 `count_format_groups_thousands_with_commas`、`rounded_perimeter_uses_dense_segments_for_smooth_corners`、`glass_shapes_include_transparent_feather_fringe_for_antialiasing`。调试版暗色设置页真机截图确认新卡片与平滑边框；浅色主题与其他页面边框观感尚未逐页人工查看（离屏视觉回归覆盖）。

## 15. 增量更新（2026-12-24 第八轮反馈）

- 主界面顶栏与设置页侧栏 logo 缩小（17px / 23px 底座，图标 10px / 13px）。
- 设置页截图/录屏保存目录输入框右侧新增文件夹选择按钮，基于 `IFileOpenDialog(FOS_PICKFOLDERS)`，选定后写回并即时保存配置。
- 截图浮层支持 `Ctrl+C` 直接复制当前选区（含标注）到剪贴板并关闭浮层，与工具条「复制」共用 `copy_selection_and_close`。
- 截图新增窗口感知：枚举可见非壳层顶层窗口（DWM 扩展边界），光标悬停高亮所在窗口，单击选中整窗，拖动框选端点吸附附近窗口边缘。
- 验证：`cargo test --workspace` 149 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error；新增 `topmost_window_containing_point_is_picked_from_enumeration_order`、`zero_sized_windows_are_never_picked`、`snap_point_moves_to_nearest_window_edge_within_threshold_only`、`shell_classes_are_excluded_but_regular_app_windows_are_kept`、`overlay_window_rect_translates_to_client_coordinates_and_clamps_to_screen`、`picker_start_falls_back_to_default_only_when_configured_path_is_blank`。调试版真机已验证：设置页路径选择对话框打开并选定临时目录后输入框与配置更新（验证后恢复原配置）、Notepad 整窗悬停高亮/单击选中 1910×1018/Ctrl+C 复制并退出；拖动边缘吸附、浅色主题、多显示器/高 DPI 尚未人工验证。

## 16. 增量更新（2026-12-24 第九轮：更名 Craftools 与品牌）

- 全局更名：crate 包/目录统一为 `craftools-*`，二进制与安装器/脚本/文档统一为 `Craftools`；索引 chunk MAGIC 改为 `CRFTCHK1`（8 字节），旧索引缓存自动重建；旧版 `%LOCALAPPDATA%\Tools10` 首次启动自动迁移到 `%LOCALAPPDATA%\Craftools`（新目录含用户数据不覆盖、仅零散文件时补齐缺失项，含 3 个单测）。
- 品牌与图标：接入 TopUtils 品牌，窗口标题/托盘/通知/顶栏显示 `Craftools · TopUtils`，关于页展示品牌图标、`TopUtils · 顶尖工具` 与官网链接；新 logo 生成 16–1024 多分辨率 PNG 与 9 帧 ICO（带 TopUtils 右下角标）；`build.rs` 调用 Windows SDK `rc.exe` 嵌入图标资源（ID 1）与 VERSIONINFO，窗口/任务栏/托盘共用，界面内嵌 64px 品牌图标；不新增依赖。
- 验证：`cargo test --workspace` 152 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error；调试版 exe 资源与版本信息已核对。

## 17. 增量更新（2026-12-24 第十轮：启动器标识与截图交互细化）

- 启动器：空状态中心改为品牌 logo（保留柔和底光），搜索框左侧改为无底色搜索图标；`IconCache::brand_logo` 从内嵌 16–256 多分辨率帧按物理显示像素选择最接近帧，顶栏 17px 不再缩小高分辨率图导致发糊。
- 截图颜色：最近使用颜色由 5 个固定色改为 3 个（去重、最新在前），右侧新增含纯黑到纯白全色相色带滑块，拖动实时选色并作用于选中标注；新增 `Icon::Redo`（图标库 45 个）。
- 截图历史与快捷键：撤销/重做历史覆盖绘制、删除、移动/缩放、改色/改粗细、文字编辑；工具条新增重做按钮，撤销/重做空栈时禁用；`Esc` 联动取消（文字编辑态先取消编辑），有选区时 `Enter` / `Ctrl+C` 联动复制并退出。
- 紧凑工具条：按钮仅显示居中图标，悬停弹出名称与快捷键提示，提示区域与工具条一同失效重绘。
- 验证：`cargo test --workspace` 156 通过（7 ignored），`cargo clippy --workspace --all-targets` 无 error；调试版真机验证空状态 logo、搜索图标、紧凑工具条、提示、绘制→撤销→重做、色带与最近颜色、`Ctrl+C`/`Enter` 复制关闭及剪贴板尺寸，验证后恢复剪贴板并清理临时进程/脚本/截图；多显示器/高 DPI 缩放下的提示位置尚未人工验证。

## 18. 增量更新（2026-12-24 第十一轮：工具栏可读性与视频编辑集成）

- 截图工具条：UI 字号提高并使用粗体/特粗体（线宽数值/选区尺寸/提示），悬停提示按新字体测量宽度；按钮高度与横向内边距收紧，工具条更紧凑。
- 视频编辑：移除独立 `View::RecordManager`，在设置左侧菜单新增「视频编辑」页并复用原录屏管理编辑器（改为适配设置宽度的单列预览与导出卡片）；录屏完成自动进入该页，「截图与录屏」保留「最近一次录屏编辑」入口。
- 主动上传：新增系统文件对话框选择本地视频（按常见视频扩展名过滤），探测成功后加载预览与导出设置，失败保留原视频并报错；支持从当前视频目录或录屏目录开始浏览。
- 验证：`cargo test --workspace` 156 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error；调试版真机验证工具条字重/间距、设置视频编辑空态、文件对话框过滤与合成 MP4 载入预览/元信息/导出设置；高 DPI 下布局与非法文件错误提示尚未人工验证。

## 19. 增量更新（2026-12-24 第十二轮：页脚无背景与截图工具条提示状态）

- 主界面底部状态栏去掉独立玻璃背景、边框与阴影，直接固定在窗口最外层容器底部。
- 截图工具条：UI 字号 12→14px，普通 UI 粗体、提示特粗体；气泡高度至少 28px；图标 13→15px；复制改绿色对勾、取消改红色叉号且悬停保持红叉；普通/禁用前景提亮。
- 悬停提示状态机：首次悬停 1 秒激活并显示；激活后所有按钮悬停立即可见；离开所有按钮 3 秒退出激活，需重新悬停 1 秒；点击/拖动仅隐藏当前提示不清除激活，布局重建/关闭/新选区重置两条定时器。
- 验证：`cargo test --workspace` 156 通过（7 ignored），`cargo check`/`cargo clippy --workspace --all-targets` 无 error；调试版 `PrintWindow` 截图确认 footer 无独立背景并直接固定在最外层容器底部。截图浮层改动因会话锁屏未能人工截图验证。

## 20. 增量更新（2026-12-24 第十三轮：外观入口收敛、录屏光标与视频编辑预览/快捷剪辑）

- 外观主题：从 `ui_capture_settings` 移除外观主题卡片与 `theme_action` 传递，仅保留顶部快捷主题切换按钮。
- 录屏控制条光标：`record_ui` 窗口类注册 `IDC_ARROW` 光标并在控制条 `WM_SETCURSOR` 显式设置标准箭头，修复分层窗口继承忙光标（转圈）的问题。
- 视频编辑预览与快捷剪辑：`RecordManagerState` 增加异步预览帧队列与播放状态（播放/暂停、按 `stable_dt` 在裁剪区间循环、后台线程调用 `extract_frame` 抽帧）；预览图下方新增 10 格缩略图条（后台线程采样生成 `ColorImage` 并缓存纹理，`cover_uv` 居中裁切），两端手柄可拖动修改 `trim_start`/`trim_end`，拖动缩略图可预览对应帧；移除导出卡片中的「裁剪范围」起止滑杆，仅保留导出时长显示。
- 缩略图方向修复：`editor::normalize_bgra` 在负 stride 且无行填充时也逐行翻转（此前 `abs_stride == row_bytes` 提前返回导致自下而上视频帧缩略图上下颠倒）；新增 `negative_stride_bottom_up_frame_is_flipped_even_without_row_padding` 测试。
- 验证：`cargo test --workspace` 157 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警）；调试版真机验证移除主题卡片、合成 MP4 载入预览与 10 格缩略图、播放预览推进时间轴/画面、左手柄裁剪更新预览与导出时长、无裁剪范围滑杆；实际 F9 录屏控制条悬停光标为系统箭头（`GetCursorInfo` 句柄与 `IDC_ARROW` 一致），停止后自动进入视频编辑并显示预览/缩略图。高 DPI 与超长视频缩略图生成等待尚未人工验证。

## 21. 增量更新（2026-12-24 第十四轮：常用文件快捷预览扩展与视频行跨距花屏修复）

- 快捷预览扩展：`PreviewState` 对图片/文本继续同步读取，视频首帧、PDF 首页、Office/ODF 文档、音频标签/封面、ZIP 目录与 Shell 缩略图交给后台线程（`preview_heavy`）并通过 channel 回传，过期结果按 (路径, 修改时间) 丢弃，纹理按递增序号创建；新增 5 个文档/截断文本解析单测。
- 外部能力与依赖：PDF 使用系统 `Windows.Data.Pdf`（启用既有的 `windows` crate 的 `Foundation`/`Storage`/`Storage_Streams`/`Data`/`Data_Pdf` feature），Shell 缩略图使用 `IShellItemImageFactory(SIIGBF_THUMBNAILONLY)`；OOXML/ZIP 读取复用工作区已有的 `zip` 直接声明到 app（无新增 crate、无二进制体积增量）。
- 视频行跨距修复：`editor::normalize_bgra` 在缓冲长度可被高度整除且推算跨距为 4 字节对齐、仅多出合理填充时优先采用缓冲长度推得的实际行跨距，修复 604×576 等宽度非 16 倍数视频因 `MF_MT_DEFAULT_STRIDE` 报告值与实际缓冲跨距不一致导致的斜纹花屏；新增 `padded_buffer_with_compact_reported_stride_is_unpacked_by_buffer_length` 单测。
- 验证：`cargo test --workspace` 163 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app` 无告警）；调试版隔离 `LOCALAPPDATA` 真机搜索并用 Tab 预览真实 PDF/DOCX/PPTX/ZIP/MP4/MP3 文件均正常，底部打开按钮不再被裁切；用户 604×576 原视频重新导出 MP4/GIF 后首帧画面正常。GIF 体积与 WebP 对比本轮仅作方案讨论，未改导出格式或编码实现。

## 22. 增量更新（2026-12-24 第十五轮：GIF 30 秒上限与差分压缩、笔记默认固定标签、系统打包应用发现）

- GIF 导出：`craftools-record` 新增 `GIF_MAX_DURATION_SECS=30`、`GIF_MAX_DIMENSION=1280` 与 `validate_export_options`，超过 30 秒的裁剪范围直接拒绝；视频编辑器在裁剪超过 30 秒且选中 GIF 时提示并禁用导出按钮。新增自研 `gif.rs`（GIF89a 写出、5-bit 直方图 median-cut 调色板、LZW 编码）：仅把相对上次输出画布变化像素的包围盒写成子矩形帧，静止帧合并延迟，调色板随画质分档 16/32/64/128/256 色，长边超过 1280 等比缩小。用户 604×576、约 13.5 秒录屏导出 GIF 由约 38.6 MB 降至 832,826 字节，独立解码抽检 46 帧、平均通道差约 1.8/255。
- 笔记：`Note` 新增 `pin_explicit`，旧版 `notes.json` 首次加载统一迁移为默认置顶并写回，用户点击解除固定后持久化为 `pinned:false` 不再被自动置顶；搜索框与分类标签下方新增固定笔记标签条，点击标签即解除固定；「笔记」分类在搜索框为空时列出全部笔记（固定优先）；空查询刷新路径同步更新。
- 应用发现：`load_app_entries` 通过 Shell COM 枚举 `AppsFolder` 打包应用，以本地化名称展示（便笺、终端等）并附带 `AppEntry.keywords` 中英文别名；`aumid:` 路径由 `IApplicationActivationManager` 启动（回退 `explorer.exe shell:AppsFolder\<AUMID>`）；图标通过包族名定位包目录并修正只有 `targetsize`/`scale` 变体时的徽标选择。`wt.exe` 等镜像执行别名与打包条目合并去重。
- 验证：`cargo test --workspace` 174 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（`craftools-app`、`craftools-record` 无告警）；调试版隔离 `LOCALAPPDATA` 验证旧笔记迁移与点击解除固定持久化、笔记分类空查询展示全部（固定优先）、搜索 `sticky`/`terminal` 分别显示「便笺」/「终端」与图标、双击「便笺」成功启动 `Microsoft.Notes`；验证后恢复已安装版本并清理隔离目录与临时文件。尚未人工验证：GIF 超过 30 秒禁用态的界面视觉走查与真实中文输入法键入搜索词。

## 23. 增量更新（2026-12-24 第十六轮：截图选区误退出、视频对齐填充行花屏与时间指针、笔记高亮与详细描述）

- 截图：定位到选区抬起后外部自动化注入的 0 扫描码 Ctrl+C 被当作真实复制快捷键导致浮层关闭；`on_key_down` 接入扫描码并在选区完成后 1.5 秒保护窗内忽略 0 扫描码的 Ctrl+C/Enter，真实键盘快捷键保持复制并退出；新增过滤单测与独立浮层探针验证。
- 视频编辑：`sample_to_bgra` 优先用 `IMF2DBuffer::Lock2D` 获取真实 pitch，`normalize_bgra` 回退搜索可整除缓冲长度且带对齐填充行的跨距，修复 770×442（实际 784×448、跨距 3136）录屏预览/缩略图/导出斜纹花屏；缩略图条新增琥珀色当前时间指针与顶部滑块，随播放/拖动同步移动；新增对齐填充行跨距与时间轴映射单测。
- 笔记：固定笔记标签改为强调高亮并移除「固定笔记（点击解除）」文字；`Note` 新增可选 `description`（旧 JSON 兼容），设置页快捷笔记行支持多行描述编辑/保存，描述参与搜索并显示在结果行与标签悬停提示。
- 验证：`cargo test --workspace` 178 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；调试版隔离 `LOCALAPPDATA` 真机验证探针选区不再自动退出、770×442 真实录屏预览与缩略图正常且播放时时间指针移动、固定标签高亮无旧文案、描述编辑保存写入 notes.json；验证后恢复已安装版本并清理全部临时文件。尚未人工验证：多显示器/高 DPI 下时间指针与手柄层次、浅色主题对比度。

## 24. 增量更新（2026-12-24 第十七轮：标注误退出、导出体积、多视频拼接与搜索结果悬停）

- 截图：保护窗扩展到任意鼠标释放（框选、绘制/移动/缩放标注、拖动滑条）后的 1.5 秒，忽略外部注入的无扫描码 `Ctrl+C`/`Enter`；独立探针确认选区后拖拽绘制标注不再退出浮层。
- 视频导出体积：MP4 导出按源视频实际码率估算（多片段合计）并以 85% 设目标码率上限，画质档位按上限夹取，避免裁剪后重编码体积膨胀；真实 770×442 录屏 4.93 秒裁剪导出由质量 100 时约 1.55 MB 降至 1.08 MB（小于 1.28 MB 原视频）。
- 多视频拼接：`craftools-record` 新增 `export_recording_clips` 支持按顺序拼接多片段并统一画幅/帧率（等比缩放补黑边），音轨自动转换采样率/声道并为无音轨片段补静音，GIF 同样支持拼接并沿用 30 秒限制；`RecordManagerState` 改为多片段列表，系统文件对话框支持多选、可继续添加/上移/下移/移除，全局时间轴定位预览与缩略图。
- 搜索结果列表：`row_hover_active` 用整行矩形包含判断避免指针移到行尾子按钮时父行失去 hover 导致按钮闪烁抽动，并新增 egui 真实布局回归测试。
- 验证：`cargo test --workspace` 186 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（新增代码无告警）；调试版/探针验证标注不再误退出与导出体积回退修复，并清理全部临时探针示例与临时文件。尚未人工验证：多选对话框、拼接列表按钮、不同分辨率视频拼接的实际界面观感及搜索结果列表鼠标划过的桌面走查。

## 25. 增量更新（2026-12-24 第十八轮：搜索悬停与置顶笔记、视频时间轴重做、批注抗锯齿与笔记编辑）

- 搜索：置顶笔记不再无条件插入普通搜索首项，仅作为搜索框下方固定标签并在关键词匹配时参与候选；结果行悬停增加 45ms 停留 / 90ms 离开防抖，只在固定行高矩形内做底色渐变高亮（不扩张、不改高度），操作区淡入，鼠标滑动不再抽动。
- 视频编辑：移除「拼接片段」列表，改为时间轴内拖动片段顶部点阵手柄换序（黄/绿交替边框区分）；每段两端手柄独立裁剪头尾；播放指针处「剪断」拆分为两段；`craftools-record` 新增 `export_recording_segments` 按各段独立源范围裁剪后拼接导出（音频同步与源码率上限保持）。
- 截图批注：矩形/椭圆/箭头/自由画笔改由 `Canvas` SDF 抗锯齿绘制（浮层与导出一致），文本仍用 GDI；箭头三角形随线宽相对默认 4px 逻辑线宽等比缩放，不再只加粗杆部。
- 笔记：新建默认置顶；搜索结果行「编辑」直接在搜索面板内展开正文 + 详细内容编辑器（`Ctrl+Enter` 保存、`Esc` 取消，不跳转设置页），保存即时刷新搜索并在写盘失败时回滚；设置页「快捷笔记」保留同样字段的编辑。
- 保持唤醒：托盘二级菜单与设置页共用时长选项（30/60/120/240/300/480 分钟与永久）；唤醒状态乐观同步并在设置页/托盘/热键变更后立即刷新托盘菜单标题与勾选（修复永久模式无勾选与缺项）；开启时持久化当前模式与时长。
- 验证：`cargo test --workspace` 199 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（新增代码无告警）；暂无本轮 GUI 真机走查，尚未人工验证搜索结果固定高度悬停高亮、视频时间轴手柄拖拽换序/裁剪/剪断与导出、批注抗锯齿/粗箭头效果、搜索面板内嵌笔记编辑流程及托盘保持唤醒状态同步。

## 26. 增量更新（2026-12-24 第十九轮：紧凑笔记编辑、唤醒时长直接开启与可配置、静态悬停、画笔预览圆）

- 笔记内嵌编辑：`ui_note_editor_panel` 去掉内层玻璃卡片与整高最小高度，收紧标题行/字段间距与输入行数（正文 2 行、详细内容 3 行），仍支持 `Ctrl+Enter` 保存与 `Esc` 取消。
- 搜索悬停：移除 `ui_results` 行高亮与操作区的 `animate_bool_with_time` 动画、玻璃外投影及透明度淡入，改为固定行矩形（`rect.shrink2(1.0, 1.0)`）内静态底色与静态强调条/图标底块；保留 45ms/90ms 防抖。
- 保持唤醒直开：`set_awake_duration(Some(m))` 通过 `resolve_awake_start_mode` 在配置为 `off` 时回退到设置页模式或默认 `SystemAndDisplay`，立即开启并同步 `settings`、托盘快照与配置；`sync_settings_buffers` 与 `toggle_awake` 同样避免以 Off 作为开启模式；关闭时保留上次时长。
- 可配置托盘选项（L3 配置结构变更）：`AppConfig` 新增 `awake_options: Vec<AwakeOption>`（`#[serde(default = "default_awake_options")]`，默认 30/60/120/240/300/480 分钟全部启用；`AwakeOption` 缺 `enabled` 字段默认 true；`CONFIG_VERSION` 不变）；`TrayAwakeState.options` 驱动托盘二级菜单动态生成（固定保留「关闭」「永久」）；`awake_minutes_label` 支持天/小时/分钟组合；设置页可勾选启停、删除选项，并以「天/小时/分 + 添加」新增（校验非负整数、>0、≤10 年，重复项启用，新增后按分钟升序），变更即同步托盘并持久化；设置页时长下拉框使用已启用选项。
- 截图批注画笔预览：`Overlay.cursor` 跟踪光标并在 `on_mouse_move` 更新预览失效区；`paint_chrome` 在选区工具条之前调用 `paint_brush_preview`，仅对非文字批注工具、选区已建立且光标避开工具条/手柄/已有标注时显示；`paint_brush_cursor` 绘制半径 `stroke()/2` 的圆面，整圆填充当前画笔颜色并带按明暗选择的对比描边；粗细/颜色/工具变化时通过 `invalidate_brush_preview` 立即重绘，无需移动光标。
- 验证：`cargo test --workspace` 210 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；新增旧配置缺省 `tray_menu_items` 为空、选中项往返持久化和可选菜单项顺序过滤/未知 id 忽略测试。尚未人工验证：预览圆填满与滚轮/滑条实时刷新、托盘右键菜单宽度与固定项顺序、设置页复选框增删后托盘菜单即时变化（未运行 GUI 自动化）。

## 28. 增量更新（2026-12-24 第二十一轮：内存占用口径统一为专用工作集）

- 页脚与状态栏内存显示由总工作集（218.1 MB，含共享 DLL/驱动代码与索引 mmap）改为 `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` 专用工作集，与任务管理器「内存」列一致（真机实测 129.4 MB）；无该字段时回退总工作集。
- 重新规划优化项（按 129.4 MB 基准）：低风险项为预览纹理按显示尺寸降采样、截图浮层减少一份全屏缓冲、缩略图/Shell 图标缓存上限与旧 `.t10c` 清理；索引 CRC 校验延迟可降低总工作集与启动耗时但不直接降低任务管理器数字；替换 OpenGL 渲染后端需 L3 确认与探针，是唯一可能显著降低驱动私有内存（当前专用工作集中最大未知项）与 GPU 专用显存（86.2 MB）的方向；字体换小字号可省约 9.5 MB 但影响观感。
- 验证：`cargo test --workspace` 211 通过（7 ignored；新增 `reported_memory_is_private_working_set_not_total_working_set` 校验专用工作集 >0 且严格小于总工作集），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；尚未人工验证页脚在真机界面显示 129 MB 级数值（未运行 GUI 自动化）。

## 29. 增量更新（2026-12-24 第二十二轮：低风险内存优化第一版）

- 预览纹理上限 `preview::MAX_TEX_DIM` 2048 → 1024：图片、视频帧、PDF 与 BGRA 预览统一限制最长边，降低大图预览纹理/`ColorImage` 峰值（约 16.8 MB → 4.2 MB 量级）。
- 截图浮层删除预计算 `dark` 整屏缓冲，改为 `compose_back` 每帧用 `dim_screen_into` 从原图直接写入后台 DIB；全屏缓冲由 3 份减为 2 份（2560×1440 省约 14.1 MB，4K 约 33.2 MB）。
- Shell 图标缓存（256 项）与胶片条源视频缓存（32 源）加入 LRU 上限，`start_filmstrip` 清理不在时间轴上的源。
- `cleanup_chunks_dir` 清理遗留 `.t10c` 旧索引文件（约 33 MB 磁盘），保留 manifest 引用 chunk 与无关文件。
- 验证：`cargo test --workspace` 216 通过（7 ignored；新增 5 个测试），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；尚未人工验证截图浮层拖动帧率/压暗效果、1024 预览清晰度与真机内存数值（未运行 GUI 自动化）。

## 30. 增量更新（2026-12-24 第二十三轮：glow 探针结论与系统字体只读映射）

- 独立探针 `demo/glow_probe` 实测（专用工作集）：空白 eframe/glow 窗口 44.7 MB + GPU 专用显存 85.2 MB；加 `msyh.ttc` owned 后 82.9 MB；`simhei.ttf` owned 63.4 MB；`msyh.ttc` leaked/static 借用 67.3 MB；`msyh.ttc` 只读文件映射 45.2 MB（较 owned 省 37.7 MB，字体显示不变）。
- 根因：epaint 对 `FontData::from_owned` 走 `FontVec::try_from_vec_and_index(bytes.clone())`，运行期保留两份字体字节；改为 `map_font_static` 只读映射 + `FontData::from_static`（`FontRef` 借用），映射失败回退 `std::fs::read` + `Box::leak` 单份。`craftools-app` 为已有 windows crate 开启 `Win32_Security` feature（无新第三方依赖）。
- 验证：`cargo test --workspace` 217 通过（7 ignored；新增 `system_font_is_mapped_readonly_as_static_slice`），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；隔离实测新版调试版：冷启动隐藏 53.4 MB，复制真实数据 `--settings` 可见 74.2–78.1 MB（GPU 专用显存 85.2 MB 与基线一致），符合 78–80 MB 预期；测试进程与临时数据目录已清理。
