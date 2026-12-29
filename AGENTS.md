# 绝对规范

1. 本绝对规范由项目所有者维护。未经明确要求，禁止修改其中任何内容，必须严格遵守。
2. 不得主动推送、不得执行任何改变仓库历史的写操作。推送单次授权有效，后续仍需另行确认。
   - 每次开始改动前先探测远端是否有更新需要拉取：执行 `git fetch` 并检查 `HEAD..@{u}` 是否存在新提交；有则先用 `git stash` 暂存本地未提交改动，再拉取合并（优先 `git pull --ff-only`，无法快进时用合并提交而非 rebase），随后恢复暂存并确认无冲突，再开始本次改动。不得丢弃或覆盖本地改动。
3. 所有改动先分级（见「改动分级」），按级别决定是否事前确认、是否需要探针；L1/L2 执行完必须主动提醒复核，不得静默结束。
4. 未经明确要求，不得主动执行 `--release` 完整构建、NSIS 打包、安装/卸载测试或长时间 GUI 自动化；每次改动后做静态分析与最小必要验证（`cargo check` / `cargo test` / `cargo clippy`）。`--release` 只用于出包。
5. 验证优先用机器可判定的手段，按此顺序：① `#[test]` 覆盖算得出的部分（查询解析、索引格式、配置与热键、更新器哈希、zip 安全、BGRA/颜色换算、状态机）；② 用内置离线/CLI 探针覆盖真实文件与编码链路（`craftools-index-cli`、`record_selftest`，见「测试与验证」）；③ 以上都不成立才申请 GUI 自动化。跑过 GUI 验证必须还原 `%LOCALAPPDATA%\Craftools\config\config.json`、清理贴图/浮层残留与测试产生的临时文件、结束测试进程，不留下测试状态。
6. Rust 主实现不引入 WebView2 / Electron / .NET / 第三方 UI 框架；`egui/eframe` 为 ADR-002 已批准的既有启动器 UI 例外。新增依赖前须给出用途、体积、许可证与替代方案评估，经确认后加入。
7. 界面展示与设置开关必须反映能力可用性：读不到的能力/数据一律不展示，对应开关置为 disable，适用于设置界面所有开关（例如组件包未安装时不展示 OCR 能力、录屏音频未实现时不提供可用开关）。
8. 本项目是从零独立实现的 MIT 仓库，不包含、不复制 Tools3000（GPL-3.0）的任何源码或资源；外部产品（Everything / Snipaste / ShareX / Glance 等）只参照公开产品形态与思路，禁止复制代码。

补充：遇到权限相关问题时应终止并向所有者求助，不要反复尝试；其他问题尝试第二种方案仍未解决时，立即终止并汇报现状，由所有者决定。记录每轮会话耗时，超过 10 分钟时在返回时说明耗时点并提出优化建议。

---

# 改动分级

0. 三级，只有 L3 需事前确认；未指定级别一律按 L3。
   - **L1 免确认、免探针**：UI 布局与文案、主题色值、SVG 图标、动画曲线、日志措辞、注释、测试补充。改错了只影响观感。直接做，做完提醒复核。
   - **L2 做完汇报、按需探针**：采集容错分支、单模块内部重构、性能优化、非契约类设置项、构建与测试脚本。改错了重装即可恢复。不确定可行性时先说明，由所有者决定是否要探针。
   - **L3 事前确认、通常需探针**：`crates/craftools-core/src/config.rs`（配置结构）、`updater.rs`、`single_instance.rs`、`scripts/**`（打包/安装器）、`docs/ARCHITECTURE.md` §3 接口契约、`docs/INDEX_FORMAT.md` 二进制与 manifest 格式、任何跨 crate 接口变更 / 新增依赖 / 对外契约与升级路径。先在回复里给出改动点、影响面、风险、验证方式；涉及平台能力或未知 API 的，先做 demo 探针验证可行性。
   - 由所有者指定级别；未指定一律按 L3。
   - 探针约束：优先复用 `craftools-index-cli`、`record_selftest` 与临时目录单测；确需新建探针时放根目录 `demo/`，完全独立运行、不依赖主程序、不自动清理；`demo/` 下编译产物（`*.exe`、`*.pdb` 等）不进入检索与阅读范围。

---

# 改动收尾

