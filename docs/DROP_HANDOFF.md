# 文件互传（LocalSend v2.2）能力层交接文档

> 状态：**历史交接文档（M1 能力层 API / 事件语义参考，2026-12-26）；M2 界面、配置、托盘与设置页接入已由 `main` 在 v0.9.1 完成，见 [`ARCHITECTURE.md`](ARCHITECTURE.md) §4.5 与 [ADR-057](DECISIONS.md)；M3 内置网页互传未实现；尚未与真实 LocalSend 设备真机互通验证（尚未人工验证）**。
> 设计依据见 [`DROP_DESIGN.md`](DROP_DESIGN.md)。本文 §4.7/§6 的配置字段与接入步骤是 M2 实施前的历史建议；当前实际实现以 `crates/craftools-app/src/drop.rs`、`docs/ARCHITECTURE.md` 与 ADR-057 为准，不要按本文重复接入。

## 1. 已完成与未完成

### 已实现（crate `crates/craftools-drop`）

- 本机身份：`data_dir/cert.der` + `data_dir/key.der`（ECDSA P-256 自签证书），指纹 = 证书 DER 的 SHA-256 小写十六进制；重启后指纹不变。
- HTTPS（默认）与 HTTP 服务端：基于 `std::net::TcpStream` + `rustls` 自写的最小 HTTP/1.1 服务端，实现
  `POST /api/localsend/v2/register`、`POST /prepare-upload`、`POST /upload`、`POST /cancel`、`GET /info`；
  其它路径 404，`GET /` 返回 404（网页互传不在 M1）。
- HTTPS 客户端：`ureq` + 自定义 rustls 证书校验器；已知指纹严格 pin，首次发现接受自签证书并记录实际证书指纹；明文 HTTP 需 `allow_legacy_http` 或服务端自身 `encryption=false`。
- 发现：UDP 多播 `224.0.0.167:<port>` Announcement（15 s 周期，60 s 过期），按网卡设置多播出口；收到 Announcement 后单播 `/register` 应答，失败回退多播 `announce:false`；`RefreshDevices` 触发按网卡掩码的并发 16 路 `/register` 回退扫描（大网段截断到本机 `/24`，最多 254 候选）。
- 发送：流式 SHA-256 预计算（256 KiB 块）→ `prepare-upload` → 默认 2 路并发流式上传（64 KiB 块）→ 422 自动重试一次；失败/取消调用 `/cancel`；支持部分接受（未获 token 的文件进入 `skipped_files`）与 204 无需传输。
- 接收：同一时间只允许一个活动会话；默认每次接收等待人工确认（最长 60 s 自动拒绝）；PIN 校验（4–8 位数字，按 IP 60 s 窗口 5 次失败后 429）；磁盘余量检查；文件名净化（拒绝绝对路径/盘符/`..`、替换非法字符、保留设备名加 `_`、末尾空格/点裁剪）；随机 `.craftools-part` 落盘、SHA-256 校验（不符返回 422 且删除临时文件）、`create_new` 占位 + rename 发布，重名自动 `name (1).ext`，绝不覆盖已有文件。
- 进程模型：单进程内线程（TCP 监听 1、工作线程 8×512 KiB 栈、UDP 发现 1、应答 1、维护 1）；`shutdown()` 停止监听、释放端口并唤醒等待确认请求；可重复调用。
- 离线验证：单元/协议测试 24 个、回环集成测试 9 个、`drop_selftest` 5 步。

### 尚未实现 / 不在 M1 范围

- **M2 界面接入**：已由 `main` 在 v0.9.1 完成（`AppConfig.drop_*` 字段、`craftools-app/src/drop.rs` 生命周期与事件泵、设置页「LocalSend」分组、接收确认小窗与文字消息预览；见 ARCHITECTURE §4.5 与 ADR-057）。
- **M3 内置网页互传**（反向下载 + 浏览器上传）：`download` 固定为 `false`，不要展示「网页链接/二维码分享」入口。
- **`devices.json` / `history.json` 持久化**：M1 只持久化证书/私钥；设备表与进度仅在内存中，进程重启后重新发现。UI 历史页若需要，需在 M2 补充持久化与读取接口（或明确暂不展示历史）。
- **真实设备互通**：尚未与 Android/iPhone/Windows 官方 LocalSend 真机走查；协议兼容性目前只由回环测试与协议规范保证。

## 2. 依赖与边界

