---
name: craftools-site-images
description: Regenerate Craftools interface screenshots and Microsoft Store posters with the app's built-in off-screen renderer (--render, feature `render`). Covers launcher, all 10 settings tabs, preview window and OCR/QR result window, plus 1920x1080 store posters. Use when the user asks to update / regenerate screenshots, website images, store listing screenshots or promotional posters. Triggers: 更新截图, 重新截图, 全界面截图, 出图, 官网图, 网站图, 生成截图, 商店海报, 宣传海报, 微软商店截图, Microsoft Store 截图, 上架图, site_images, make_site_images, make_store_posters, --render, 更新官网图.
---

# Craftools 界面截图与商店海报

把 Craftools 的界面画成 PNG，写到 `site_images/`，用于官网 `/craftools/` 展示与 Microsoft Store
上架；再从主界面与设置页截图合成 1920×1080 宣传海报，写到 `site_images/store/`。

图片由程序自己的绘制代码离屏生成：启动器、设置页、独立预览窗口与识别结果窗口都直接走
真实界面的 `draw_launcher_window` / `draw_settings_window` / `draw_preview_window` /
`draw_recognize_window`（与窗口内使用同一套绘制代码），只注入固定的示例状态、统计与合成
位图；不再使用手写的旧版模拟画面。出图只创建 D2D 设备并软件光栅化，不创建窗口、不启动
托盘、不读写 `config.json`，也不依赖桌面会话或屏幕分辨率。

## 覆盖的界面

| 窗口 | `--view` | 变体参数 | 覆盖内容 |
| --- | --- | --- | --- |
| 启动器（主界面） | `launcher` | — | 搜索结果、分类、状态徽章、Toast |
| 设置页 | `settings` | `--tab <tab>` | 全部 10 个页签：`appearance` 外观、`launcher` 启动器与书签、`index` 搜索索引、`capture` 截图与录屏、`video-editor` 视频编辑、`drop` LocalSend、`awake` 保持唤醒、`packs` 组件包、`shortcuts` 快捷键、`about` 关于与更新 |
| 独立预览窗口 | `preview` | `--content markdown\|image\|text` | Markdown 排版、图片预览、纯文本预览 |
| 识别结果窗口 | `recognize` | `--content ocr\|qr` | 文字识别·大爆炸分词、二维码识别 |

**不在此列**：截图选区浮层与标注工具条、录屏倒计时/控制条、贴图窗口、长截图 HUD 与系统
托盘右键菜单都是绑定真实屏幕、GDI 分层窗口或系统原生菜单的交互界面，无法离屏合成；如需
这些画面只能在真实桌面手动截取（按 AGENTS.md 第 5 条，结束后还原 `config.json` 与临时残留）。

## 和真正的窗口截图有什么区别

- 场景里的查询词、文件名、索引条目数（`820,000 条目`）、缓存大小（`34.4 MB`）、LocalSend
  设备、视频片段与 OCR 文本都是固定示例数据，不读取本机文件；两轮出图结果一致，方便比对。
- 视频编辑页的预览帧/胶片条与图片预览使用程序内合成的渐变帧（真实画面来自本机文件）。
- 画面的玻璃、圆角、强调色、控件、图标与各页布局来自当前代码，所以 UI 改动后重新出图
  就能看到新外观。
- 出图默认中文界面；需要英文界面图时，可在运行 `Craftools.exe --render` 或脚本前设置环境变量
  `CRAFTOOLS_UI_LANG=en-US`。中英文官网与商店共用同一组中文界面图时也不要改用设计稿或
  旧版本截图替代。

## 前提

- Windows x64，Rust 工具链可用；不需要管理员权限或桌面会话。
- 出图需要 `render` feature（只编进调试产物，不进 release）：

```powershell
cargo build -p craftools-app --bin Craftools --features render
```

产物是 `target\debug\Craftools.exe`。脚本会检查它是否存在，缺失时提示先构建。
合成海报另需 PowerShell 7（Windows 自带的 `System.Drawing`，无需额外安装）。

## 一条命令跑完全部界面截图

在仓库根目录执行：

```powershell
pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1
```

首次运行或刚改过界面时加 `-Build`，脚本会先构建带 `render` feature 的调试版：

```powershell
pwsh -NoProfile -File tools/make_site_images/scripts/make_site_images.ps1 -Build
```

脚本参数：

| 参数 | 含义 |
| --- | --- |
| `-Build` | 先执行 `cargo build -p craftools-app --bin Craftools --features render` |
| `-Scale N` | 每个逻辑像素画几个像素，1–4，默认 1.5；文件像素 = 逻辑尺寸 × N |
| `-Width N` | 启动器/设置页逻辑宽度，默认 1100 |
| `-Height N` | 启动器/设置页逻辑高度，默认 720 |
| `-OutDir PATH` | 输出目录，默认仓库根目录的 `site_images` |
| `-Set all\|site` | 默认 `all`：全部界面；`site`：只出官网 `/craftools/` 引用的 4 张历史文件 |