9. 改动完成后按此顺序收尾，不跳步：
   ① 在回复里整理改动点：首行写「改了什么 + 为什么现在改」，其后写影响面、验证结果、「之前错在哪、现在为什么对」；这些信息也应体现在 commit 中，不写「更新了 X 文件」这类无信息量描述。
   ② 若本次改动触及已有文档所描述的用户可见行为、模块边界或已被证伪的内容，同步更新该文档；**不为此新建文档**。
   ③ 等所有者确认。
   ④ 确认后按功能点分条提交，**一条提交只做一件事**：不把多个无关改动塞进同一条，也不把一件事拆成一串中间态提交。
   ⑤ 不推送。
10. 文档仅作留档，不是执行依据。**一律以代码实现和测试为准**；文档与代码冲突时以代码为准，暂存冲突点到临时目录，在确认功能点之后更新文档时把修复合并进去。版本号口径见 `docs/release-notes.md` 顶部维护说明。

---

# 测试与验证

11. 测试即规格：测试名必须是一句可读的行为断言，不是被测函数的名字。
    - 好：`excluded_dir_changes_ignored_without_delta_explosion`、`sha256_mismatch_is_rejected_without_installing`、`zip_slip_entries_are_rejected`
    - 差：`test_search`、`test_updater`、`it_works`
    一句话说不清的行为拆成多个测试，不在测试体内堆注释。
12. 需真实硬件/桌面/剪贴板才能验证的，用 `#[ignore]` 标注并写明条件（真机、显示器会话、会覆盖系统剪贴板）；当前 6 个在 `crates/craftools-capture/src/smoke.rs`，运行方式 `cargo test -p craftools-capture -- --ignored --test-threads=1`。默认测试集必须在无特权环境全绿。
13. 模块级 `//!` 写设计意图与取舍，回答「为什么这样而不那样」（阈值为何是该值、边界为何如此、之前错在哪、GDI 采集为何在锁屏下会失败），不复述代码已表达的「做了什么」。
14. 离线验证通道须保持可用，并在回复中如实报告实际执行的命令与结果：
    - `cargo test --workspace`、`cargo clippy --workspace --all-targets`、`cargo check -p <crate>`；
    - `craftools-index-cli`（`build` / `search` / `stats`，见 `crates/craftools-index/src/bin/index_cli.rs`）验证索引构建、缓存体积与查询延迟；
    - `record_selftest`（`crates/craftools-record/src/bin/record_selftest.rs`，输出目录可用 `CRAFTOOLS_RECORD_SELFTEST_DIR` 覆盖）验证 Media Foundation H.264 编码链路；
    - 本项目暂无 `--render` 离屏出图能力；涉及 UI 的改动若单测覆盖不足，须显式申请真机验证并在回复中说明「已真机验证」或「尚未人工验证」，不得把未验证项写成已通过。
15. 特殊要求：为兼容上下文读写限制，主动把长文本读写分为小块操作，避免触发 `Invalid function_call arguments: EOF while parsing a string` 一类截断。
16. 整理改动并更新文档：当所有者明确要求「整理改动、更新文档」时，整理当前所有改动，更新所有受影响文档（`docs/` 下模块文档、`docs/release-notes.md`、`README.md`）。要点：`release-notes.md` 保留完整历史，**已发布版本条目只读**；改动只写入**当前待发布版本**（版本号已定用 `## vX.Y.Z（待发布）`，未定用 `## 未发布`）。`README.md` 的「近期更新」只保留**线上最新版 + 当前待发布版**两个版本。
17. **提交与推送身份**：所有提交、合并与推送一律使用本地身份（author 与 committer 都要），没有的话要求提供。禁止使用 Claude / AI 助手身份，禁止在提交信息或 PR 描述里添加 `Co-Authored-By: Claude ...`、`Generated with Claude Code` 等署名行。

---

# 项目背景

Windows 10（1809+）/ Windows 11 x64 原生桌面效率工具，单进程常驻托盘：秒搜启动器（`Alt+Space`）、预览（`Space`）、截图/标注/贴图（`F1` / `F3`）、录屏（`F9`）、保持唤醒、可选组件包与手动更新，全部离线优先，不请求管理员权限。