- 新增 workspace 成员：`crates/craftools-drop`（不依赖 `craftools-app` / `craftools-core`）。
- 新增/提升依赖（均已在 `Cargo.lock`）：
  - `rcgen 0.13.2`（MIT OR Apache-2.0，`default-features=false, features=["ring"]`）生成自签证书；
  - `rustls 0.23`（Apache-2.0 OR ISC OR MIT，原经 `ureq` 间接引入，现为直接依赖）服务端 TLS 与自定义指纹校验；
  - `ureq 2.12`（已有）、`windows 0.58`（已有，仅新增 IpHelper/Ndis/WinSock/Security_Cryptography/Storage_FileSystem 特性）。
- 未引入 tokio/hyper/tiny_http；未引入新的 GPL 资产；未复制官方 LocalSend 或 nekodrop 源码。

## 3. 公共 API 速查（以 `crates/craftools-drop/src/lib.rs` 导出为准）

### 3.1 `DropOptions`

```rust
pub struct DropOptions {
    pub device_name: String,        // 空白时服务回落为 "Craftools"
    pub port: u16,                  // 默认 53317
    pub bind_addr: IpAddr,          // 正式接入传 0.0.0.0；测试/自测传 127.0.0.1；仅支持 IPv4
    pub receive_dir: PathBuf,
    pub data_dir: PathBuf,
    pub require_confirm: bool,      // 默认 true
    pub pin: Option<String>,        // None 或 4–8 位数字；空串启动时归一化为 None
    pub encryption: bool,           // 默认 true
    pub allow_legacy_http: bool,    // 默认 false；是否允许作为客户端访问明文 HTTP 对端
}
```

可用 `DropOptions::new(device_name, receive_dir, data_dir)` 得到默认值后覆盖 `port`/`bind_addr`/`pin` 等字段。

### 3.2 `DropService`

| 方法 | 行为与注意 |
| :--- | :--- |
| `start(opts, events: Sender<DropEvent>) -> Result<DropService>` | 创建目录、加载/生成本机证书、绑定 TCP+UDP 端口并启动线程；端口占用时通过 `events` 发 `Status(PortInUse { port })` 后返回 `Err`（错误文案含“占用/监听”）。证书损坏、PIN 格式非法、端口为 0 也会返回 `Err`。 |
| `snapshot() -> DropSnapshot` | 线程安全快照：`status`、`local_alias`、`local_fingerprint`、`devices`、`active_incoming`、`outgoing`、`incoming`。适合 UI 定时刷新/首帧填充。 |
| `command(DropCommand)` | 非阻塞投递命令；发送、扫描均在后台线程执行。 |
| `shutdown()` / `Drop` | 幂等；设置关闭时发 `Status(Stopped)`；会 join 内部线程（无活动连接时 < 1 s；有活动连接时最多等待连接读写超时，建议在关闭开关/退出流程中调用）。 |
| `register_peer(ip, port, protocol, expected_fingerprint) -> Result<DeviceInfo>` | **阻塞网络调用**（2 s 超时），主动向对端 `/register` 并写入设备表；用于未来「手动输入 IP」入口、回环测试与自测。不要在 UI 主线程直接调用。`protocol` 为 `"https"` 或 `"http"`；HTTP 需 `allow_legacy_http || !encryption`。 |
| `probe_port_available(port) -> bool` | 同时探测 TCP 与 UDP `0.0.0.0:port` 是否可绑定；用于设置页保存前提示/禁用入口，注意它不能区分“被 LocalSend 占用”和“被其他程序占用”。 |

### 3.3 事件 `DropEvent`