`-Set all` 产出：

| 文件 | 视图 | 逻辑尺寸 |
| --- | --- | --- |
| `craftools-screenshot-launcher-dark.png` / `-light.png` | 启动器（深色 / 浅色液态玻璃） | `Width × Height`（默认 1100×720） |
| `craftools-screenshot-settings-<tab>-dark.png` / `-light.png` | 设置页 10 个页签，`<tab>` 见表 | `Width × Height` |
| `craftools-screenshot-settings-dark.png` / `-light.png` | 兼容历史文件名，等同 `settings-index-*`（官网引用） | `Width × Height` |
| `craftools-screenshot-preview-<markdown\|image\|text>-dark.png` / `-light.png` | 独立预览窗口 | 640×560 |
| `craftools-screenshot-recognize-<ocr\|qr>-dark.png` / `-light.png` | 识别结果窗口 | 660×580 |

文件像素 = 逻辑尺寸 × `-Scale`（默认 1.5，例如 1100×720 → 1650×1080）。
产出在 `site_images/`（已 gitignore）。官网 `/craftools/` 只引用
`launcher-dark/light` 与 `settings-dark/light` 四个文件名，改名或新增图片时同步改页面里的展示位。

## 生成 Microsoft Store 宣传海报（多尺寸）

在出完界面截图后执行：

```powershell
pwsh -NoProfile -File tools/make_site_images/scripts/make_store_posters.ps1
```

参数：`-ImagesDir`（默认 `site_images`）、`-OutDir`（默认 `<ImagesDir>\store`）、
`-Preset all|wide|portrait|square|compact|logos`（默认 `all`）、`-LogoWidths`（默认 `300,150,70`）。
脚本用 System.Drawing 合成不透明 24 位 PNG，输出到 `site_images\store\`：

| 文件 | 素材 | 尺寸 | 用途 |
| --- | --- | --- | --- |
| `craftools-store-poster-main-1920x1080.png` | 启动器截图（`launcher-dark`） | 1920×1080 | 主界面横版商店宣传图 |
| `craftools-store-poster-settings-1920x1080.png` | 设置页截图（`settings-dark`，搜索索引页） | 1920×1080 | 设置界面横版商店宣传图 |
| `craftools-store-poster-main-720x1080.png` | 启动器截图 | 720×1080 | 主界面竖屏宣传图 |
| `craftools-store-poster-settings-1080x1080.png` | 设置页截图 | 1080×1080 | 设置界面方形宣传图 |
| `craftools-store-poster-main-584x800.png` | 启动器截图 + Ember / 商店版 OCR 卡片 | 584×800 | 主界面紧凑竖版商店宣传图 |
| `logos/craftools-logo-300.png` | `assets\icons\craftools-1024.png` | 300×300 | 商店 Logo（透明圆角，`-Preset logos` 或 `all`） |
| `logos/craftools-logo-150.png` | 同上 | 150×150 | 商店 Logo |
| `logos/craftools-logo-70.png` | 同上 | 70×70 | 商店 Logo |

海报版式：紫黑曜石渐变 + 珊瑚橙 / 琥珀金光晕背景与顶部渐变能量线（与 v0.9.6 Ember 余烬玻璃界面一致），左上品牌 Logo 与版本号（读取 `Cargo.toml` 的
`version`），右上「已上架 Microsoft Store」徽章；横版左侧为卖点标题、说明、2×2 功能卡片（秒搜、预览、截图 OCR、找鼠标 / 找鼠标、Ember 主题、10 个页签、商店版内置 OCR）与功能标签，右侧为带暖色描边与阴影的真实界面截图卡片，设置海报使用「快捷键与找鼠标」页签；竖屏与方形为上文下图，底部为信任说明与官网地址。海报里的标题/卖点文案在脚本各
`Draw-Poster*` 调用处维护；涉及功能增减时同步更新，不要写应用未提供的能力。
`-Preset wide` / `portrait` / `square` / `compact` 可单独重出某一版式，`-Preset logos` 只重出 Logo。宽版海报新增依赖 `site_images/craftools-screenshot-settings-shortcuts-dark.png`（由 `make_site_images.ps1` 一并生成）。

Microsoft Store 截图要求（提交前自查）：PNG、不含透明通道、至少 1366×768、推荐 1920×1080
（16:9）；画面必须来自真实应用界面——两张海报均以真实界面离屏渲染图为素材，可直接上传；
也可同时上传 `site_images\` 中的原始界面截图作为补充。

## 单张出图

```powershell
# 启动器，深色
.\target\debug\Craftools.exe --render out.png --view launcher --theme dark `
    --width 1100 --height 720 --scale 1.5

# 设置页某个页签，浅色，毛玻璃兜底（关闭液态玻璃）
.\target\debug\Craftools.exe --render out.png --view settings --tab video-editor --theme light --frosted `
    --width 1100 --height 720 --scale 1.5

