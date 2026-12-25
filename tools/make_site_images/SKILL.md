---
name: craftools-site-images
description: Regenerate Craftools website images with the app's built-in off-screen renderer (--render, feature `render`). Use when the user asks to update / regenerate / refresh the screenshots, website images, or launcher / settings pictures. Triggers: 更新截图, 重新截图, 出图, 官网图, 网站图, 生成截图, site_images, make_site_images, --render, 更新官网图.
---

# Craftools 网站出图

把 Craftools 的界面画成 PNG，写到 `site_images/`，用于官网 `/craftools/` 展示。

图片由程序自己的绘制代码离屏生成：启动器画面与设置页都直接走真实界面的
`ui::render_ui`（与窗口内使用同一套 `ui_top_bar` / `ui_search_bar` / `ui_launcher` /
`settings::ui_settings` 绘制代码），只注入固定的示例应用状态与索引统计；不再使用
手写的旧版设置页模拟画面。出图只创建 egui 上下文并软件光栅化，不创建窗口、不启动
托盘、不读写 `config.json`，也不依赖桌面会话或屏幕分辨率。

## 和真正的窗口截图有什么区别

- 场景里的查询词、文件名、索引条目数（`820,000 条目`）、缓存大小（`34.4 MB`）
  都是固定示例数据，不读取本机文件；两轮出图结果一致，方便比对。
- 画面的玻璃、圆角、强调色、控件、图标与设置页布局来自当前代码，所以 UI 改动后
  重新出图就能看到新外观。
- 当前应用界面只有中文，因此中英文官网共用同一组中文界面图；不要用设计稿或
  旧版本截图替代。

## 前提

- Windows x64，Rust 工具链可用；不需要管理员权限或桌面会话。
- 出图需要 `render` feature（只编进调试产物，不进 release）：

```powershell
cargo build -p craftools-app --bin Craftools --features render
```

产物是 `target\debug\Craftools.exe`。脚本会检查它是否存在，缺失时提示先构建。

## 一条命令跑完全部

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
| `-Width N` | 逻辑宽度，默认 1100 |
| `-Height N` | 逻辑高度，默认 720 |
| `-OutDir PATH` | 输出目录，默认仓库根目录的 `site_images` |

它出 4 张：

| 文件 | 视图 | 说明 |
| --- | --- | --- |
| `craftools-screenshot-launcher-dark.png` | `launcher` | 启动器（深色液态玻璃） |
| `craftools-screenshot-launcher-light.png` | `launcher` | 启动器（浅色液态玻璃） |
| `craftools-screenshot-settings-dark.png` | `settings` | 设置页（深色） |
| `craftools-screenshot-settings-light.png` | `settings` | 设置页（浅色） |

产出在 `site_images/`（已 gitignore）。官网 `/craftools/` 只引用下面的文件名，
改名或新增图片时同步改页面里的展示位。

## 单张出图

```powershell
# 启动器，深色
.\target\debug\Craftools.exe --render out.png --view launcher --theme dark `
    --width 1100 --height 720 --scale 1.5

# 设置页，浅色，毛玻璃兜底（关闭液态玻璃）
.\target\debug\Craftools.exe --render out.png --view settings --theme light --frosted `
    --width 1100 --height 720 --scale 1.5
```

### 参数

| 参数 | 取值 | 含义 |
| --- | --- | --- |
| `<out.png>` | 路径 | 紧跟在 `--render` 后的输出文件 |
| `--view NAME` | `launcher` `settings` | 画启动器还是设置页，默认 `launcher` |
| `--theme NAME` | `dark` `light` | 深色 / 浅色，默认 `dark` |
| `--liquid` / `--frosted` | — | 液态玻璃 / 普通毛玻璃兜底，默认液态玻璃 |
| `--width N` | 320–4096 | 逻辑宽度，默认 860（脚本传 1100） |
| `--height N` | 240–4096 | 逻辑高度，默认 580（脚本传 720） |
| `--scale N` | 1–4 | 像素倍率，默认 1（脚本传 1.5） |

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
- 设置页：显示真实的「搜索索引」页（索引状态指标与排除规则卡片），左侧导航含「视频编辑」共 8 项，浅色主题「深/浅」按钮与顶部主题图标状态正确；
- 像素尺寸是否为 `逻辑尺寸 × scale`。

## 边界

- 不改 `config.json`、不写日志、不动自启项、不访问剪贴板、不捕获真实桌面。
- 场景中的文件、查询与统计数值是固定示例，不是本机真实数据。
- `render` feature 不进 release：`scripts/package-release.ps1`、`build.ps1` 与
  `.github/workflows/release.yml` 的 release 构建都不带它，`--render` 在 release
  产物中不存在。