| 事件 | 语义 |
| :--- | :--- |
| `Status(DropStatus)` | `Listening { port, encrypted }` / `Stopped` / `PortInUse { port }` / `FirewallLikelyBlocked`（**当前未主动发出**，保留给后续探测；UI 可用帮助文案说明防火墙限制，不要伪造已检测状态）。 |
| `DeviceFound(DeviceInfo)` | 首次发现或设备身份字段（别名/型号/类型/版本/指纹/端口/协议/IP）变化时发出；仅 `last_seen` 刷新不发事件，需定时 `snapshot()` 更新时间。 |
| `DeviceLost(fingerprint)` | 设备超过 60 s 未刷新被维护线程移除。 |
| `IncomingRequest(IncomingRequest)` | 仅 `require_confirm=true` 时发出，表示有待确认的接收；`deadline_unix` 为 Unix 秒（约 60 s 后超时自动拒绝）。`require_confirm=false` 时**不发此事件**，直接进入上传/进度事件。 |
| `Progress(TransferProgress)` | 进度节流约 100 ms 一条；`direction` 为 `Outgoing` 时 `session_id` 是**本地 transfer_id**（用于 `CancelSession`），`Incoming` 时是协议 `sessionId`；含 `file_name`、`bytes_done`、`bytes_total`、`speed_bps`。准备/哈希阶段也会发 Outgoing 进度（`bytes_done` 到 `bytes_total` 表示哈希完成，不代表已开始上传）。 |
| `IncomingFinished { session_id, files, ok, error }` | 接收会话终态（成功/拒绝/超时/取消/空闲超时/服务关闭均只发一次）；`files` 为落盘后的最终路径（失败/拒绝时为空）。 |
| `OutgoingFinished { session_id, ok, error, skipped_files }` | 发送终态；`session_id` 同 Outgoing 进度；`skipped_files` 为接收方未接受的文件名（部分接受或 204 无需传输时列出）；`error` 为中文提示，含协议状态码。 |
| `HistoryUpdated` | 当前 M1 不发送（历史持久化未实现），UI 不要依赖。 |

### 3.4 命令 `DropCommand`

- `AcceptIncoming(session_id)`：整单接受当前等待确认的会话（当前实现不支持逐文件勾选）。
- `RejectIncoming(session_id)`：拒绝等待确认的会话。
- `SendFiles { device_fingerprint, files, pin }`：向设备表中已发现设备发送文件；`pin` 为 `None` 时不带 PIN。每次调用产生新的本地 `transfer_id`。
- `CancelSession(id)`：先按本地 `transfer_id` 取消发送；否则按协议 `session_id` 取消已接受的接收会话。准备/等待对端确认阶段取消会等到 prepare 返回后清理对端会话；哈希与上传阶段在下一读取块生效。
- `RefreshDevices`：异步触发一次网段回退扫描（并发 16，不阻塞调用方；进行中重复调用会被忽略）。

### 3.5 发送失败文案映射（UI 可按前缀/关键词识别）

| 情况 | `OutgoingFinished.error` 特征 |
| :--- | :--- |
| 需要/错误 PIN（401） | 含 `需要 PIN 或 PIN 错误（401）`；接收端未创建会话，可提示输入 PIN 后重新 `SendFiles` |
| 被拒绝（403） | 含 `接收方拒绝接收（403）` |
| 正忙（409） | 含 `接收方正忙，已有其他传输会话（409）` |
| 校验失败（422） | 含 `文件校验失败（422）`（自动重试一次后仍失败） |
| 频率限制（429） | 含 `请求过于频繁，请稍后重试（429）`；接收端同一 IP 60 s 内 5 次错误/缺失 PIN 后触发 |
| 用户取消 | 含 `已取消` |
| 网络/证书/文件问题 | `连接对端失败: ...`、`证书指纹...`、文件读取/变化等 `anyhow` 错误链 |
| 找不到设备/空文件/非普通文件 | `未找到目标设备`、`没有选择要发送的文件`、`只能发送普通文件` 等 |

注意：401 的缺失 PIN 尝试也会计入接收端限流计数，UI 应避免连续盲目重试。

## 4. 界面接入步骤（历史方案，按合并后的 `feat/d2d-ui` 架构落地；M2 实际已由 `main` 完成，见 ADR-057）

### 4.1 生命周期

1. 读取配置（见 §4.7）；`drop_enabled=false` 时**不启动服务、不建 socket、不展示发送入口**。
2. 开启时构造 `DropOptions` 并调用 `DropService::start(opts, tx)`；建议在后台线程完成启动（证书生成、端口绑定），成功后把服务句柄交给 UI 状态。
3. `start` 返回 `Err`：读取期间收到的 `Status(PortInUse)` 或错误文案，显示「端口 53317 被占用（可能已运行 LocalSend）」并把总开关/发送入口置为不可用；不要静默忽略，也不要自动改端口或提权。
4. 用户修改设备名、端口、接收目录、PIN、加密开关后需要 `shutdown()` 旧服务并用新 `DropOptions` 重启（`DropOptions` 启动后不可变）。
5. 关闭总开关或应用退出时调用 `shutdown()`；`Drop` 也会兜底调用，但显式调用更可控。

### 4.2 事件泵

