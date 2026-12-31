# Craftools

<img src="assets/icons/craftools-128.png" alt="Craftools" width="88" align="right" />

Rust + Win32/Direct2D 编写的 Windows 原生效率工具精简版：**秒搜、预览、截图/贴图、录屏**，截图文本识别优先使用组件包 PP-OCRv6（ONNX Runtime），未安装组件包时回退系统 Windows OCR。

> 本项目是从零独立实现的全新仓库（MIT 许可），不是 Tools3000 的 fork，也不包含其任何源码。设计上仅参考了同类工具（Everything / Snipaste / ShareX 等）的公开产品形态与我们在讨论中形成的决策。

Craftools 是 **TopUtils · 顶尖工具**（[https://toputils.top](https://toputils.top)）品牌旗下工具：应用标题、托盘与设置页「关于」均展示 `Craftools · TopUtils`，应用图标右下角带统一的 TopUtils 品牌角标。

## 品牌与图标

- 图标母版：仓库根目录 `logo.png`；应用图标（含 TopUtils 角标、透明留白与高 DPI 适配）位于 `assets/icons/`：
  - 多分辨率 PNG：`craftools-{16,20,24,32,40,48,64,128,256,512,1024}.png`；
  - Windows 图标：`assets/icons/craftools.ico`，内嵌 16/20/24/32/40/48/64/128/256 九档 PNG 帧；
  - TopUtils 品牌母版：`assets/brand/toputils-badge.png`、`assets/brand/toputils-mark.png`。
- 构建时 `crates/craftools-app/build.rs` 调用本机 Windows SDK `rc.exe` 将图标与版本信息（资源 ID 1）编入 `Craftools.exe`，运行时由 `winutil::app_icon` 加载并设置到窗口与系统托盘；界面顶栏与关于页使用内嵌 64px 图标。

## 文档

- [docs/README.md](docs/README.md) — 文档口径、索引与状态标记
- [AGENTS.md](AGENTS.md) — Agent 工作规范、改动分级与收尾流程
- [docs/DECISIONS.md](docs/DECISIONS.md) — 架构与产品决策记录（ADR）
- [docs/PRD.md](docs/PRD.md) — 需求说明、MVP 范围、快捷键、默认排除清单
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — 进程/线程模型、crate 划分与接口契约
- [docs/INDEX_FORMAT.md](docs/INDEX_FORMAT.md) — 搜索索引分块与二进制布局规范
- [docs/MVP.md](docs/MVP.md) — 里程碑、模块验收标准与实测记录（留档）
- [docs/release-notes.md](docs/release-notes.md) — 面向用户的版本发布日志
- [docs/STORE_LISTING.md](docs/STORE_LISTING.md) — Microsoft Store 上架文案、内置组件与许可证披露、权限与隐私说明、审核备注
- [tools/make_site_images/SKILL.md](tools/make_site_images/SKILL.md) — 界面截图与商店海报出图 skill（`--render` 离屏渲染全部界面，`render` feature 仅调试构建）

## 近期更新

> 只保留线上最新版与当前待发布版；完整历史见 [docs/release-notes.md](docs/release-notes.md)。

### 未发布

- 截图标注新增「马赛克」遮挡与「序号」标注：马赛克按方块取平均色遮挡隐私区域（可调格子大小），序号单击放置并自动递增编号、圆标大小随笔刷粗细缩放，两者均支持选中移动、缩放、改色/改大小、删除与撤销重做。
- 移除从未接入功能入口的 MI-GAN 图像修补组件包，设置页组件包列表只剩 ONNX Runtime 与 PP-OCRv6；商店版 MSIX 体积约 56 MB → 约 32 MB。
- 截图新增「取色」工具：9×9 放大镜跟随光标显示像素与色号，Shift 切换 `#RRGGBB` / `rgb(r, g, b)`（取色期间拦截 Shift 输入法中英文切换），按 C 或左键复制当前色号，右键/Esc 退出。
- 主界面「常用」行支持固定与拖拽排序：搜索结果右键「固定到常用」固定文件/文件夹/应用/命令/书签/笔记，快捷格子右上角悬浮图钉按钮切换固定，顺序持久化；「最近」行独立保留（固定后不消失）。
- 「常用」「最近」两行快捷格子全部支持拖拽排序与平滑换位动画：任意格子可拖动换位并保存顺序，常用行未固定补齐项只改顺序不改变固定状态，最近行新打开的条目置顶、已排好顺序不被后续打开打乱。
- 搜索结果右键菜单改为窗口内自绘深色圆角菜单（图标、分组分隔线、悬停高亮，风格贴近 Windows 深色菜单），提供打开/固定到常用/定位到文件/复制路径或复制，应用另支持官方通道卸载与管理员运行，文件/文件夹支持在此位置打开终端，脚本文件支持管理员运行与编辑；支持菜单键、Shift+F10、方向键/回车，Esc 仅关闭菜单；同时修复长路径压到大小列的问题。
- 搜索结果新增类型徽章（文件 / 文件夹 / 应用 / 命令 / 书签 / 笔记 / 计算），颜色与文字双重区分。
- 空查询首页布局重排：首页不再出现滚动条，快捷行更紧凑；欢迎区的 Logo、副标题、全部语法提示与快捷动作完整保留，按宽松/紧凑两档排版自适应（最小窗口高度 560）。
- 状态栏条目数最多显示四位数字或三位有效数字加小数点（如 774646 → `775k条目`、1145000 → `1.15M条目`）。

### v0.9.7 (2026-12-30)

- 启动器应用格子键盘导航：选中顶部应用格子时左右键切换应用（不移动搜索框光标），下键/PageDown 直接跳到下方列表首项；列表中上下/翻页只在结果间移动，从首项按上键回到上次选中的应用。
- 常用命中排序：实际打开/执行的搜索项累计次数，同类型结果中常用项排序上移；累计达 6 次的常用项在命中查询中排在置顶笔记与计算结果之后的最前位置。
- 空查询主界面新增「常用」「最近」两行快捷格子（固定宽度图标，单击打开，拉宽窗口同排显示更多条目）；设置页「启动器行为」可分别关闭两行（默认开启）。

## 目录结构

```
crates/
  craftools-core      配置、路径、日志、单实例、简单更新器、保持唤醒（SetThreadExecutionState）、开机自启
  craftools-icons     内置单色 SVG 图标集与 resvg 光栅化（craftools-ui / GDI 共用）
  craftools-index     无提权目录索引、分块快照 mmap、查询解析与 SIMD 扫描、RDCW 增量
  craftools-capture   区域截图/标注/复制保存/贴图窗口
  craftools-record    录屏（WGC/GDI + Media Foundation → MP4）
  craftools-packs     可选组件包管理（manifest/下载/校验/安装/卸载）
  craftools-drop      LocalSend 文件互传能力层（LocalSend v2.2 兼容：发现、HTTPS 指纹校验、发送/接收确认/PIN）
  craftools-ui        原生 Direct2D/DirectComposition 窗口宿主、即时模式控件与启动器/设置/预览/识别窗口绘制
  craftools-app       托盘、全局热键、应用状态机、预览数据源与各原生窗口桥（无 eframe/egui）
```

## 构建与运行

前置：Windows 10 1809+ / Windows 11 x64，Rust 1.85+（MSVC 工具链）。

```powershell
cargo build --release -p craftools-app
.\target\release\Craftools.exe
# 直接打开设置页：
.\target\release\Craftools.exe --settings
```

开发检查：

```powershell
cargo test --workspace
```

> **网络提示**：如果直连 crates.io 下载很慢或超时，可在 cargo 命令后、子命令前加上镜像覆写参数（本仓库开发环境即如此构建）：
> ```powershell
> cargo --config 'source.crates-io.replace-with="rsproxy-sparse"' --config 'source.rsproxy-sparse.registry="sparse+https://rsproxy.cn/index/"' build --release -p craftools-app
> ```
> 也可以把这两行 `[source.*]` 配置写入 `%USERPROFILE%\.cargo\config.toml` 或项目根 `.cargo\config.toml` 长期生效。

### 打包发布资产

```powershell
pwsh -NoProfile -File .\scripts\package-release.ps1
# 直连 crates.io 很慢时：
pwsh -NoProfile -File .\scripts\package-release.ps1 -Mirror
```

生成 `Output\Craftools-v0.9.7-win-x64.zip` 与 `Output\SHA256SUMS.txt`（更新器约定的资产名与校验文件）。
`-Mirror` 只对本次 cargo 命令生效，不写入任何配置文件。

### NSIS 安装包（单用户，无需管理员权限）

前置：NSIS 3.x（`makensis.exe` 在 PATH 或默认安装目录）。

```powershell
pwsh -NoProfile -File .\scripts\build-installer.ps1
# 已有最新 dist\Craftools.exe，跳过 cargo 构建：
pwsh -NoProfile -File .\scripts\build-installer.ps1 -SkipBuild
```

生成 `Output\Craftools-v0.9.7-win-x64-setup.exe`：默认安装到 `%LOCALAPPDATA%\Programs\Craftools`，创建开始菜单/桌面快捷方式与 HKCU 卸载项；卸载时始终保留用户配置与笔记（`config`、`notes.json`），索引/组件包/日志/更新缓存由确认框询问后清理。安装/卸载前会自动结束运行中的 `Craftools.exe`，安装完成后自动启动（静默安装 `/S` 同样生效）；支持 `/S` 静默安装与 `/S _?=<dir>` 静默卸载。

### MSI 安装包（单用户，无需管理员权限）

前置：WiX 7（脚本会调用 `wix.exe`，默认使用 Util 扩展执行静默 taskkill/卸载清理）：

```powershell
dotnet tool install --global wix --version 7.0.0
wix eula accept wix7
wix extension add --global WixToolset.Util.wixext/7.0.0
```

```powershell
pwsh -NoProfile -File .\scripts\build-msi.ps1
# 已有最新 dist\Craftools.exe / README.md / LICENSE，跳过 cargo 构建：
pwsh -NoProfile -File .\scripts\build-msi.ps1 -SkipBuild
```

生成 `Output\Craftools-v0.9.7-win-x64.msi`（并写入 `Output\SHA256SUMS.txt`）：采用 `Scope="perUser"` 的纯当前用户安装，默认目录同为 `%LOCALAPPDATA%\Programs\Craftools`，不请求管理员权限、不写 HKLM、不注册服务；创建开始菜单/桌面快捷方式与当前用户卸载项，安装/卸载前结束运行中的 `Craftools.exe`，安装完成后自动启动（`msiexec /i ... AUTOLAUNCH=0` 可关闭自动启动）。静默安装示例：`msiexec /i Craftools-v0.9.7-win-x64.msi /qn /norestart AUTOLAUNCH=0`。卸载只移除程序、快捷方式、卸载项与 HKCU Run 自启值，始终保留 `%LOCALAPPDATA%\Craftools` 下的配置、笔记、索引与组件包；从旧 NSIS 默认安装覆盖升级时会清理旧版 `Uninstall.exe`、开始菜单旧快捷方式与 HKCU 卸载项（自定义安装目录请先卸载旧版再安装 MSI）。可选参数 `-Arch arm64 -ExePath <arm64 exe> -SkipBuild` 供 CI 尝试 ARM64 包（本机默认仍为 x64）。

### MSIX 安装包（Microsoft Store）

前置：Windows SDK（`MakeAppx.exe`）；包标识默认值已与合作伙伴中心预占一致（Identity `KrisLyu.Craftools`、Publisher `CN=D44F6A28-BCAA-40EF-93B9-FBAE1E05C929`、PublisherDisplayName `Kris Lyu`，PFN `KrisLyu.Craftools_d4vhe0bzxpxjg`，Store ID `9PLV1LQT52HN`），商店上架由商店重新签名。

```powershell
pwsh -NoProfile -File .\scripts\build-msix.ps1
# 指定预占的包标识：
pwsh -NoProfile -File .\scripts\build-msix.ps1 -IdentityName "<Name>" -Publisher "<CN=...>"
# 已有最新 target\release\Craftools.exe，跳过 cargo 构建：
pwsh -NoProfile -File .\scripts\build-msix.ps1 -SkipBuild
# 可选：从本机已解压的组件包目录复制（如 %LOCALAPPDATA%\Craftools\packs），或跳过内置运行时：
pwsh -NoProfile -File .\scripts\build-msix.ps1 -SkipBuild -PacksDir "$env:LOCALAPPDATA\Craftools\packs"
pwsh -NoProfile -File .\scripts\build-msix.ps1 -SkipBuild -SkipRuntime
```

生成 `Output\Craftools-v0.9.7-win-x64.msix`（并写入 `Output\SHA256SUMS.txt`；可选 `-Arch arm64 -ExePath <arm64 exe> -SkipBuild` 仅供 CI 尝试，本机默认仍是 x64）。**x64 与 ARM64 MSIX 默认都把运行时组件包（ONNX Runtime 1.20.1、PP-OCRv6 模型）打进包内 `Packs\<id>\<version>\`**：未传 `-PacksDir` 时从魔搭社区 `KrisShin/Craftools-Packs` 下载 2 个 zip 到 `target\packs-cache`，按内嵌 SHA-256 校验后解压，产物体积约 32 MB（解压后约 44 MB）；包内不再需要联网下载可执行 DLL，设置页组件包显示“已内置”且不提供卸载/导入入口，截图 OCR 直接加载包内 `onnxruntime.dll` 与模型。其他安装包（ZIP / NSIS / MSI）保持现有行为（按需安装到 `%LOCALAPPDATA%\Craftools\packs`，或本地 zip 导入）。魔搭 onnxruntime-cpu 组件包只有 x64 DLL，因此 **ARM64 MSIX 的 ONNX Runtime 改用 NuGet 官方 `Microsoft.ML.OnnxRuntime` 1.20.1 的 win-arm64 二进制**（同样按 `Packs\onnxruntime-cpu\1.20.1\` 摊平并附许可证，打包时校验 PE Machine 为 ARM64），PP-OCRv6 模型沿用同一组件包。包清单声明 `windows.startupTask`（`TaskId=CraftoolsStartup`）：商店版「开机启动」开关走系统启动任务，可在「设置 > 应用 > 启动」中查看；启动时只回读系统真实状态，不覆盖用户在系统「启动应用」里的开关；商店版更新由 Microsoft Store 自动提供，界面不显示手动检查更新；写入 `%LOCALAPPDATA%\Craftools` 的数据会被系统重定向到 `%LOCALAPPDATA%\Packages\<包族名>\LocalCache\Local\Craftools`。商店提交时需在描述开头披露内置的第三方运行时/模型及其许可证（ONNX Runtime MIT + ThirdPartyNotices、RapidOCR Apache-2.0；许可证文件已随 `Packs\` 内置于包）。

本地侧载测试（参照 StatViewer 的 `install-msix-local.ps1`；未签名 MSIX 需管理员 PowerShell 写入本机信任存储，或开启开发者模式；脚本会校验清单 Identity Name/Publisher 是否与预占一致）：

```powershell
# 1. 构建当前代码的 MSIX（非管理员 PowerShell）
pwsh -NoProfile -File .\scripts\build-msix.ps1
# 2. 签名并安装 Output\ 下最新的 MSIX（建议管理员 PowerShell）
pwsh -NoProfile -File .\scripts\install-msix-local.ps1
# 可选：一步构建并安装、安装后启动（AUMID）、开发者模式免签名、卸载：
pwsh -NoProfile -File .\scripts\install-msix-local.ps1 -Build
pwsh -NoProfile -File .\scripts\install-msix-local.ps1 -Launch
pwsh -NoProfile -File .\scripts\install-msix-local.ps1 -DeveloperMode
pwsh -NoProfile -File .\scripts\install-msix-local.ps1 -Uninstall
```

> 测试前请先从托盘退出已运行的 NSIS/便携版 `Craftools.exe`：两者共用单实例互斥量，否则 MSIX 版启动后会静默退出。

### 一键打包（项目根目录）

```powershell
pwsh -NoProfile -File .\build.ps1
# 可选：跳过测试 / 跳过 MSI / 跳过 MSIX / 静默安装并启动 / 使用 rsproxy 镜像
pwsh -NoProfile -File .\build.ps1 -SkipTests -SkipMsi -SkipMsix -Install -Mirror
```

默认依次执行工作区测试、Release 构建与 zip/`SHA256SUMS.txt` 生成、NSIS 安装包、MSI 安装包（需 WiX 7，可 `-SkipMsi` 跳过）与 MSIX 包（需 Windows SDK `MakeAppx.exe`，可 `-SkipMsix` 跳过），即一次产出 x64 的 MSI + MSIX + ZIP + EXE 四种安装/发布产物到 `Output\`。ARM64 不在本机默认打包范围，由 GitHub Actions 尽力尝试。

### GitHub Actions 发布打包

仓库包含 `.github/workflows/release.yml`（参考 StatViewer 的发布流水线），仅在发布 GitHub Release（新 tag）时触发：

- 校验 Release tag `vX.Y.Z` 与 `Cargo.toml` 版本一致，并运行 `cargo test --workspace --locked`；
- x64 `package` / `publish`：在 `windows-latest` 上构建并打包 `Craftools-v<version>-win-x64.zip`、`Craftools-v<version>-win-x64-setup.exe`（NSIS）、`Craftools-v<version>-win-x64.msi`（MSI，WiX 7）与 `Craftools-v<version>-win-x64.msix`（Microsoft Store，默认内置运行时与模型，由构建步骤从魔搭下载并校验 SHA-256），生成并校验 `SHA256SUMS.txt`（四个资产）后上传到该 GitHub Release；
- ARM64 尽力而为：并行任务 `package-arm64` 尝试交叉编译 `aarch64-pc-windows-msvc` 并分别打包 arm64 的 ZIP / NSIS / MSI / MSIX（arm64 MSIX 不内置 x64 运行时）；某个格式或编译失败只写入 `Output/ARM64-REPORT.txt` 并跳过，不中断、不阻塞 x64 打包与发布。有产物时由 `publish-arm64` 上传 `Craftools-v<version>-win-arm64*` 与 `SHA256SUMS-arm64.txt`（仅列实际生成的格式）；没有产物时该任务自动跳过；
- 邮件报告 `notify-email`：整个流程结束后（无论成功或失败）发送结果摘要，包含 x64 各任务结果、ARM64 是否生成及 Release/运行日志链接；失败时附带失败步骤日志尾部。

push、pull_request 与手动触发均不会运行该工作流。MSIX 默认包标识已与合作伙伴中心预占一致，仍可在仓库 Settings → Variables 设置 `CRAFTOOLS_MSIX_IDENTITY`、`CRAFTOOLS_MSIX_PUBLISHER` 与 `CRAFTOOLS_MSIX_PUBLISHER_DISPLAY_NAME` 覆盖。

需要在 GitHub 仓库 **Settings → Secrets and variables → Actions** 配置的参数：

| 类型 | 名称 | 是否必需 | 说明 |
|---|---|---|---|
| Secret | `ZOHO_MAIL_USER` | 发邮件必需 | Zoho 发信账号（完整邮箱地址），与 StatViewer 相同 |
| Secret | `ZOHO_MAIL_SECRET` | 发邮件必需 | Zoho 应用专用密码/授权码 |
| Variable | `CRAFTOOLS_MSIX_IDENTITY` / `CRAFTOOLS_MSIX_PUBLISHER` / `CRAFTOOLS_MSIX_PUBLISHER_DISPLAY_NAME` | 可选 | 覆盖 MSIX 包标识默认值（默认已是预占值） |

`GITHUB_TOKEN` 由 Actions 自动注入，无需手动添加；未配置 `ZOHO_MAIL_USER` / `ZOHO_MAIL_SECRET` 时邮件步骤只给出 warning 并跳过，不影响发布。邮件收件人固定为 `krisshin@qq.com`（脚本为根目录 `send-release-summary.ps1`）。

## 当前实现与实测（v0.9.7 + 未发布）

> 用户可感知的版本变更见「近期更新」与 `docs/release-notes.md`；以下为各模块实现状态与实测数据汇总。

- 搜索索引（craftools-index）：无提权目录索引、分块快照 mmap、查询语法（含拼音全拼/首字母/多音字、空格多关键字 AND 与模糊匹配：单段子序列/单字符容错）、RDCW 实时增量、启动对账；本机全盘（C+D，默认排除）实测约 80.6 万条 / 34.41 MiB 缓存（35 个 chunk），完整构建约 9 s，热加载约 17–20 ms，首屏查询约 2–8 ms。排除目录（`Cache`、`Temp`、`.git` 等）内的变化会被监听层直接丢弃；引擎与应用数据目录（`%LOCALAPPDATA%\Craftools`）自动排除，避免索引自身写入造成自监听循环。
- 截图/贴图（craftools-capture）：区域框选、矩形/圆形/箭头/自由画笔/文字/马赛克/序号标注（圆形与画笔按住 Shift 分别约束正圆与直线；马赛克格子大小随粗细滑条调整；序号单击放置自动递增编号）、撤销、剪贴板（CF_DIB+PNG）、保存 PNG、置顶贴图（截图工具条「贴图」按原选区位置原位出现，剪贴板贴图以光标为中心；拖动/滚轮缩放/右键菜单）；截图与录屏选区框选前均支持窗口感知：按 z 序枚举可见顶层窗口（跳过桌面/任务栏等系统壳层与 DWM cloaked 窗口，取 DWM 扩展边界），悬停高亮所在窗口、单击选中整窗、拖动端点吸附附近窗口边缘；选区建立后按 `Ctrl+C` 直接复制含标注的选区并退出浮层；标注支持 5 种预设颜色（红/黄/绿/蓝/白，含文字）与 1–24 逻辑像素连续粗细（工具条滑动条 + 鼠标滚轮联动）；标注完成后可点击选中（外框与角手柄），拖动移动、Delete/Backspace 删除、Ctrl+Z 撤销，改色或改粗细直接作用于选中标注；可缩放标注（矩形/圆形/箭头/自由画笔，文字不显示手柄）拖动角手柄缩放，支持 Alt 中心缩放、Shift 保持宽高比；编辑时按位置切换鼠标指针（角手柄对角缩放箭头、可拖动标注十字箭头、文字编辑文本光标）；文字标注可点击重新编辑，提交或失焦后不再处于编辑态；工具条「录屏」按当前选区进入 3 秒倒计时并复用选区录制，「OCR」优先调用组件包内 PP-OCRv6（动态加载 onnxruntime.dll + 检测/识别 ONNX 模型），未安装或加载/推理失败时回退系统 Windows.Media.Ocr（两引擎均不可用时按钮不显示），识别引擎名显示在结果窗口提示行，清理中文分隔空格后在独立「文字识别 · 大爆炸」窗口中以可编辑文本域和可点选/拖动的词语块展示，由用户选择复制全文或选中词语（不再直接覆盖剪贴板）；「二维码」用 rqrr 解码选区二维码并交给同一结果窗口（可复制或打开链接）；紧凑圆角工具条（26px 高按钮、色点选择、粗细滑动条、纯文字/悬停高亮、取消悬停红色）带 SVG 图标；选区/尺寸胶囊/输入框保持圆角玻璃风格；工具条「长截图」进入滚动拼接模式：隐藏冻结浮层，仅在选区外显示可穿透蓝色边框、四角 L 形标记与玻璃控制条（自动/暂停/继续/已停止、完成、取消、已截取高度），目标窗口保持可见可直接滚动，后台每 140ms 抓取选区并在画面稳定后按分块内容权重（纯色/平滑渐变权重 0，单线/小装饰低权重，文字/密集内容高权重）匹配纵向重叠拼接新行（容忍滚动条/固定侧栏/页眉页脚/光标闪烁/动图和局部动画/高 DPI 小数像素滚动），滚动时经低层鼠标滚轮钩子即时抓帧并估算预期位移辅助匹配，选区内顶部以绿色半透明常亮遮罩（高度平滑缩放跟随动画）、分界线与「上一屏已有」标签实时标出与上一屏的重叠范围；点击「自动」每次目标向下翻选区高度约三分之一，按保守初值与实测像素位移校准滚轮步长，触底或达最大高度自动停止不可继续，任意键/鼠标移动暂停后可继续；最大 16000px 且受 128MB 缓冲上限约束，未找到重叠时不再中止，而是跳过新帧顶/底栏首尾直连（提示「无重叠，已首尾直连」），达到上限时提示用户，完成后保存 `LongScreenshot_YYYYMMDD_HHMMSS.png` 并复制到剪贴板；选区四角与边缘可拖拽调整（长截图拖拽期间暂停抓帧/自动滚动，松手按新选区重启）；先按整列静止差排除固定侧栏列，再以同位置剖面平均亮度差 <6（带内允许连续 4 行动态行、至少半数行固定且至少 2 行有纹理）识别顶/底固定栏，半透明悬浮输入框/dock 用水平强边位置 Jaccard 兜底；灰度差已给出精确边界时不叠加 Jaccard 留白；单侧 ≤30% 且中间内容至少保留 30%，匹配/静止判定/重叠预览均在去栏内容区工作，首次识别底栏后从首帧裁剪一次且仅追加可滚动区底部 `shift` 行，直连时同样跳过新帧顶/底栏；精确哈希失败时用分类式有符号偏差位移估计兜底：行相对中位亮度偏差 + 行级偏移归一化亮度漂移、有效列保留最低误差 50% 忽略固定侧栏/滚动条/动画列、逐行扫描候选（最多 32 采样列、自适应行距）后对最多 8 个谷底 ±6 精化，再以接缝中位数 ≤16 或 ±2..4 深坑 ≤0.6 倍确认并 ±24 吸附；仍失败退回固定容差偏差剖面匹配，内容区无有效位移则首尾直连（纯色帧与超限仍保护原结果）。
- 录屏（craftools-record）：GDI 采集 + Media Foundation SinkWriter H.264 → MP4；按 `F9`（或截图工具条「录屏」）先进入区域选区，选区边框在倒计时呈琥珀色、录制中呈红色、暂停呈橙色，倒计时 3 秒（`Esc` 取消）后开始；录制中悬浮控制条与倒计时卡片采用与截图工具条一致的深色圆角玻璃风格：控制条为分组图标按钮（停止/暂停继续/麦克风/系统声音/点击标记），支持悬停高亮、开启/暂停状态色与悬停文字提示，无可用音频设备时隐藏对应按钮；可快捷停止、暂停/继续、开关麦克风（`waveIn` 44.1kHz 16-bit 单声道 PCM）、开关系统声音（WASAPI loopback 采集默认播放设备输出混音，默认开启，与麦克风混合为单一 AAC 音轨；无录音设备/无播放设备时对应按钮显示为不可用或隐藏）与开关点击位置标记（红橙扩散圆环）；录制循环按活动时间推进时间戳，暂停时不写帧与音频；录屏完成后自动进入「录屏管理」页面：Media Foundation SourceReader 解码预览与裁剪（起止时间，拖动刷新起点帧），支持导出 MP4（H.264，可选画质与排除音轨）或 GIF（自研差分帧 GIF89a 编码器：最长 30 秒、长边上限 1280px、静止帧合并、仅编码变化区域、画质分档 16–256 色调色板，可选 5–30 fps，无音轨；超出 30 秒时界面禁用并提示、后台校验拒绝），导出在后台线程执行并按需生成 `_clip` / `_clip_n` 文件名；设置页可重新进入最近一次录屏管理。
- 组件包（craftools-packs）：manifest / 本地或 HTTP 下载 / SHA-256 / 安全解压 / 安装卸载；内置 ONNX Runtime (CPU) 与 PP-OCRv6 Mobile 两条组件定义，资产托管在魔搭社区仓库 `KrisShin/Craftools-Packs`（真实下载地址与 SHA-256，安装时从该仓库按需下载）；安装 ONNX Runtime 与 PP-OCRv6 后截图 OCR 自动切换为 PP-OCRv6，无需重启或额外设置。
- 保持唤醒（craftools-core::awake）：类似 PowerToys Awake，通过 `SetThreadExecutionState` 临时阻止系统睡眠/熄屏，不修改 Windows 电源计划；支持“仅保持系统唤醒（屏幕可关闭）/ 保持系统与屏幕唤醒”，时长可选无限期、30 分钟、1/2/4/8 小时；可在设置页或托盘菜单开关，状态栏只显示保持唤醒徽章、不显示倒计时；定时模式按系统空闲时间（`GetLastInputInfo`）计时，从最后一次鼠标/键盘操作后开始倒计时，任何输入都会重置计时，空闲满设定时长后自动关闭；退出自动恢复。
- 界面图标与应用图标：`craftools-icons` 提供 56 个自绘单色 SVG 图标（`crates/craftools-icons/icons/*.svg`），启动器与设置页按钮/小节标题、预览打开按钮、截图工具条按钮（含圆形/画笔/马赛克/序号/取色/OCR/二维码）均已使用；应用自身图标（带 TopUtils 角标）编入 exe 并用于窗口、任务栏与系统托盘。
- 应用壳（craftools-app）：托盘、全局热键（默认 Alt+Space / F1 / F3 / F9，另有保持唤醒/设置/LocalSend/重建索引/检查更新 5 项可选绑定与「找鼠标」（默认连按 3 次 Ctrl，可改绑不可清除、可关闭），全部可自定义）、原生无边框搜索启动器、快捷预览（图片/文本/视频首帧/PDF 首页/Word/Excel/PowerPoint/ODF/音频标签与封面/ZIP 条目/系统缩略图）、设置页、简单更新器；支持 `--settings` 启动直接进入设置页。界面语言默认跟随系统（简体中文系统使用中文，其余默认英文），可在设置页切换为简体中文或 English 并即时生效；启动时托盘图标与全局快捷键先于索引和窗口初始化，应用列表在后台枚举。窗口标题与托盘提示为 `Craftools · TopUtils`，关于页展示 TopUtils 品牌与 `https://toputils.top` 链接。界面改用原生窗口渲染后不再常驻 OpenGL 上下文，隐藏窗口时释放图形设备与位图缓存，长期驻留内存更稳定。
- 界面重构（参考 Tools3000 产品形态，原创实现）：深色/浅色双主题（可切换并持久化，并可跟随 Windows 应用主题）、圆角卡片与强调色控件、命令面板式启动器（品牌头部、快捷操作栏、分类标签、文件类型彩色图标、行内打开/定位/复制路径、Toast 提示、状态徽章与扫描进度条）、左侧导航 + 分组卡片的设置页；内置 56 个自绘 SVG 图标。
- 启动器增强：`app:` 开始菜单应用搜索、`cmd:` 内置命令（截图/贴图/录屏/保持唤醒/设置/主题/重建索引/检查更新/退出）、`bm:` 本地书签（设置页管理）、`content:` 文本文件内容全文检索（≤ 2 MB，有界扫描）；分类过滤（全部/文件/应用/命令/书签/笔记）；Tab 或 Space 打开/关闭独立预览窗口（启动器结果列表保持满宽，预览窗优先贴在启动器侧边并按屏幕剩余空间放大、置顶不抢焦点、可拖动）；结果图标通过 Windows Shell 提取文件默认打开应用图标/目录与应用图标（含 Store 打包应用徽标，失败回退内置图标）；快捷计算（算术表达式结果置顶，Enter 复制）；快捷笔记（`note:` 前缀查看/搜索/保存，缓存 `%LOCALAPPDATA%\Craftools\notes.json`；旧版已有笔记首次加载默认迁移为固定，固定笔记常驻搜索框下方标签条、点击标签即可解除固定并持久化，解除后仍保留在「笔记」分类与搜索中；点击「笔记」分类空查询列出全部笔记并按固定优先排序；设置页可删除/置顶/编辑多行详细描述，描述参与搜索并显示在结果行与固定标签悬停提示中，固定标签以高亮样式展示）；搜索框右侧「+笔记」将当前输入保存为普通笔记（不清空输入）；图钉按钮将当前输入直接保存为置顶笔记，置顶笔记常显在搜索结果顶部（关键词不匹配也保留），结果行与设置页可解除/重新置顶；修复 `app:` 前缀结果混入命令/书签/笔记；设置页索引仅保留索引状态、重建按钮与跳过搜索黑名单（排除规则），隐藏索引根目录；设置页快捷键列表固定行高垂直对齐；设置页新增「保留上一次搜索结果」开关（关闭后隐藏窗口即清空查询与结果）；顶栏与页脚更紧凑（字号、内边距与按钮尺寸缩小），页脚新增本程序内存占用（专用工作集，与任务管理器一致）显示；配置保存时同步写本地备份 `config.backup.json`，主配置丢失自动恢复，解析失败仍回退默认且不覆盖原文件；安装/升级/覆盖安装与卸载默认保留配置目录与 `notes.json`。
- 补齐项：设置页显示“本次跳过 N 条排除项”、组件包本地 zip 离线导入、主题与保持唤醒配置持久化。
- 互传与轻量界面：LocalSend 可识别文字消息（发送端单文件 `text/plain` + `preview` 原始 UTF-8 ≤64 KiB），接收前直接预览文字、接受后一次性复制到剪贴板且不写入接收目录，普通文件保持原有接收流程并显示类型标签；服务端兼容手机端 chunked 上传；接收/发送均以紧凑进度窗口展示进度，完成后保留结果直到手动关闭；接收确认改为按内容自适应高度的紧凑对话框（短文本约 640×289，解除设置页最小窗口限制后实际收缩到该尺寸，不再出现全屏黑色背景或下方灰块），深/浅主题均使用低不透明度主题着色玻璃背景；LocalSend 设置页与设备/进度卡片收紧间距（状态与总开关同行、设备名与端口同行、PIN 与确认同行）；托盘右键菜单内容与顺序不变，改为 24 DIP 自绘紧凑排版并使用系统原生菜单字体（按窗口 DPI 读取 `lfMenuFont`）；外观页新增「关闭通知模式」，关闭后任何操作不再弹出系统托盘气泡，并新增「背景外观」卡片的「背景不透明度」「背景模糊」滑块（默认 50% / 60%：两个滑块共同控制窗口最底层的背景层，深色底板黑灰、浅色底板灰白，背景模糊由 WinRT HostBackdrop 对窗口背后内容做实时模糊并连续显影，0% 关闭、1–100% 平滑增强，不再出现 0 透明到 1% 不透明的断层，也不启用不透明度固定的 DWM Acrylic/Mica 背板，实时跨窗口生效并写入 `config.json`）；隐藏窗口释放 D2D/D3D 设备与呈现目标，窗口位图/文本/图标缓存设 LRU 或字节上限并在切换/隐藏时清理。
- 健壮性修复：更新器强制按 zip 资产名校验 `SHA256SUMS.txt`（缺失即拒绝更新）并在替换/启动失败时回滚；索引落盘失败不再吞错、重扫失败保留 delta、目录读取失败不再误判为空目录、watcher 出错后自动重试；`content:` 全文检索改为有界并行扫描并保证 UTF-8 字符边界；组件包切换保留旧版本备份、zip/下载增加条目数与体积/压缩比上限；GDI 对象遵循 `HGDI_ERROR` 契约并在销毁前恢复；修复进入设置页鼠标悬停时因 egui 命中测试 NaN 矩形导致的闪退（设置卡片改用有限宽度、进度条不再申请无限宽度）。
- 玻璃质感（原生 D2D/DComp）：窗口采用透明逐像素合成，深/浅主题统一通透玻璃底板 + 底层 WinRT HostBackdrop 实时背景模糊（不再启用固定不透明度的 DWM Acrylic/Mica 背板，模糊与不透明度共同控制最底层背景层并按滑块百分比连续呈现；`DWMWA_USE_IMMERSIVE_DARK_MODE` 决定系统着色）；统一液态玻璃材质系统（`craftools-ui::material` + `Palette`）：清屏透明、整窗圆角玻璃底板，主窗口/次级面板/悬浮层/强调色/交互控件全部为中性低饱和半透明底色 + 细描边 + 轻顶部高光，深色窗口为纯色不透明紫黑曜石底板（18,16,24，alpha 255）、panel alpha 188–214、floating 228–240；浅色窗口为纯色不透明暖象牙白底板（250,246,240，alpha 255）、panel 214–232、floating 238–246，默认 50% 背景不透明度下桌面壁纸不会透出成彩色渐变，面板与悬浮层在半透明叠加下保持通透观感，调低背景不透明度后才显露出底层背景模糊；强调色固定为 Ember 品牌珊瑚橙 `#FF7050` → 琥珀金 `#FFBA50` 渐变（不被 Windows 系统强调色覆盖），用于主按钮、选中胶囊/开关/复选/设置导航与进度滑块，并跨线程同步所有原生窗口；启动器改为扁平品牌头部 + 顶部渐变能量线、48px 搜索框（聚焦渐变描边）与 16px 大圆角结果面板，设置侧栏加宽至 204px、卡片圆角 16px，选中结果行使用柔和暖色玻璃底 + 渐变指示条；搜索框、结果选中项、分类胶囊、设置导航与卡片、预览悬浮层、Toast、徽章、输入框、滑块与进度条、弹出菜单/工具提示以及截图工具栏与贴图窗统一使用同一套 Token；支持窗口淡入淡出、悬停/按压、选中/焦点与分页过渡；系统不支持透明合成时回退毛玻璃；空闲重绘限流约 15fps，动画仅在交互或过渡期间提高帧率。
- 交互改进：全部 10 项全局动作热键（默认 4 项 + 可选 5 项 + 找鼠标）均可在设置页「快捷键」录制或恢复默认并即时热重载（含可选动作 `drop`「开启/关闭 LocalSend」，默认不绑定；持久化到 `config.json`，`HotkeyConfig` 可选字段均 `#[serde(default)]`，旧配置兼容；修复 Windows 上录制 Ctrl 组合键误加 Win 修饰键的问题；找鼠标默认连按 3 次 Ctrl、可改绑但不可清除，可在设置页关闭功能并默认在全屏应用下不触发）；托盘菜单在窗口隐藏时用托盘气泡反馈操作结果，保持唤醒/录屏/区域录屏/OCR 均有可见提示；主界面顶栏、品牌区与状态栏空白处可直接拖动窗口（egui 拖动感应触发 `winutil::begin_window_drag`，主循环每帧 `tick_window_drag` 读取光标增量 `SetWindowPos`，不再进入阻塞重绘的系统模态移动循环，修复拖动卡顿与外部 ShowWindow 唤起时无法拖动的问题）；`app:` 扫描开始菜单 `.lnk` 之外额外扫描 `%LOCALAPPDATA%\Microsoft\WindowsApps\*.exe` 执行别名，并通过 Shell AppsFolder 枚举系统打包应用（按本地化名称显示「便笺」「终端」等，附带 Sticky Notes / Windows Terminal / 中文别名与包徽标，镜像执行别名与打包条目去重，AUMID 经 `IApplicationActivationManager` 启动并回退 `explorer.exe shell:AppsFolder\<AUMID>`），Microsoft Store 应用（如 Claude）与系统打包应用在「应用」与「全部」中可搜索，且查询排序中应用/命令优先于文件；中文 IME 组合期间空格选词/回车上屏不会误触发启动器动作；托盘右键可选功能「LocalSend」不再要求服务先启用或处于 Listening，勾选后常驻菜单并用勾选标记开启状态、点击直接切换开启/关闭（隐藏窗口时气泡反馈），绑定了全局热键时同列显示快捷键；托盘左键单击唤起主界面、右键「设置」直接弹出并置前设置页、右键「保持唤醒」主菜单项在已开启时直接显示当前选项（如「保持唤醒（30 分钟）」），二级菜单仅显示关闭/30 分钟/1 小时/2 小时/5 小时/永久并勾选当前项；选择时长立即生效且为单次修改，选择「关闭」只停止临时阻止并恢复系统电源行为、保留上次时长供下次一键恢复（不改动系统电源计划）；托盘右键「退出」可靠结束进程；启动后默认安静驻留托盘。
- 交互修复：热键/托盘线程收到事件后主动向隐藏主窗口投递 WM_PAINT 唤醒 eframe 事件循环，修复窗口隐藏时 Alt+Space/F1 等全局热键无反应、托盘退出无效的问题；托盘热重载热键与退出清理消息正确进入托盘线程处理；用 `AttachThreadInput` 提升从后台热键唤起时的置前可靠性；失焦自动隐藏改为直接读取 Win32 前台窗口并在主界面与设置页均生效；修复主窗口未扣除底部状态栏高度导致内容被 footer 覆盖的问题（状态栏改为在 CentralPanel 之前声明）；结果列表右侧操作按钮不再与大小/修改时间列重叠，名称/路径按列宽省略号截断，所有行文字、图标、元数据与操作按钮统一按行中心垂直对齐，表头与数据列右对齐一致；设置页书签、保持唤醒状态、组件包、快捷键（自定义全局快捷键与启动器内置按键）与嵌套工具条等行改用固定行高居中布局（`theme::centered_row`），按钮右对齐，修复文字与图标按钮垂直错位与按钮位置不齐。
- 界面修复：设置页左右容器高度与中央面板背景一致（消除底部空白条）；徽章胶囊按实际文字排版宽度与全圆角绘制，中英文都不再溢出；窗口四角为圆角（桌面从圆角外透出）。
- 测试：`cargo test --workspace` 共 639 个测试通过（13 个真机冒烟测试 ignored）（含滚动长截图重叠位移匹配/固定页眉页脚与固定群名顶栏底栏容忍及底栏裁剪/有符号偏差位移估计在白底亮度偏移、宽动画列、宽固定侧栏下定位位移/半透明悬浮 dock 边缘 Jaccard 与底栏裁剪/暗色稀疏页面滚动不误判静止与底部纯背景空白行不误当固定底栏/无重叠首尾直连跳过新帧顶底栏且后续仍可重叠拼接/动图容错/上一屏重叠预览/四角 L 形标记不覆盖选区/选区边缘四角拖拽命中与屏幕钳制/区块内容权重与稀疏线块不主导匹配/滚轮位移估算与 DPI 及整页滚动/自动滚动 1/3 高度与保守初始及校准换算/覆盖区高度平滑跟随动画/超限与无重叠保护、录屏控制条布局与图标状态、长截图选区外边框布局与 HUD 排版、系统字体只读映射长度与字体头校验、预览纹理 1024 上限与缩放尺寸、截图浮层压暗缓冲写入与 alpha、Shell 图标 LRU、胶片条源视频 LRU、孤儿 `.craftoolsc`/`.tmp` 清理且保留引用 chunk、专用工作集口径校验测试 `reported_memory_is_private_working_set_not_total_working_set`、 craftools-icons 图标光栅化测试、品牌 logo 低分辨率帧选择、色带黑白端点/最近颜色去重截断/色带取色往返测试、负 stride 自下而上视频帧翻转、行填充缓冲与对齐填充行跨距推算测试、截图选区完成后无扫描码合成复制快捷键过滤测试、笔记正文+详细描述同时编辑与新建默认置顶测试、搜索置顶笔记匹配与悬停防抖停留/离开延迟测试、托盘保持唤醒勾选归一（永久 None/Some(0) 与 4/8 小时选项）及唤醒请求即时状态测试、唤醒选项旧配置缺省/启停与自定义时长往返/缺 enabled 字段默认启用/动态菜单过滤去重/天时分标签与输入解析/托盘选时长模式回退测试、批注画笔预览圆中心颜色/圆环半径/内部填满测试、托盘菜单可选功能旧配置缺省/往返持久化/按固定顺序过滤未知 id 测试、视频时间轴跨度比例/剪断双段保留范围/独立裁剪源时间解析/逐段范围导出测试、批注 SDF 抗锯齿边缘/粗箭头头部等比放大/箭头随线宽缩放几何测试、多片段拼接裁剪计划/画幅适配/PCM 通道与重采样/MP4 与 GIF 拼接导出测试、MP4 导出源码率上限与画质档位夹取测试、结果列表父子控件悬停保持回归测试、GIF 30 秒范围校验/长边缩放/静止帧合并/变化块子矩形合成/量化精度/字典重置/画质分档、笔记旧数据默认固定迁移持久化/「笔记」分类空查询排序/固定笔记排序、AppsFolder 打包应用中英文别名匹配与 Win32 条目过滤、docx/xlsx/pptx/ODF 文本提取与 UTF-8 截断测试、awake 定时到期/用户活跃重置计时/开关测试、标注预设颜色、更新器哈希校验、配置备份恢复与损坏回退、托盘左键动作配置默认与往返、录屏探测/裁剪导出 MP4/GIF/含音轨与排除音轨、delta 前缀溢出、索引快速关闭丢弃 delta 并由下次启动对账恢复、千分位计数、玻璃圆角自适应采样与透明羽化环抗锯齿、截图窗口拾取/边缘吸附/壳层过滤与坐标换算、目录选择回退默认路径、zip-bomb 拒绝、UTF-8 边界、热键解析、托盘状态、玻璃材质分层/通透度阈值/毛玻璃兜底/方向性亮边/形状生成/弹出菜单与工具提示样式/贴图窗边框高光回归，系统控制台与 Anaconda 快捷方式图标提取、以及基于 egui 真实网格的离屏软件光栅化视觉回归：深/浅主题、液态/毛玻璃、640×420/860×580/1100×720 窗口与 1.25×/1.5× 缩放，覆盖启动器/设置页主要材质与控件并校验对比度与圆角外壁纸透出；`cargo clippy --workspace --all-targets` 无 error，仍存在若干既有告警（craftools-app 的 calc.rs nonminimal_bool 与 record_ui.rs explicit_auto_deref、craftools-ui 测试的 unknown_lints chunks_exact_to_as_chunks 等）；workspace 另有 13 个标记为 ignored 的真机冒烟测试（含 OCR 识别）需显式 `--ignored` 运行）。
- 本轮常用固定/首页布局/类型徽章/截图马赛克序号取色/窗口内右键菜单与新动作验证：`cargo test --workspace --offline` 639 通过（13 ignored），`cargo check --workspace --all-targets --offline` 通过，`cargo clippy --workspace --all-targets --offline` 本次改动文件无新增告警（既有告警位于未改动的 `calc.rs`、`record_ui.rs`、`config.rs`、`craftools-drop` 与测试 `unknown_lints`）；离屏渲染探针检查过右键菜单布局（探针已删除），只读探针在本机确认普通用户可经 `FindPackagesByUserSecurityId("")` 枚举 183 个当前用户包（89 个可卸载包族、40 个打包应用解析到官方卸载通道），注册表解析 90 个 Win32 应用且已排除 Application Verifier 误匹配（探针代码已删除）；本次未执行 GUI 自动化，尚未人工验证：真实桌面截图浮层马赛克/序号/取色放大镜与 Shift 拦截观感、首页各窗口尺寸下两档欢迎区与固定/最近行布局、常用格子拖拽与图钉按钮手感、窗口内右键菜单真实桌面观感/跨 DPI/深浅主题、类型徽章中英文观感、点击卸载启动官方卸载器与 PackageManager 卸载应用、UAC 提权应用/脚本与 PowerShell 管理员运行、脚本编辑打开的编辑器、Windows Terminal 与 cmd 回退终端打开。
- 本轮更名与品牌验证（调试版，`LOCALAPPDATA` 指向临时目录避免触碰真实数据）：带 TopUtils 角标的新图标在顶栏与关于页正常显示，窗口标题与关于页显示 `Craftools · TopUtils`、`TopUtils · 顶尖工具` 与官网链接；exe VersionInfo（Company=TopUtils / Description=`Craftools · TopUtils` / Product=Craftools / Version=0.1.0）与 32×32 图标提取已验证；临时进程已结束并清理临时目录。尚未人工验证：系统托盘与任务栏图标实际观感（加载同一资源 ID 1，仅资源嵌入与提取已验证）、真实旧数据目录迁移（单测覆盖）、Release/NSIS 打包。
- 本轮截图与启动器细化验证（调试版，`LOCALAPPDATA` 指向临时目录，验证后恢复剪贴板、结束测试进程并清理临时脚本与截图）：空状态中心品牌 logo 与顶栏低分辨率帧清晰显示、搜索框左侧无底色搜索图标；截图工具条为仅图标紧凑布局，悬停满 3 秒弹出完整名称与快捷键胶囊；选区内拖拽绘制矩形后撤销消失、重做恢复；色带拖动取色并重排最近颜色；`Ctrl+C` 与 `Enter` 均复制含标注截图（900×400 / 500×300）到剪贴板并关闭浮层；`Esc` 关闭浮层。尚未人工验证：多显示器与高 DPI 缩放下的提示位置和低分辨率帧切换、真实点击「重做」按钮的鼠标观感（撤销/重做已有调试版截图与纯函数状态验证）。
- 本轮工具栏可读性与视频编辑验证（调试版，隔离 `LOCALAPPDATA`）：截图工具条线宽数值与悬停提示字重加粗、按钮内边距收紧、布局正常；设置左侧新增「视频编辑」页，空态「选择视频文件」打开带视频扩展名过滤器的系统文件对话框，主动选择合成 MP4 后正常显示 640×360 / 2.0 秒 / 30 fps / 无音轨预览与导出设置卡片（验证后恢复剪贴板、结束测试进程并清理临时视频/脚本/目录）。尚未人工验证：高 DPI 与最小窗口宽度下的单列布局、选择非视频文件的错误提示、上传视频导出完整流程（导出链路由既有测试覆盖）。
- 本轮页脚与提示状态调整（调试版）：通过 `PrintWindow` 截图确认主界面底部 footer 已去掉独立背景与边框、直接固定在窗口最外层容器底部；截图工具条的字号/字重/绿色对勾/红色叉号以及 1 秒激活、离开 3 秒退出的悬停提示状态尚未人工视觉验证（验证时会话进入系统锁屏，无法截取桌面浮层）。测试进程、临时脚本与隔离数据目录已清理。
- 本轮外观/录屏光标/视频编辑验证（调试版，隔离 `LOCALAPPDATA`，验证后恢复剪贴板并清理临时脚本、合成视频与测试录制文件）：设置「截图与录屏」仅保留保存目录/录屏帧率卡片，外观主题卡片已移除；视频编辑器主动载入合成 MP4 后预览方向正确，预览下方 10 格缩略图条正常显示，播放预览按钮 1 秒后时间轴推进到 0.7s/2.0s 且画面变化，拖动左手柄后左侧变暗、预览切到 0.5s、导出时长更新为 1.5 秒，导出设置中不再出现裁剪范围滑杆；实际 F9 区域录屏弹出的悬浮控制条悬停时光标句柄与系统标准箭头一致（不再转圈），停止后录屏自动进入视频编辑并正确显示预览与缩略图条。尚未人工验证：高 DPI / 最小窗口宽度下缩略图条手柄布局、超长视频生成缩略图期间的等待观感。
- 本轮快捷预览与视频修复验证（调试版，隔离 `LOCALAPPDATA`，验证后清理临时脚本、截图与测试目录）：搜索并用 Tab 预览真实文件确认 MP3 信息卡片、PDF 首页渲染（63 页）、DOCX 正文提取、PPTX 系统缩略图、ZIP 条目列表与 MP4 首帧（604×576 画面正常，不再花屏）均可用，「用系统程序打开」按钮完整显示；用 604×576 原视频重新导出 MP4/GIF 后检查首帧画面正常。尚未人工验证：Excel 真实文件（提取逻辑由单测覆盖）、带封面的 MP3、加密/损坏文档的错误提示、高 DPI 下缩略图尺寸以及无系统缩略图处理器时的未知格式表现；GIF 体积与 WebP 对比仅讨论、未改导出格式。
- 本轮 GIF 压缩、笔记与系统应用发现验证（调试版，隔离 `LOCALAPPDATA`，验证后结束测试进程、重新启动已安装版本并清理隔离目录、临时 GIF 与测试文件）：604×576、约 13.5 秒录屏导出 GIF 为 832,826 字节（此前约 38.6 MB），独立解码得到 46 帧、总时长 13.04 秒，抽检 6 个时间点与源视频平均通道差约 1.8/255；旧版 3 条笔记启动后自动迁移为固定并写回，分类标签下方显示「固定笔记（点击解除）」标签条，点击一枚标签后该标签消失且 `notes.json` 中对应笔记变为 `pinned:false`（其余保持固定）；「笔记」分类空查询列出全部 3 条笔记且固定笔记在前；搜索 `sticky` 显示「便笺」及图标，双击后成功启动 `Microsoft.Notes`；搜索 `terminal` 显示「终端」及图标。尚未人工验证：GIF 裁剪范围超过 30 秒时禁用按钮与红色提示的界面视觉走查（校验与禁用逻辑由单测覆盖）、真实中文输入法键入「便笺 / 终端」的界面流程（枚举结果与别名匹配由单测和调试日志验证）。
- 本轮截图误退出、视频花屏/时间指针、笔记高亮与描述验证（调试版，隔离 `LOCALAPPDATA`，验证后结束测试进程、重新启动已安装版本并清理临时目录、探针示例与截图）：独立浮层探针复现选区抬起后约 0.3 秒收到外部注入的 `VK_LCONTROL`/`C` 无扫描码按键，修复后再次拖拽选区浮层保持可见；770×442 真实录屏在视频编辑器中预览与 10 格缩略图画面正确、播放 1.8 秒后当前时间指针由 0.0s 移至 0.7s 且预览同步更新；启动器固定笔记标签显示为高亮强调样式且不再显示「固定笔记（点击解除）」文字；设置页「快捷笔记」点击文字图标展开详细描述编辑器并保存写入 `notes.json`，固定标签悬停提示与搜索结果展示描述（搜索匹配由单测覆盖）。尚未人工验证：多显示器/高 DPI 下缩略图条指针与手柄重叠时的视觉层次、浅色主题下高亮标签与时间指针的对比度。
- 本轮搜索/视频时间轴/批注/笔记验证：`cargo test --workspace` 199 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（新增代码无告警）：覆盖置顶笔记不注入无关搜索、悬停防抖停留/离开延迟、片段跨度比例与剪断双段范围、逐段独立裁剪源时间解析与真实合成视频按段导出时长、批注抗锯齿边缘像素、粗箭头头部等比放大与 DPI 归一、笔记正文+描述同时编辑及新建默认置顶、托盘保持唤醒勾选归一与唤醒请求即时状态。尚未人工验证：搜索结果固定行高悬停高亮观感、设置页视频时间轴顶部拖拽换序/双色边框/两端独立裁剪/剪断按钮及多段导出交互、截图批注抗锯齿与粗箭头在真机浮层中的观感、搜索面板内嵌笔记编辑器流程、设置页/托盘保持唤醒状态即时同步走查（未运行 GUI 自动化，验证后无临时文件残留）。
- 本轮标注误退出、导出体积、多视频拼接与列表悬停验证：独立浮层探针确认选区完成后拖拽绘制标注不再被外部注入的无扫描码 `Ctrl+C` 关闭浮层（浮层保持可见）；对用户提供的 770×442 真实录屏以质量 75/100 裁剪 4.93 秒导出 MP4，体积均由 1.28 MB 原视频降到 1.08 MB（修复前质量 100 导出约 1.55 MB 大于原视频）；多片段拼接 MP4/GIF、音轨补齐与不同画幅适配由新增自动化测试覆盖；搜索结果行父/子控件悬停回归测试覆盖行尾操作按钮不再触发 hover 抖动。尚未人工验证：设置页视频编辑多选对话框与拼接列表上移/下移/移除按钮的真机点击与布局、真实不同分辨率视频拼接导出的画面观感、搜索结果列表鼠标划过的实际视觉走查（已移除临时探针示例与全部临时导出文件）。
- 本轮紧凑笔记/唤醒配置/画笔预览验证：`cargo test --workspace` 207 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；覆盖旧配置缺省唤醒选项、选项启停与自定义时长持久化、动态托盘菜单过滤去重、天/小时/分钟标签与输入解析、托盘选择时长模式回退、画笔预览圆中心颜色/圆环半径/外部背景。尚未人工验证：紧凑笔记编辑观感、托盘右键动态唤醒菜单与设置页启停/新增/删除、选择时长直接开启、静态悬停观感、截图浮层十字中心画笔预览圆（未运行 GUI 自动化，未改动用户配置与临时文件）。
- 本轮 glow 探针与字体映射验证：独立 `demo/glow_probe` 实测空白 eframe/glow 专用工作集约 44.7 MB、GPU 专用显存 85.2 MB；`msyh.ttc` owned 为 82.9 MB，只读文件映射 + `FontData::from_static` 降至 45.2 MB（省 37.7 MB，字体显示不变）。`cargo test --workspace` 217 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）。隔离实测新版调试版（`LOCALAPPDATA` 临时副本，测完结束进程并清理）：冷启动隐藏 53.4 MB；复制真实配置/索引后 `--settings` 可见 74.2–78.1 MB（约 76 MB），GPU 专用显存 85.2 MB 与基线一致，符合 78–80 MB 预期；真实发布包安装后的数值待重新打包确认。
- 本轮低风险内存优化验证：`cargo test --workspace` 216 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；预览纹理上限降至 1024、截图浮层全屏缓冲由 3 份减为 2 份、Shell 图标与胶片条缓存按 LRU 设上限。尚未人工验证：截图拖动帧率与压暗效果、高 DPI 下 1024 预览清晰度及真机任务管理器内存数值（未运行 GUI 自动化，未改动用户配置与临时文件）。
- 本轮内存口径统一验证：`cargo test --workspace` 211 通过（7 ignored），`cargo check --workspace`、`cargo clippy --workspace --all-targets` 无 error（无新增告警）；页脚/状态栏内存改为 `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` 专用工作集，测试校验其 >0 且严格小于总工作集，不再把共享 DLL/驱动代码与索引 mmap 计入；尚未人工验证：新口径在真机页脚显示 129 MB 级数值（未运行 GUI 自动化，未改动用户配置与临时文件）。
- 尚未包含：滚动长截屏等（见 `docs/MVP.md` 后续里程碑）；`content:` 全文检索为有界实现（≤ 2 MB 文本文件、最多 1200 个候选、1.8 s 时间上限）。
- 尚未人工验证：拼音/多关键字/模糊搜索在真实桌面启动器中的输入与排序体验（文件索引、应用/命令/书签与笔记已由自动化测试覆盖；未执行 GUI 自动化）。
- 本轮已真机验证：暗色设置页「索引状态」重新设计卡片（状态徽章、右上「重建索引」按钮、四列指标瓦片与千分位数字、底部跳过排除项徽章与说明、排除规则完整 5 行无半截文字）及玻璃边框抗锯齿渲染，调试版截图确认；尚未人工验证：浅色主题与其他页面新边框在真机上的观感（离屏视觉回归覆盖深/浅主题与缩放）、离屏软件光栅化覆盖深/浅主题、液态/毛玻璃、多窗口尺寸与 1.25×/1.5× 缩放下的启动器与设置页材质和控件快照；调试版真实桌面已验证：托盘右键 30 分钟保持唤醒与开始/停止录屏、主窗口拖动移动、Claude 在「应用」与「全部」中显示与排序、提高不透明度后的可读性与透出、快捷键录制写配置与热重载（含修复后自定义 `Ctrl+Alt+F10` 触发主题切换并持久化）、截图浮层工具条/圆形/自由画笔/Shift 直线/滚轮联动粗细/选中改色/文字再次编辑与失焦后锁定、区域录屏开始与停止保存 MP4、OCR 识别文本并复制剪贴板；尚待真机确认：标注拖动/Delete/Ctrl+Z/滑块直接拖动、托盘气泡在通知区域的实际观感、浅色主题桌面透明度、真实包下载/更新下载重启、中文 IME 文字标注、多显示器/高 DPI 下的截图与录屏（含贴图窗实机观感）以及当前待发布改动的 Release 安装包。本轮最新改动已真机验证：暗色设置页路径输入框右侧文件夹按钮打开系统文件夹选择对话框，选中 `%LOCALAPPDATA%\Temp` 后输入框与配置即时更新（验证后已恢复原配置并核对哈希一致）、路径按钮与缩小后的顶栏/侧栏 logo 布局正常；调试版截取 Notepad 窗口：光标悬停时窗口出现蓝色高亮边框，单击无拖动选中 1910×1018 整窗并显示工具条，按 `Ctrl+C` 后截图浮层关闭且剪贴板得到 1910×1018 图像（验证后已恢复原剪贴板）。本轮尚未人工验证：拖动框选的窗口边缘吸附（仅纯函数单测）、浅色主题下的路径按钮与窗口高亮、多显示器/高 DPI 下的窗口感知。此前记录：首次启动全程 2ms 轮询主窗口均 `vis=False`（窗口过程拦截首帧强制显示 + 屏幕外停放兜底，不再出现约 16ms 的闪现帧），`--settings` 仍正常可见启动，Alt+Space 首次唤起后位置恢复 850,430 且界面完整渲染；隐藏与可见状态触发退出均能一次结束进程（含热键脚本约 0.4s，日志确认托盘清理并输出「Craftools 退出」）。本轮尚未人工验证：托盘右键菜单「退出」的真实鼠标点击（与全局退出热键共用 `AppEvent::Quit` 路径）、真实中文输入法下 Enter 行为。此前记录：离屏软件光栅化覆盖深/浅主题、液态/毛玻璃、多窗口尺寸与 1.25×/1.5× 缩放下的启动器与设置页材质和控件快照；调试版真实桌面已验证：托盘右键 30 分钟保持唤醒与开始/停止录屏、主窗口拖动移动、Claude 在「应用」与「全部」中显示与排序、提高不透明度后的可读性与透出、快捷键录制写配置与热重载（含修复后自定义 `Ctrl+Alt+F10` 触发主题切换并持久化）、截图浮层工具条/圆形/自由画笔/Shift 直线/滚轮联动粗细/选中改色/文字再次编辑与失焦后锁定、区域录屏开始与停止保存 MP4、OCR 识别文本并复制剪贴板；尚待真机确认：标注拖动/Delete/Ctrl+Z/滑块直接拖动、托盘气泡在通知区域的实际观感、浅色主题桌面透明度、真实包下载/更新下载重启、中文 IME 文字标注、多显示器/高 DPI 下的截图与录屏（含贴图窗实机观感）以及当前待发布改动的 Release 安装包。本轮调试版真机已验证：快捷计算置顶与 Enter 复制、快捷笔记 `note:` 保存与列表、文件（html/png/文件夹）与 Claude Desktop Store 应用真实图标、设置页「保留上一次搜索结果」开关即时写配置并清空查询、截图选区角手柄拖动缩放与光标切换（`GetCursorInfo`：边框十字箭头/角手柄对角缩放/选区十字/选区外箭头）、F9 录屏选区→3 秒倒计时（琥珀框）→录制（红框+悬浮控制条）→暂停（橙框+继续）→点击标记开关→停止保存 MP4、Esc 取消倒计时、截图选区工具条「录屏」复用选区与 F9 停止；本轮最新改动已真机验证：暗色 Acrylic 模糊与新不透明度、顶栏拖动逐帧跟随窗口移动、空状态置顶笔记胶囊与底部快捷按钮完整显示、搜索框图钉按钮保存置顶笔记并在结果顶部常显、`app:` 真实应用图标与 `.lnk` 快捷方式图标、设置页仅显示索引状态/重建与排除规则、快捷键列表垂直对齐；本轮尚未人工验证：托盘右键菜单标题的实际观感（单测覆盖）、设置页删除/置顶笔记与结果行取消置顶/删除按钮的真机点击（单测覆盖）、Alt 中心缩放与 Shift 等比缩放的真机拖拽（单测覆盖）、麦克风真实采集与 AAC 音轨（本机无录音设备）、多显示器/高 DPI 下录屏叠加窗位置、浅色主题的透明度观感。本轮最新改动已真机验证：紧凑顶栏/页脚与页脚内存占用显示（约 195–210 MB 实时刷新）、搜索框「+笔记」保存普通笔记到 `notes.json`、配置启动自动生成 `config.backup.json`、F9 区域录屏控制条默认开启系统声音并可切换、停止后自动进入录屏管理页面（预览/元数据/格式胶囊/裁剪滑杆/画质/GIF 帧率/排除音轨均正常显示，拖动终点滑杆改变导出时长，实际导出 MP4 与 GIF 成功，排除音轨 MP4 导出成功）；本轮新增已真机验证：紧凑顶栏/页脚与内存徽章、托盘左键设为「设置」后点击托盘直接打开设置页、重新唤起清空输入并聚焦、搜索框在 640 宽度下「+笔记」/图钉/清空完整显示、cmd/PowerShell/Anaconda 结果显示真实图标、设置页索引无根目录、截图复制后工具条面板关闭且剪贴板得到 350×250 图像、无边框工具窗口样式（style 无 caption/frame，exStyle 含 TOOLWINDOW）与隐藏/唤起流程；本轮尚未人工验证：中文输入法真实上屏时 Enter 焦点保持（代码吞掉组合/上屏窗口内的 Enter 并有 180ms 上屏保护，未在真实中文输入法下重现）、收起瞬间未逐帧抓取确认闪现消失（已改为原生 SW_HIDE 且禁用 DWM 过渡）、真实麦克风与系统声音波形内容（本机无麦克风录音设备；系统声音采集链路已启动且音轨存在）、安装器覆盖/卸载保留配置的新脚本实际安装流程（未执行 NSIS 打包）、长时长 GIF 导出的耗时与观感。

## MVP 快捷键

> 以下全局热键均可在设置页「快捷键」自定义或清除；除默认 4 项外，保持唤醒、设置、切换主题、重建索引、检查更新、退出默认未绑定。

| 快捷键 | 功能 |
| :--- | :--- |
| `Alt + Space` | 呼出/隐藏搜索启动器（可自定义） |
| `F1` | 区域截图（选区、标注、复制/保存/贴图/录屏/OCR/二维码，可自定义） |
| `F3` | 将剪贴板图片贴到桌面（置顶贴图，可自定义） |
| `F9` | 开始/停止录屏（输出 MP4，可自定义） |
| `Enter` | 打开选中项 |
| `Ctrl + Enter` | 打开所在文件夹并选中 |
| `Ctrl + Shift + C` | 复制选中项完整路径 |
| `Space` | 预览选中项（图片/文本/视频首帧/文档/音频/压缩包等） |
| `Esc` | 关闭浮层/隐藏窗口 |
| 托盘右键 → `保持唤醒` | 选择关闭 / 30 分钟 / 1 小时 / 2 小时 / 5 小时 / 永久（勾选当前项，使用设置页选定的模式与时长） |