# 预览窗口：Markdown / 图片 / 纯文本
.\target\debug\Craftools.exe --render out.png --view preview --content markdown --theme dark

# 识别结果窗口：OCR 文字大爆炸 / 二维码
.\target\debug\Craftools.exe --render out.png --view recognize --content ocr --theme dark
```

### 参数

| 参数 | 取值 | 含义 |
| --- | --- | --- |
| `<out.png>` | 路径 | 紧跟在 `--render` 后的输出文件 |
| `--view NAME` | `launcher` `settings` `preview` `recognize` | 画哪个窗口，默认 `launcher` |
| `--tab NAME` | `appearance` `launcher` `index` `capture` `video-editor`（别名 `video`） `drop`（别名 `localsend`） `awake` `packs` `shortcuts` `about` | 仅 `--view settings`，默认 `index` |
| `--content NAME` | `markdown` `image` `text`（预览）；`ocr`（别名 `text`） `qr`（识别） | 仅 `--view preview\|recognize` |
| `--theme NAME` | `dark` `light` | 深色 / 浅色，默认 `dark` |
| `--liquid` / `--frosted` | — | 液态玻璃 / 普通毛玻璃兜底，默认液态玻璃 |
| `--width N` | 320–4096 | 逻辑宽度，默认随视图：启动器 860、设置 980、预览 640、识别 660 |
| `--height N` | 240–4096 | 逻辑高度，默认随视图：启动器 580、设置 680、预览 560、识别 580 |
| `--scale N` | 1–4 | 像素倍率，默认 1 |

`--render` 在 `main` 初始化日志、单实例、配置和窗口之前处理，跑完即退出，不碰
`%LOCALAPPDATA%\Craftools`、不注册热键、不留下进程。

## 同步到官网

官网 `toputils-web` 的 `/craftools/` 页面把图片放在
`apps/main/public/craftools/`，页面文件是
`apps/main/src/pages/craftools.astro` 与 `apps/main/src/pages/en/craftools.astro`。
在 `toputils-web` 同级时执行：

```powershell
Copy-Item site_images\craftools-screenshot-*.png `
    ..\toputils-web\apps\main\public\craftools\ -Force
```

然后重新构建官网并核对图片引用与页面文案：

```powershell
pnpm --dir ..\toputils-web --filter @toputils/main build
```

## 出完图之后

**自己看一眼图。** 出图命令成功不等于画面正确：文字溢出、卡片压住文字或主题开关
状态不对都要靠看发现。重点检查：

- 启动器：搜索框、结果列表是否完整，深/浅主题文字对比度是否可读（预览为独立窗口，不在启动器截图内）；
- 设置页：每个页签都显示对应内容——`index` 有索引状态指标与排除规则、`video-editor` 有合成预览帧与双片段时间轴、`drop` 有运行状态与附近设备、`packs` 显示三个「已内置」组件包、`shortcuts` 有全局快捷键列表、`about` 有 Logo 与版本信息；浅色主题「深/浅」按钮与顶部主题图标状态正确；
- 预览窗口：Markdown（标题/表格/代码块/链接）、图片（合成渐变帧 + 「用系统程序打开」）、纯文本（日志行）；
- 识别窗口：OCR 显示「识别引擎：PP-OCRv6」与词块区，二维码页显示「打开链接」按钮；
- 海报：四张（1920×1080 横版两张、720×1080 竖屏、1080×1080 方形）文字无截断、说明换行整齐、
  功能标签不压住截图标题胶囊、截图卡片不出画布、版本号与 `Cargo.toml` 一致；
- Logo：`logos/craftools-logo-{300,150,70}.png` 尺寸正确、四角透明、边缘清晰；
- 像素尺寸是否为 `逻辑尺寸 × scale`。

## 边界

- 不改 `config.json`、不写日志、不动自启项、不访问剪贴板、不捕获真实桌面。
- 场景中的文件、查询与统计数值是固定示例，不是本机真实数据。
- `render` feature 不进 release：`scripts/package-release.ps1`、`build.ps1` 与
  `.github/workflows/release.yml` 的 release 构建都不带它，`--render` 在 release
  产物中不存在。
- `site_images/` 已 gitignore；海报与截图是构建/上架产物，不提交到仓库。