- 创建 `std::sync::mpsc::channel::<DropEvent>()` 传给 `start`；在 UI 的事件循环/定时器中 `try_recv()` 排空事件并更新界面状态（或转发到现有 `AppEvent` 队列）。
- 收到 `IncomingRequest` 时弹接收确认框；收到 `IncomingFinished`/`OutgoingFinished` 时关闭进度、显示通知/错误；所有 UI 状态必须可从 `snapshot()` 重建（首帧、重绘）。
- 不要在主线程调用 `register_peer`；`start` 与 `shutdown` 也不要在高频绘制帧中调用。

### 4.3 附近设备列表

- 数据源：`snapshot().devices`（按别名排序）与 `DeviceFound`/`DeviceLost` 增量更新。
- 展示别名、设备类型/型号、IP、协议（`https`/`http`）、最近发现时间；所有文案必须按纯文本渲染，不信任设备别名中的任何富文本/控制字符（crate 已拒绝控制字符，但 UI 仍需防超长文本截断）。
- 「刷新」按钮发 `DropCommand::RefreshDevices`；扫描可能需要数秒（每网卡最多 254 个地址、16 并发、单个 500 ms 超时），期间只显示刷新中状态，不要阻塞 UI。
- 空列表时说明需与对端处于同一局域网/对端已打开 LocalSend/防火墙可能拦截；不要展示假的离线设备或不可用按钮。

### 4.4 发送文件

1. 用户选中设备后调用系统文件对话框（仅普通文件；crate 会再校验存在性、普通文件、文件名 ≤ 255 字节、最多 1000 个）。
2. 发送 `DropCommand::SendFiles { device_fingerprint: 设备.fingerprint, files, pin: None }`。
3. 进度：按 `Progress.direction == Outgoing` 的 `session_id`（本地 transfer_id）聚合展示；`CancelSession(transfer_id)` 取消。
4. 终态：`OutgoingFinished`；`ok=false` 按 §3.5 映射错误；若错误含 `401`，弹出 PIN 输入框，拿到 PIN 后**重新调用 `SendFiles`**（新的 transfer_id）；用户取消输入则结束。若 `skipped_files` 非空，按文件列表提示「以下文件未被接收」。
5. 发送入口只在服务运行且设备存在时可用；端口冲突/未开启时隐藏或禁用。

### 4.5 接收确认

- 仅在 `require_confirm=true`（默认）时出现 `IncomingRequest`：展示发送方别名/IP/短指纹（如指纹前 8 位 + `…`，完整值可在 tooltip/详情）、文件列表（原始 `file_name`、大小、类型）、可选 PIN 提示、截止倒计时（`deadline_unix`）。
- 用户确认 → `AcceptIncoming(session_id)`；拒绝/关闭/按 Esc → `RejectIncoming(session_id)`。当前实现是**整单接受/拒绝**；若产品需要逐项勾选，需扩展 crate 公共 API（例如带 file_ids 的接受命令）并补测试，不要在 UI 侧假装支持。
- 超时（60 s）或取消后 crate 会发 `IncomingFinished { ok:false }` 并关闭确认框；不要在客户端再自行重复发送拒绝。
- 接收完成弹通知，不自动打开/执行收到的 `.exe/.ps1/.bat/.lnk` 等文件；`IncomingFinished.files` 可提供「打开所在文件夹」入口。

### 4.6 进度与取消

- Incoming 进度来自 `Progress.direction == Incoming`（协议 session_id）与 `snapshot().incoming`；Outgoing 进度与 `snapshot().outgoing`。
- `bytes_done == bytes_total` 事件会先出现；最终是否成功以 `IncomingFinished`/`OutgoingFinished` 为准。
- 取消发送用本地 transfer_id；取消已接受的接收会话可用协议 session_id（通常由发送方 `/cancel` 触发，不需要 UI 单独按钮）。

### 4.7 配置与界面项（接入时按 `DROP_DESIGN.md` §8.1 执行，属 L3 需确认）

建议配置字段（全部 `#[serde(default)]`，`CONFIG_VERSION` 保持 1，解析失败仍只 WARN 回退默认、不覆盖原文件）：

```rust
pub drop_enabled: bool,                 // 默认 false
pub drop_device_name: Option<String>,   // None ⇒ 计算机名（空时 crate 回落 Craftools）
pub drop_port: u16,                     // 默认 53317
pub drop_receive_dir: Option<String>,   // None ⇒ %USERPROFILE%\Downloads\Craftools
pub drop_require_confirm: bool,         // 默认 true
pub drop_pin: Option<String>,           // 默认 None；空串视同 None，仅 4–8 位数字
pub drop_encryption: bool,              // 默认 true
```