- 最新发布版本 tag每次从远程仓库拉取，tag 之后有健壮性加固、NSIS 安装器与界面重构等待发布改动；MIT 许可。
- 源码按 7 个 crate 划分（`Cargo.toml` workspace，`edition = 2021`）：
  - `crates/craftools-core`：`config.rs` / `hotkeys.rs` / `paths.rs` / `logging.rs` / `single_instance.rs` / `awake.rs` / `updater.rs`；
  - `crates/craftools-index`：`format.rs`（20 B 记录 + 名字池，分块 mmap）/ `builder.rs` / `query.rs` / `delta.rs` / `watcher.rs` / `reconcile.rs` / `rules.rs` / `engine.rs`；契约见 `docs/ARCHITECTURE.md` §3.2 与 `docs/INDEX_FORMAT.md`；
  - `crates/craftools-capture`：区域截图浮层、标注、剪贴板（CF_DIB + PNG）、保存 PNG、置顶贴图；Win32/GDI + Direct2D 类型，浮层与贴图在独立线程；
  - `crates/craftools-record`：GDI BitBlt + Media Foundation SinkWriter H.264 → MP4，MVP 无音频；
  - `crates/craftools-packs`：manifest / 下载 / 本地 zip 导入 / SHA-256 / 安全解压 / 原子安装卸载，纯 Rust；
  - `crates/craftools-icons`：41 个自绘 24×24 单色 SVG，`include_str!` 嵌入 + `resvg` 光栅化，egui 与 GDI 共用；
  - `crates/craftools-app`：托盘、全局热键、egui 启动器/设置/预览、DWM 亚克力与液态玻璃、`--settings` 参数；模块见 `src/main.rs` 的 `mod` 列表。
- 数据与配置路径：`%LOCALAPPDATA%\Craftools\config\config.json`、`index\`、`packs\`、`logs\craftools.log`、`update\`；默认截图 `%USERPROFILE%\Pictures\Craftools\Screenshots`，默认录屏 `%USERPROFILE%\Videos\Craftools\Recordings`。
- 文档口径与索引见 [`docs/README.md`](docs/README.md)，架构与接口契约见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)，决策见 [`docs/DECISIONS.md`](docs/DECISIONS.md)。

## 不可动

- 不得修改 TopUtils 后端接口、数据库、支付与发码流程（除非另行确认并单独立项；当前 Craftools 不联网上报、无账号体系）。
- 保持 MIT 许可与原创实现；不得引入 Tools3000 源码或 GPL 传染性资产。
- 不请求管理员权限、不安装 Windows 服务、不写 HKLM；索引与更新器对外契约（缓存格式、资产命名 `Craftools-v<version>-win-x64.zip` + `SHA256SUMS.txt`、单实例 `Local\Craftools_SingleInstance`）变更均属 L3。
- `config.json` 全字段 `#[serde(default)]` + `CONFIG_VERSION` 兼容旧配置；解析失败只写 WARN 并回退默认，不覆盖原文件。

## 开发环境

Windows x64；Rust 1.85+（MSVC 工具链）；MSVC BuildTools 2022 + Windows SDK；NSIS 3.x 仅用于出安装包。

```powershell
# 构建与检查
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
cargo build -p craftools-app

# 离线探针与打包（打包需明确授权）
cargo run -p craftools-index --bin craftools-index-cli -- search <query> --data <dir> --bench
cargo run -p craftools-record --bin record_selftest
pwsh -NoProfile -File .\scripts\test.ps1
```

直连 crates.io 很慢时，在 cargo 子命令前加一次性镜像覆写（不写入任何配置文件）：
`cargo --config 'source.crates-io.replace-with="rsproxy-sparse"' --config 'source.rsproxy-sparse.registry="sparse+https://rsproxy.cn/index/"' test --workspace`，或给脚本传 `-Mirror`。

## 未完成代办事项

如果所有者没有主动说要做什么而是问「要做什么」，从 `README.md` 的「当前状态」中「尚未包含 / 尚未人工验证」条目、`docs/PRD.md` §3.2「后续里程碑」与 `docs/MVP.md` 的后续里程碑中选取并确认优先级。

## Agent skills

### 文档口径与索引

本仓库文档维护规则、索引与状态标记见 [`docs/README.md`](docs/README.md)；版本发布日志口径见 [`docs/release-notes.md`](docs/release-notes.md)。
