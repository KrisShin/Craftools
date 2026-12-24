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
- 预览：选中条目后右侧面板显示图片缩略图（按比例缩放）或文本前 64 KB；视频/其他显示基本信息 + Enter 用系统程序打开。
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
- 启动器增强：`app:` / `cmd:` / `bm:` / `content:` 前缀搜索与分类过滤、Tab/Space 切换预览面板；4 个全局热键可自定义并热重载、中文 IME 组合期防误触、托盘右键二级菜单。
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