- `data_dir` 固定为 `%LOCALAPPDATA%\Craftools\drop`（证书/私钥；未来持久化也放这里）。
- 托盘可选菜单项值新增 `"drop"`，显示名「互传」，默认不勾选、不绑定全局热键；入口只在服务可用时展示。
- 设置页「局域网互传」分组：总开关、设备名、接收目录、接收前确认、PIN、加密传输开关、状态行、附近设备列表 + 刷新 + 每设备「发送文件…」、发送进度/取消；端口设置可作为高级项（需说明对方 legacy 扫描可能只认 53317）。
- 状态行映射：`Listening { port, encrypted }` → 「正在监听 0.0.0.0:53317（https）」；`PortInUse` → 「端口 53317 被占用（可能已运行 LocalSend）」；`Stopped` → 「已停止」；`FirewallLikelyBlocked` 为预留状态，当前由 UI 在连接失败时提示用户检查 Windows 防火墙（专用网络放行），crate 不修改防火墙规则、不请求管理员权限。
- 界面文案不得出现「AirDrop」或暗示原生 AirDrop 可用；网页互传（M3）未实现前不展示二维码/网页分享入口。

### 4.8 验收建议

- 自动验证：
  - `cargo check -p craftools-drop`
  - `cargo test -p craftools-drop`（当前 24 + 9 通过）
  - `cargo clippy -p craftools-drop --all-targets`（零告警）
  - `cargo run -p craftools-drop --bin drop_selftest`（输出 5 个 PASS；输出目录可用 `CRAFTOOLS_DROP_SELFTEST_DIR` 覆盖）
- 人工验收（接入 UI 后执行，未做前保持「尚未人工验证」）：
  - Android / iPhone 官方 LocalSend 与本机互发现、双向发送、接收确认/拒绝/取消、中文与长文件名、≥1 GiB 大文件进度；
  - 官方 LocalSend Windows 同时启动时的端口冲突提示；
  - 防火墙首次弹窗允许/拒绝后的状态提示；
  - 多网卡（Wi-Fi + 有线 + VPN）发现与手动刷新回退扫描；
  - 关闭开关后端口/线程释放、退出应用无残留进程。

## 5. 与设计稿的实际差异 / 已知限制

- `DropOptions` 增加 `bind_addr: IpAddr`（正式接入传 `0.0.0.0`；回环测试/自测用 `127.0.0.1` 避免防火墙弹窗，仅支持 IPv4）。
- `TransferProgress` 增加 `file_name`；`OutgoingFinished` 增加 `skipped_files`；错误为带中文状态码文案的 `String`（暂无独立错误枚举）。
- 新增 `DropService::register_peer` 以便回环验证与未来「手动添加 IP」；它是阻塞调用。
- 接收确认命令当前只支持整单接受/拒绝，不支持逐文件勾选。
- `DropEvent::HistoryUpdated` 保留但未使用；`devices.json`/`history.json` 未实现；`download=false`、无网页互传。
- 设备发现与传输尚未真机验证；如果真机出现 LocalSend 版本差异（例如对端只接受特定证书/字段），优先在 `craftools-drop` 的协议层修正并补回环/协议测试，不要在 UI 层绕过。
- 关闭服务时若仍有活动连接，`shutdown()` 会等待 worker 的读写超时（最长约 15 s）；接入时如担心阻塞退出流程，可在后台线程调用 `shutdown()` 后再退出 UI。

## 6. 推荐接入顺序（M2，历史建议；已完成，见 ADR-057）

1. 先在 `craftools-core::config` 加字段与默认可序列化测试（L3 确认），不接 UI；确认旧配置解析回退行为不变。
2. 在 `craftools-app` 增加服务生命周期封装：按配置启停 `DropService`、事件泵、`DropSnapshot` 缓存、错误状态（端口占用/PIN 非法）。
3. 在合并后的 UI 框架中加入设置页「局域网互传」分组与可选托盘「互传」入口；端口探测与能力禁用逻辑。
4. 接附近设备列表、发送文件与进度/取消；接接收确认弹窗与完成通知。
5. 跑自动测试 + `drop_selftest` + 真机验收清单；按 `AGENTS.md` 收尾更新 `ARCHITECTURE.md`/`PRD.md`/`README.md`/`release-notes.md` 后再提交。
