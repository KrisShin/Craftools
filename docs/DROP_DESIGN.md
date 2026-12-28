# 文件互传（LocalSend / AirDrop）接入详细设计（定稿）

> 状态：**设计定稿；M1 能力层（`crates/craftools-drop`）已实现并通过离线测试；M2 应用接入（配置字段、`DropService` 生命周期、托盘「LocalSend」入口、设置页分组、接收确认与文字消息预览）已由 `main` 在 v0.9.1 完成，当前实际实现见 [`ARCHITECTURE.md`](ARCHITECTURE.md) §4.5 与 [ADR-057](DECISIONS.md)；M3 内置网页互传尚未实现；真实 LocalSend 设备互通尚未人工验证**（2026-12-26 定稿，2026-12-26 完成 M1）。已确认的产品决策：**不接入原生 AirDrop，采用 LocalSend v2.2 兼容互传 + 内置网页互传（零安装）两条路径**。M1 API 与历史接入交接见 [`DROP_HANDOFF.md`](DROP_HANDOFF.md)；M2 实际实现已并入 `ARCHITECTURE.md` / `PRD.md` / `README.md` 的当前实现口径。

## 1. 背景与目标

- 需求：Craftools 增加局域网文件互传，优先兼容 [LocalSend](https://localsend.org/) 协议，使 Windows 电脑能与安装了 LocalSend 的 Android / iPhone / macOS / Windows / Linux 设备互传文件；并评估原生 AirDrop（AWDL）的接入可行性。
- 产品形态参考 [nekodrop](https://github.com/zheznanohana/nekodrop) 的公开行为（附近设备雷达/列表、选择设备发送、接收前人工确认、传输进度与历史、规则中继为远期可选），**只参照公开产品形态与协议思路，不复制任何源码、资源或文案**。
- 硬约束（见根目录 `AGENTS.md`）：
  - 不请求管理员权限、不安装 Windows 服务、不写 HKLM；单进程常驻托盘；
  - 纯 Rust、MIT 原创实现，不引入 GPL 代码；新增依赖须先评估用途/体积/许可证/替代方案并确认；
  - 离线优先：互传只在局域网内直连，不经过任何外部服务器，不上报遥测；
  - 界面开关必须反映真实能力（能力不可用时不展示入口，开关置灰/禁用）；
  - 前端重构（`feat/d2d-ui`）已并入 `main`：互传通过独立 crate + 状态快照/事件接入，M2 按原生 D2D 设置窗口接入（见 ADR-057），实现不绑定具体 UI 控件。

## 2. 可行性结论摘要

| 方案 | 结论 | 理由 |
| :--- | :--- | :--- |
| **LocalSend v2.2** | **第一阶段实现（推荐）** | 纯用户态 TCP/UDP + HTTPS，无管理员权限、无驱动、无服务；协议公开且已有跨平台客户端；Rust 生态可复用现有 `ring`/`rustls`/`ureq`，新增直接依赖仅 `rcgen`。 |
| 原生 AirDrop（AWDL） | **不纳入 Craftools 原生范围** | AWDL 需要接管无线网卡：替换厂商驱动（UMDF 寄存器代理 / WinUSB）、安装 SYSTEM 服务、按芯片型号维护用户态 radio 驱动并按需下载固件、低功耗蓝牙广播，仅支持有限网卡且与安全启动/杀软/Windows 更新存在冲突。这与「不请求管理员权限、不安装服务、单进程」直接冲突；nekodrop 采用 GPL-2.0，代码/资源也不可复用。其他开源方案（OWL/OpenDrop/owly/PulseIt/AirDrop-for-Everything 等）同样都需要 Linux 提权 + 网卡 monitor/injection、管理员驱动/USB 专用网卡，或根本不走 AWDL 无法与原生 iPhone 互通（详见 §10）。 |
| 苹果设备互通替代 | ① LocalSend App；② **Craftools 内置网页互传** | ① iPhone / macOS 安装 LocalSend 后与本机互传，Craftools 侧无需管理员权限/驱动/第三方组件；② iPhone/macOS 不装任何 App，用 Safari 打开 Craftools 局域网页面（二维码）上传/下载文件，Craftools 侧也不引入第三方，详见 §5.6。原生 AirDrop 如将来要探索，必须单独立项/ADR 并经所有者明确同意，且只能作为需要用户手动安装外部组件的可选方案。 |

> 结论：**需求中的「接入 localsend/aridrop」落地为 LocalSend v2.2 兼容互传 + 内置浏览器互传（零安装）**；在「不提权、不改驱动、尽量不引入第三方」的约束下，原生 AirDrop 无可行实现，§10 记录全部开源方案对比与否决依据。

## 3. 参考与许可证边界

- 协议依据：[`localsend/protocol`](https://github.com/localsend/protocol) 的 **LocalSend Protocol v2.2**（`README.md`、`CHANGELOG.md`）与官方客户端 [`localsend/localsend`](https://github.com/localsend/localsend) 的公开行为（当前协议版本常量 `2.2`，默认端口 `53317`，多播组 `224.0.0.167`）。
  - 本仓库 `docs/` 与本设计只引用协议规范，按公开规范独立实现，不复制官方客户端代码；官方客户端为 Apache-2.0，与本项目 MIT 兼容，但仍坚持原创实现。
  - 协议仓库存在 `v3/` 草案（nonce/token 身份认证、WebRTC 等），当前主流客户端仍以 v2.2 互通；本项目先实现 v2.2，协议层留适配器边界，v3 稳定后再评估（见 §9）。
- [nekodrop](https://github.com/zheznanohana/nekodrop)：**GPL-2.0**。仅参考其文档描述的公开行为（如「接收来件默认需要手动确认」「不能与官方 LocalSend 同时占用 53317」「LocalSend 设备按证书指纹识别」），**禁止复制或改写其源码、资源、构建脚本**；本文所有模块划分、API、线程模型均为独立设计。
- 新增依赖许可证均为 MIT / Apache-2.0 系，与 MIT 兼容（详见 §7 依赖评估）。

## 4. 总体架构

### 4.1 新增 crate：`craftools-drop`

- 位置：`crates/craftools-drop`，加入 workspace members；依赖只包含协议与系统基础库，**不依赖 `craftools-app`、不直接依赖 `craftools-core`**（路径/配置由调用方传入，沿用 `ARCHITECTURE.md` §1 的 crate 边界）。
- 职责：
  - 生成/加载本机 TLS 自签名证书与设备身份，计算 SHA-256 指纹；
  - UDP 多播 + TCP 单播发现（`/api/localsend/v2/register` 双向注册）；
  - HTTPS（或配置关闭加密时为 HTTP）v2 API 服务端：`register` / `prepare-upload` / `upload` / `cancel` / `info`；
  - HTTP(S) 客户端：发送方 `prepare-upload` → 并行/顺序 `upload` → 失败/取消 `cancel`；
  - 会话管理、接收确认状态机、临时文件写入 + SHA-256 校验 + 原子改名、文件名净化与冲突重命名；
  - 设备缓存、传输记录（JSON 持久化）；
  - CLI 自测二进制 `drop_selftest`（见 §8，不依赖 GUI/双机）。
- 不负责：托盘/egui/D2D 渲染、系统通知弹窗、文件选择对话框（由 app 调用系统对话框后把路径交给 `DropService`）。

### 4.2 进程与线程模型（单进程）

| 执行体 | 归属 | 职责 |
| :--- | :--- | :--- |
| UDP 发现线程 | `craftools-drop` | 绑定 `0.0.0.0:53317`（或配置端口）加入多播组；周期发送 Announcement（启动/网络变化/UI 刷新/每 15 s），接收 Announcement 后回 `POST /register`，失败则回多播响应；把设备写入 `RwLock<HashMap<fingerprint, DeviceRecord>>`，超时 60 s 驱逐。 |
| TCP 服务监听线程 | `craftools-drop` | 非阻塞/带超时 `TcpListener` 接受连接；每个连接交给有界工作线程池（最多 8 个并发连接）处理；按请求路径分发 v2 API；慢速/超长请求超时断开。 |
| 传输工作线程 | `craftools-drop` | 发送：读取文件、流式分块、SHA-256、进度回传；接收：流式写临时文件、校验、改名；支持取消标志与失败清理。 |
| 定时维护线程 | `craftools-drop` | 设备过期、会话超时（prepare 后 5 分钟未完成自动清理）、清理遗留 `.part` 临时文件。 |
| 主线程/UI | `craftools-app` | 轮询 `DropSnapshot` 或接收 `DropEvent` 更新界面；用户确认接收/拒绝/选择文件/取消通过 `DropCommand` 发回；关闭功能或退出时调用 `shutdown()` 停线程、释放端口。 |

- 与现有架构保持一致：全部标准线程 + 通道/锁，不引入 tokio 等异步运行时；每条公共 API 线程安全；后台线程以 `catch_unwind` 包裹（同 `ARCHITECTURE.md` §5）。
- `DropService::start` 失败（端口占用等）返回明确错误，不 panic；app 把状态显示为「不可用」并禁用开关，符合「能力不可用不展示/置灰」规范。

### 4.3 crate 公共接口草案（新增，需按 L3 评审）

```rust
pub struct DropOptions {
    pub device_name: String,       // 默认计算机名，可在设置中修改
    pub port: u16,                 // 默认 53317
    pub receive_dir: PathBuf,      // 默认 %USERPROFILE%\Downloads\Craftools
    pub data_dir: PathBuf,         // %LOCALAPPDATA%\Craftools\drop（证书/设备/历史）
    pub require_confirm: bool,     // 默认 true：每次接收前必须人工确认
    pub pin: Option<String>,       // 可选 4-8 位数字 PIN；None 表示不需要
    pub encryption: bool,          // 默认 true（HTTPS 自签证书 + 指纹校验）
    pub allow_legacy_http: bool,   // 默认 false；仅在与旧/HTTP 模式对端通信时作为客户端启用明文 HTTP
}

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub alias: String, pub device_model: Option<String>, pub device_type: String,
    pub version: String, pub fingerprint: String, pub port: u16,
    pub protocol: String, pub ip: std::net::IpAddr, pub last_seen: u32,
}

pub struct IncomingRequest {
    pub session_id: String, pub sender: DeviceInfo,
    pub files: Vec<IncomingFile>, pub pin_required: bool, pub deadline_unix: u32,
}
pub struct IncomingFile { pub id: String, pub file_name: String, pub size: u64, pub file_type: Option<String>, pub sha256: Option<String> }

pub enum DropEvent {
    Status(DropStatus),              // Listening / PortInUse / FirewallLikelyBlocked / Stopped
    DeviceFound(DeviceInfo), DeviceLost(String),
    IncomingRequest(IncomingRequest),
    Progress(TransferProgress),      // session_id, direction, file_id, bytes_done, bytes_total, speed_bps
    IncomingFinished { session_id: String, files: Vec<PathBuf>, ok: bool, error: Option<String> },
    OutgoingFinished { session_id: String, ok: bool, error: Option<String> },
    HistoryUpdated,
}

pub enum DropCommand {
    AcceptIncoming(String),          // session_id
    RejectIncoming(String),
    SendFiles { device_fingerprint: String, files: Vec<PathBuf>, pin: Option<String> },
    CancelSession(String),
    RefreshDevices,
}

pub struct DropService { /* Arc<Inner> */ }
impl DropService {
    pub fn start(opts: DropOptions, events: std::sync::mpsc::Sender<DropEvent>) -> anyhow::Result<Self>;
    pub fn snapshot(&self) -> DropSnapshot;            // 设备列表 + 进行中传输 + 状态，供 UI 轮询
    pub fn command(&self, cmd: DropCommand);
    pub fn shutdown(&self);
}
pub fn probe_port_available(port: u16) -> bool;         // TCP/UDP 53317 占用探测，用于设置页提示
```

> M1 实际实现与草案的差异（`DropOptions.bind_addr`、`TransferProgress.file_name`、`OutgoingFinished.skipped_files`、`DropService::register_peer`、整单接受限制等）以 [`DROP_HANDOFF.md`](DROP_HANDOFF.md) §3/§5 与 `crates/craftools-drop/src/lib.rs` 为准。

- `craftools-app` 新增 `AppEvent::Drop(DropEvent)` 或定时轮询 `snapshot()` 并把结果映射到现有界面；具体承载页面（设置页内分组 / 独立窗口 / 托盘菜单）在 `feat/d2d-ui` 合并后统一确定。

## 5. LocalSend v2.2 协议实现细节

### 5.1 默认参数与身份

- 多播：UDP `224.0.0.167:53317`；HTTP(S) 服务：TCP `53317`（与配置一致）。
- 本机 Announcement / Register 字段：
  - `alias`：`DropOptions.device_name`（默认 `COMPUTERNAME`，为空回退「Windows 电脑」）；
  - `version`：`"2.2"`；`deviceModel`：`"Windows"`；`deviceType`：`"desktop"`；
  - `fingerprint`：HTTPS 模式下为自签证书 DER 的 SHA-256 小写十六进制；HTTP 模式下为随机 32 字节 hex；
  - `port`：实际监听端口；`protocol`：`"https"`（默认）或 `"http"`；
  - `download`：第一阶段固定 `false`（未实现反向下载 API 就绝不宣告支持，遵守能力可用性规范）；实现 §5.6 后再改为 `true`。
- 协议兼容：接收对端 `version` major 为 `2` 即可；缺省/未知字段按默认忽略（serde `#[serde(default)]`），不因新字段解析失败；发送时未知可选字段省略（`skip_serializing_if`）。
- 连接超时：发现/注册 500 ms（与官方默认一致），prepare 10 s，upload 连接 10 s、读写按空闲 30 s 重置；上传大文件不设总时长上限，仅受取消/空闲超时约束。

### 5.2 证书与指纹

- 首次启用（或 `cert.der`/`key.der` 缺失）时用 `rcgen` 生成 ECDSA P-256 自签证书（`CN=craftools-<随机>`，有效期 10 年，SAN 可留空；LocalSend 只校验指纹不校验主机名）。以 PKCS#8 DER 写入 `%LOCALAPPDATA%\Craftools\drop\key.der`，证书写入 `cert.der`；文件仅当前用户可访问（依赖 `%LOCALAPPDATA%` 的用户 ACL，不写 HKLM）。写入使用 `.tmp` + rename；损坏时重新生成并清空已记住的设备指纹（触发重新信任）。
- 指纹计算：`sha2::Sha256(cert_der)` → hex；用于 Announcement 去重、设备记忆、客户端 TLS 校验。
- 客户端 TLS 校验：`rustls` 自定义 `ServerCertVerifier`，校验 `end_entity` 的 DER 哈希是否等于发现阶段记录的指纹（忽略证书链/主机名/系统根，仅接受自签证书且必须指纹相等）；不存在记录时走首次信任（TOFU）：把证书指纹写回设备记录，但**同一设备指纹突变必须拒绝连接并提示用户重新发现/确认**。该 verifier 同样用于 `ureq` Agent 的 `ClientConfig`（新增直接依赖 `rustls` 仅为配置连接器，`ring` 已在依赖树中）。
- 已知限制：v2.2 的自签证书没有 CA 签名，发现广播可被局域网内攻击者伪造；因此接收端默认必须人工确认（显示发送方别名、IP、指纹前 8 位），不提供「永久自动接受陌生设备」。后续可在确认框中显示 6 位「指纹核对码」供双方比对。

### 5.3 发现（Discovery）

1. 启动/开启功能时发送 Announcement（`announce: true`）到多播组，并开始监听多播；收到其他设备 Announcement：
   - `fingerprint == self` 忽略；`announce == false` 仅更新设备表不回复；
   - 对 `announce == true`：优先向来源 IP + `port` 单播 `POST /api/localsend/v2/register`（HTTPS 时用对端证书指纹 = 广播中的 fingerprint 或首次信任）回复自身信息；若 HTTP 失败，退回向多播组发送 `announce: false` 的响应。
2. 周期性 Announcement（15 s）与设备 60 s 过期：旧设备标为离线并从选中列表移除；IP/端口变化时更新记录。
3. 回退扫描（HTTP legacy）：当多播无结果或用户点击「刷新」时，枚举本机在线 IPv4 网卡（`GetAdaptersAddresses`，经既有 `windows` crate 增加 `Win32_NetworkManagement_IpHelper` 特性，不新增 crate），按各自掩码计算同网段主机地址（仅对 `/24` 及以上规模网络限制为最多 254 个候选，跳过本机/网络/广播地址），并发度为 16、超时 500 ms 发送 `POST /register`；得到响应的设备按指纹去重加入设备表。
4. 多网卡/VPN：Announcement 在每个可用 IPv4 接口上发送（设置多播出口）；默认排除回环与未启用接口；VPN/TUN 网卡（如 Clash）可能导致多播无效，回退扫描仍按网卡网段尝试。设置页显示当前使用的网卡 IP，用户可手动「刷新设备」。

### 5.4 发送流程（Upload API）

1. **准备元数据**：为每个待发送文件生成 `fileId`（随机 8 字节 hex 或递增安全 id）；`fileName` 保留文件名（路径只取 `file_name()`）；`size` 取 metadata；`fileType` 按扩展名映射常见 MIME（未知用 `application/octet-stream`）；`sha256` 默认流式计算（分块 256 KiB，取消可中断；哈希期间 UI 显示「准备中」进度或直接在上传阶段边读边校验），大文件哈希失败/取消即终止；`preview`、`metadata` 第一阶段不发送（`None`）。
2. **`POST /api/localsend/v2/prepare-upload?pin=<pin>`**：
   - 请求 JSON `{ info: DeviceInfo, files: { fileId: { id, fileName, size, fileType, sha256 } } }`；
   - `200`：解析 `sessionId` 与 `files: { fileId: token }`；只存在 `token` 的文件会被接收方接受（部分接受是协议允许的，界面显示哪些被拒绝/跳过）；
   - `204`：接收方无需传输（例如文件已存在且一致），视为成功结束；
   - `401`：需要 PIN 或 PIN 错误 → 若用户未输入过 PIN，弹出输入框并重试；用户取消则终止；每个设备每次发送最多 5 次 PIN 尝试，避免触发对端 `429`；
   - `403` 被拒绝 / `409` 被其他会话占用 / `429` 过于频繁（读取 `Retry-After` 或固定退避 2 s 后提示）/ `400`/`500`：映射为明确中文错误，记录日志（不记录文件内容）。
3. **`POST /api/localsend/v2/upload?sessionId=&fileId=&token=`**：
   - 请求体为原始二进制（`Content-Type: application/octet-stream`，`Content-Length` = 文件字节数）；
   - 并发度默认 2（同一会话内顺序/双路并发可配置；避免打满 Wi-Fi 与磁盘）；每个文件流式读取 64 KiB 分块写入请求体；先本地校验文件未被修改（大小变化则失败）并发送已算好的 sha256 对应内容；
   - 响应 `200` 成功后标记该文件已完成；`422` 校验失败 → 重试一次仍失败则终止并提示；`403/409/400/500` → 终止当前文件；任何致命错误/用户取消都会调用 `POST /api/localsend/v2/cancel?sessionId=` 并释放临时文件。
4. **完成**：全部接受文件成功 → `OutgoingFinished { ok: true }` 并写历史；部分失败 → 明确列出成功/失败文件；传输完成不自动打开文件夹，仅通知（点击通知可打开接收方目录/选中文件，取决于之后主程序通知能力）。

### 5.5 接收流程（服务端 API）

服务端只暴露必要路由，其它路径返回 `404`：

| 路由 | 处理 |
| :--- | :--- |
| `POST /api/localsend/v2/register` | 解析对端设备信息并记入设备表；返回本机 `RegisterResponse`（alias/version/deviceModel/deviceType/fingerprint/download）。 |
| `POST /api/localsend/v2/prepare-upload` | 校验 JSON 与文件元数据（文件名/大小/id，限制文件数 ≤ 1000、元数据 ≤ 1 MiB、文件名 UTF-8 ≤ 255 字节）；全局会话互斥（已有活动会话返回 `409`）；按 `pin` query 校验 PIN（配置了 PIN 时缺失/错误返回 `401`；同一 IP 连续失败 > 5 次返回 `429`）；随后创建 `IncomingRequest` 发给 UI 等待决定（超时默认 60 s 自动拒绝）。用户接受：为每个接受文件生成随机 `fileToken`，返回 `{ sessionId, files: { fileId: token } }`；若全部文件因重名/空间不足等被拒绝可返回 `204` 或 `403`。用户拒绝：`403`。 |
| `POST /api/localsend/v2/upload` | 校验 `sessionId`/`fileId`/`token`，并校验来源 IP 与 prepare 时记录的发送方 IP 一致（否则 `403`）；`Content-Length` 必须等于元数据 `size`（否则 `400` 并中断）；流式写入接收目录下的临时文件 `.<随机>.craftools-part`（不直接写最终名）；边写边更新进度与 SHA-256；读完后若元数据给了 `sha256` 则比对，不一致返回 `422` 并删除临时文件；校验通过后 `flush` + 关闭 + 检查/避免覆盖（冲突重命名在最终 rename 前决定）→ 原子 rename 为最终文件名；成功后返回 `200` 空响应。 |
| `POST /api/localsend/v2/cancel` | 校验 `sessionId`，中止会话、删除所有临时文件并结束等待中的确认（若尚未确认则按拒绝处理）。 |
| `GET /api/localsend/v2/info` | 返回本机设备信息（调试/兼容用途）。 |
| 其它 | `404`；不支持 `GET /` 网页下载（`download=false`）。 |

- **会话状态机**：`Idle → Preparing(等待用户确认) → Accepted(等待上传) → Uploading(逐文件) → Completed / Rejected / Cancelled / Failed`；同一时间仅一个活动接收会话（协议要求，第二个 prepare 返回 409），发送会话可并行进行但 UI 限制同一目标同时一个发送任务。
- **文件名净化与碰撞**（收到的文件名完全不可信）：
  - 只取最后一段（同时移除 `/`、`\`、控制字符、`< > : " | ? *` 及 Windows 非法字符）；拒绝空名、`.`、`..`、绝对路径与盘符；修剪末尾空格/点；
  - Windows 保留设备名（`CON`、`PRN`、`AUX`、`NUL`、`COM1..9`、`LPT1..9` 含带扩展名形式）前加下划线或改名；
  - 最终保存路径必须 `starts_with(receive_dir)`（规范化后比较，防 `..` 与 UNC 穿越）；
  - 已存在同名文件时按 `name (1).ext`、`name (2).ext` 递增，考虑 NTFS 大小写不敏感；重名判断与 rename 之间避免竞态（会话互斥 + 先占位/`rename` 冲突重试）。
  - 接收目录若不可写/空间不足：prepare 阶段检查磁盘剩余空间（至少文件总大小 + 64 MiB 余量；用 `GetDiskFreeSpaceExW`）不足时拒绝相关文件并返回明确原因；临时文件统一清理策略（取消/校验失败立即删除，异常退出遗留 `.craftools-part` 在下次启动维护线程清理）。
- **PIN**：仅数字 4–8 位，UI 中显示为密码框；比较使用常量时间实现；错误尝试按 IP 计数（滑动窗口 60 s 内 > 5 次返回 429）。PIN 是 v2.1 才有的可选字段，不配置时不向发送方提示。

### 5.6 内置网页互传：反向下载 + 浏览器上传（零安装，第二阶段，不在 M1 范围）

- 目标：iPhone / macOS 不安装任何 App，用 Safari/浏览器访问 Craftools 自己托管的局域网页面完成双向互传；**不在 Craftools 内引入任何第三方运行时、服务、驱动，也不需要管理员权限**。这填补「LocalSend 协议对端必须装 LocalSend App」的缺口，但不是原生 AirDrop（见 §10）。
- 协议 §5 的 `prepare-download` / `download` 及 `GET /` 浏览器下载页可作为「发送方即 HTTP 服务」模式：Craftools 选好文件后在界面显示 `http://<局域网 IP>:<端口>/s/<一次性 token>` 与二维码，对方浏览器打开即可看到文件列表并下载；实现前 `download` 字段保持 `false`，界面不展示「网页链接分享」入口。
- 浏览器上传（对端 → Craftools）：同一 HTTP 服务提供单页 HTML（`multipart/form-data` 文件上传或分块 PUT），页面移动端优先、纯原生 HTML/JS、无外部 CDN 资源；上传请求需携带页面 token + 用户在电脑端确认；图片/视频/文件均走 `<input type="file" multiple>`。
- 端口与明文：浏览器会拒绝自签 HTTPS 证书，因此网页互传单开仅局域网可访问的 HTTP 端口（默认在主端口旁尝试，如 53318；或复用配置端口并仅允许 HTTP 会话；两者不可混用时在设置页说明），绝不暴露到公网；若 Windows 防火墙拦截入站，按 §6 提示用户允许专用网络。
- 安全约束：URL 中带 128-bit 随机一次性 token（二维码同步展示），有效期默认 10 分钟、单次使用后失效或用户手动停止即关闭；限制只允许读写本次分享/本次上传会话目录，上传同样经过文件名净化、大小/数量限制、临时文件 + 原子 rename（可选 SHA-256）；下载页对文件名做 HTML 转义与 URL 编码；所有响应加 `Cache-Control: no-store`、`X-Content-Type-Options: nosniff`；不允许目录列举；上传完成需电脑端点「确认接收」或在有效会话内显式允许，页面默认不自动执行任何文件。
- 验证：无头 HTTP 测试覆盖 token 过期/重复使用拒绝、路径穿越、上传大小限制、页面 HTML 转义；真机 Safari/iOS 上传下载列入人工验收清单（尚未人工验证）。

## 6. 安全、隐私与失败降级

- 局域网限定：不连接公网、不请求外部服务、无账号/遥测；所有监听端口仅在用户开启「局域网互传」后存在；退出/关闭功能立即关闭 socket 并清理会话与临时文件。
- 网络暴露面：仅 3 个 v2 路由 + 可选 info；HTTP 解析器仅支持 `Content-Length` 的 HTTP/1.1 请求、拒绝 `Transfer-Encoding: chunked` 与超长请求行/头部（limits：行 ≤ 8 KiB、头 ≤ 64 KiB、JSON body ≤ 1 MiB、同时连接 ≤ 8）、固定超时，避免缓慢请求耗尽线程。
- 接收确认默认开启且每次请求弹出（显示发送方别名、来源 IP、文件数量/名称/大小）；不自动执行、不自动打开收到的 `.exe/.ps1/.bat/.lnk` 等文件；不自动信任陌生设备。
- 传输完整性：默认计算并校验 SHA-256；失败返回 `422` 且不留下半成品文件；临时文件命名随机且以点开头，成功后原子 rename。
- 防火墙：不执行 `netsh advfirewall`、不写防火墙规则（那需要管理员且属系统级修改）。首次监听时 Windows 可能弹出「Windows 安全中心警报」，用户在弹窗中允许专用网络即可；若被拦截，状态显示「可能被防火墙拦截」并给出操作指引（设置 → 网络和 Internet → Windows 防火墙），不自动提权、不静默提权失败。
- 端口占用：`53317` 被官方 LocalSend 或其他程序占用（TCP 或 UDP 任一）时启动失败；状态显示「端口 53317 被占用（可能已运行 LocalSend）」并禁用互传开关/发送入口，不自动改端口（可在设置中改端口作为高级项，改后通过 Announcement 的 `port` 字段互通，但对方 legacy 扫描仍只探 53317）；不与官方 LocalSend 同时运行是协议端口决定的已知限制（与 nekodrop 文档一致）。
- 失败降级：任何 DNS/网络/证书/IO 错误只影响当前设备/会话，返回明确错误并写日志（`logs/craftools.log`，不记录文件内容与 PIN 明文）；服务线程不 panic 影响主程序；关闭开关后彻底释放线程与端口。

## 7. 依赖评估（遵循 AGENTS.md 新增依赖规范）

| 依赖 | 版本/来源 | 许可证 | 体积/影响 | 用途与替代方案 |
| :--- | :--- | :--- | :--- | :--- |
| `rcgen` | 0.13.2（crates.io） | MIT OR Apache-2.0 | `.crate` 约 78 KiB；默认关闭 features，仅启用 `ring`（`ring` 已在现有锁文件中），不引入新编译期依赖链膨胀 | 生成自签 ECDSA 证书。替代：内置固定证书（私钥随二进制分发，不安全且所有用户相同）；手写 X.509/ASN.1（复杂易错，不划算）。 |
| `rustls` | 0.23.49（已在 `Cargo.lock`，经 `ureq` 间接引入） | Apache-2.0 OR ISC OR MIT | 仅提升为 `craftools-drop` 直接依赖，不新增实际编译单元 | 服务端 TLS + 客户端自定义 `ServerCertVerifier` 指纹校验。替代：`native-tls`（依赖系统 Schannel，难以对自签证书做指纹 pin 且跨平台行为不一致）。 |
| `ureq` | 2.12.1（workspace 已有） | MIT OR Apache-2.0 | 复用现有工作区版本与特性 `tls` | HTTP(S) 客户端。替代：`reqwest`/`hyper` 引入 tokio，与单进程同步线程模型不符。 |
| `windows` | 0.58（workspace 已有） | MIT OR Apache-2.0 | 只为 `craftools-drop` 增加 `Win32_NetworkManagement_IpHelper` / `Win32_Networking_WinSock` 特性 | 枚举本机 IPv4 网卡/前缀用于多播出口与回退扫描。替代：新增 `if-addrs`（多一个 crate，无必要）。 |

- 不引入 tokio / hyper / axum / tiny_http：HTTP 服务端在 crate 内实现一个只覆盖 LocalSend v2 所需的精简 HTTP/1.1 解析与响应（基于 `std::net::TcpStream` + `rustls::StreamOwned`），减少依赖与异步复杂度；所有解析路径必须有单元测试与长度限制。
- 证书与密钥都不出本机；无遥测依赖；无 GPL 依赖。

## 8. 应用集成、配置与界面

### 8.1 配置项（`craftools-core::config`，L3 需另行确认）

以下字段全部 `#[serde(default)]`，`CONFIG_VERSION` 保持 1，旧配置解析与回退规则不变（解析失败只写 WARN、不覆盖原文件）：

```rust
pub drop_enabled: bool,                 // 默认 false；开启后启动监听与发现
pub drop_device_name: Option<String>,   // 默认 None ⇒ 使用计算机名
pub drop_port: u16,                     // 默认 53317
pub drop_receive_dir: Option<String>,   // 默认 None ⇒ %USERPROFILE%\Downloads\Craftools
pub drop_require_confirm: bool,         // 默认 true
pub drop_pin: Option<String>,           // 默认 None；空串视同 None
pub drop_encryption: bool,              // 默认 true（HTTPS）
```

- `tray_menu_items` 可选值新增 `"drop"`（托盘菜单紧凑名「互传」），经 `TRAY_MENU_OPTIONAL_ACTIONS` 在截图与保持唤醒之间插入；默认不加入，由用户在设置中勾选；不加全局热键（可选后续再议）。
- 设置页新增「局域网互传」分组（遵循现有设置页卡片风格，且不依赖前端重构具体控件；等 `feat/d2d-ui` 合并后统一排版）：
  - 总开关 `drop_enabled`：关闭时其余控件置灰/隐藏；
  - 设备名称输入框（保存后更新 Announcement 需要重启服务或热更新 alias）；
  - 接收目录选择（系统文件夹对话框，默认 `下载\Craftools`）；
  - 「接收前需要确认」开关、PIN 设置（空=不启用；仅允许 4–8 位数字）；
  - 「加密传输（HTTPS）」开关；说明关闭后为明文 HTTP，仅建议可信内网；
  - 状态行：`正在监听 0.0.0.0:53317（https）` / `端口 53317 被占用（可能已运行 LocalSend）` / `已停止` / `防火墙可能拦截入站连接`；
  - 附近设备列表（名称、类型、IP、协议、最近发现时间）+ 「刷新」按钮 + 每个设备「发送文件…」；选中文件后显示发送进度/取消；接收确认弹窗（模态或独立小窗）列出文件并允许逐项勾选接受/全部拒绝/PIN 输入。
- 能力可用性：未开启功能时不在托盘/启动器展示发送入口和附近设备；端口不可用、线程启动失败时入口隐藏/开关禁用并显示原因（不展示「假可用」按钮）。本地状态持久化在 `%LOCALAPPDATA%\Craftools\drop\`：`cert.der`、`key.der`、`devices.json`（已发现/信任指纹）、`history.json`（近 N 条记录，不含文件内容）。

### 8.2 测试与验证方案

- **单元测试（`craftools-drop`，机器可判定）**，覆盖协议字段序列化/反序列化、Announcement 自忽略与去重、指纹计算与证书持久化、PIN 校验与 429 计数、请求体大小限制、文件名净化（`..\`、绝对路径、保留设备名、非法字符、末尾点/空格）、重名校验、SHA-256 不匹配返回 422 且临时文件删除、prepare 的 401/403/409/204 分支、upload 的 token/IP 校验与取消清理、状态机非法迁移拒绝。测试名必须是行为断言（例：`zip_slip` 风格：`incoming_file_names_cannot_escape_receive_dir`、`sha256_mismatch_is_rejected_without_publishing_partial_file`、`second_prepare_is_rejected_while_session_active`）。
- **回环集成测试（默认 `cargo test` 即运行）**：在 `127.0.0.1` 启动两个 `DropService`（不同端口/临时 data_dir/receive_dir，HTTPS + 首次信任或关闭 TLS 授权测试用），不依赖多播：
  - 单播 `/register` 双向发现 → 修改设备名可见；
  - prepare-upload → accept → upload 1 个/多个文件 → 文件内容与 SHA-256 一致、原子落盘；
  - 拒绝（403）、忙碌（409）、PIN 错误（401）→ 正确 PIN 重试（200）、取消（cancel）清理；
  - 恶意文件名/超长元数据/超大 Content-Length 被拒绝且不越界写盘。
- **CLI 自测（离线探针）**：`cargo run -p craftools-drop --bin drop_selftest`（输出目录可由 `CRAFTOOLS_DROP_SELFTEST_DIR` 覆盖）复用回环流程输出 PASS/失败摘要；与 `record_selftest` 同一验证定位。
- **真机人工验收清单（需在实现后另行执行，未做前标「尚未人工验证」）**：
  - Android LocalSend ↔ Craftools：互发现、双向发送、接收确认、取消、中文/长文件名、大文件（≥1 GiB）进度；
  - iPhone LocalSend ↔ Craftools 同上；
  - 官方 LocalSend Windows 与 Craftools 同时启动时端口冲突提示正确；
  - Windows 防火墙首次弹窗允许/拒绝后的状态提示正确；
  - 多网卡（Wi-Fi + 有线 + VPN）发现与回退扫描。
- 性能预算：局域网 1 Gbps 下目标吞吐接近磁盘/CPU 限制（不低于 30 MiB/s，单文件 SHA-256 与流式读写不额外缓存整文件）；UDP 发现与 UI 轮询不阻塞主线程；空闲时仅保留 UDP 接收/定时线程，关闭功能后线程全部退出。

### 8.3 实施里程碑（建议顺序）

1. **M1 协议内核 + 自测**（已完成）：新建 `craftools-drop`，实现证书/身份、HTTP(S) 服务端与客户端、v2.2 register/prepare/upload/cancel、发现（多播 + 单播 + 回退扫描）、文件落盘安全、PIN/限流、回环测试与 `drop_selftest`；不改 `craftools-app` 与 `config.rs`。
2. **M2 应用接入**（已完成，见 ADR-057）：`config.rs` 字段（L3 确认）、`DropService` 生命周期（随开关启停/退出清理）、托盘菜单可选「LocalSend」、设置页分组、设备列表/发送文件/接收确认/进度/历史/错误提示；按 `feat/d2d-ui` 合并后的 UI 架构落位。
3. **M3 增强**（可选，未实现）：内置网页互传（反向下载 + 浏览器上传，§5.6）、已信任设备快捷确认（仍显示确认但可勾选记住）、多网卡选择、传输限速/并行度设置、中继规则（仅在明确需求后设计，不做默认自动转发）。
4. **AirDrop**：不排期（见 §10）；若所有者要求探索，另立 ADR 与独立评估。

## 9. 协议演进与扩展边界

- 协议层把 `localsend::v2` 封装在内部模块（DTO、服务端路由、客户端），`DropService` 对外不暴露 HTTP 细节；新增 v3（协议仓库 `v3/` 草案：nonce + token 身份、WebRTC 数据通道）时以并行适配器实现，按对端 `version` 与能力协商选择，不影响已发布的 v2 行为。
- 反向下载、设备分组、跨协议中继不进入首版；需要时单独评估，不在 v2.2 实现中预留半成品开关。

## 10. AirDrop（AWDL）开源方案对比与否决依据

### 10.1 其他开源 AirDrop 方案逐一核对（2026-12 调研）

| 项目 | 许可证 | 实现方式/平台 | 是否满足「不引入第三方、不提权、不改驱动」 | 结论 |
| :--- | :--- | :--- | :--- | :--- |
| [nekodrop](https://github.com/zheznanohana/nekodrop) | GPL-2.0 | Windows；用户态 radio + **UMDF 寄存器代理驱动 / WinUSB 接管网卡** + SYSTEM 服务 + 按芯片固件 | 否：安装需管理员权限与服务，替换网卡驱动；GPL 不可复用 | 排除 |
| [seemoo-lab/owl](https://github.com/seemoo-lab/owl)（OWL） | GPL-3.0 | Linux/macOS；需 **active monitor mode + 帧注入** 的 Wi-Fi 网卡，`sudo owl`；官方明确 **不支持虚拟机与 WSL**；已停止维护 | 否：Windows 无此能力；Linux 需 root/特定网卡；GPL-3.0 | 排除 |
| [seemoo-lab/opendrop](https://github.com/seemoo-lab/opendrop)（OpenDrop） | GPL-3.0 | Python CLI；依赖 macOS 原生 `awdl0` 或 Linux + OWL | 否：同上，且为 GPL-3.0 | 排除 |
| [t4t5/owly](https://github.com/t4t5/owly)（omdrop-owl） | MIT | Linux；需 `sudo` / systemd 与特定内核 Wi-Fi 驱动，按网卡以共享/独占/主动监听模式接管无线电（独占/监听模式会断开正常 Wi-Fi） | 否：仅 Linux、需 root/系统服务/特定内核驱动与网卡支持 | 排除 |
| [parsakhaz/open-airdrop-windows](https://github.com/parsakhaz/open-airdrop-windows) | GPL-3.0 | Windows 内置网卡 AWDL 处于「研究暂停」；推荐 **USB Wi-Fi 网卡 + WSL2 + usbipd + Linux 驱动 + OWL** | 否：需管理员装驱动/usbipd、第三方 Linux 栈；GPL-3.0 | 排除 |
| [gsl0001/windows-airdrop](https://github.com/gsl0001/windows-airdrop)（PulseIt） | 自定义（NOASSERTION） | Windows；**仅支持指定 USB 网卡 TP-Link Archer T3U（2357:012d）**，安装需管理员配置驱动与虚拟网卡；开发者预览 | 否：需管理员/专用外接网卡/驱动替换；许可证不明确 | 排除 |
| [BenItBuhner/AirDrop-for-Everything](https://github.com/BenItBuhner/AirDrop-for-Everything) | MIT | 协议层（mDNS/TLS/plist/HTTP）跨平台；Windows 无 AWDL，只能用 **LAN 传输 + WinRT BLE 唤醒**，仅能与同类实例或开启 BrowseAllInterfaces 的 Mac 互通 | 否：不是原生 AirDrop，**无法与 iPhone 原生 AirDrop 互通** | 仅作协议参考，不纳入 |
| ESP32 / 外置 AWDL 无线电方案（社区项目） | 各异 | 外接 ESP32 或 USB 硬件模拟 AWDL 无线电 | 否：需外接第三方硬件与驱动 | 排除 |
| LocalSend 官方 App | Apache-2.0（客户端） | 各平台 App；走局域网 TCP/UDP，非 AWDL | 对端需安装 App，但 **Craftools 侧纯用户态、无管理员/驱动/第三方组件** | 采纳（协议实现） |
| Craftools 内置网页互传（§5.6） | MIT（自研） | 本机 HTTP 页面（HTML/JS 无外部依赖），iPhone Safari 打开即用 | **满足：无第三方、无提权、无驱动改动**，但非 AirDrop UI | 采纳（零安装替代） |

### 10.2 为什么纯用户态 + 标准 Windows 网卡无法实现原生 AirDrop

- AirDrop 的数据通道是 **AWDL**（Apple Wireless Direct Link）：Wi-Fi 层的点对点协议，需要网卡原始 802.11 帧收发、信道切换/分时（信道 6/44/149）与 IPv6 链路本地虚拟接口；蓝牙 BLE 只负责发现/唤醒，不传输文件。
- Windows 标准 WLAN 栈不向用户态提供 raw 802.11 帧注入、monitor mode 或信道控制；Wi-Fi Direct / SoftAP 与 AWDL 不是同一协议，iPhone 不响应。要实现必须替换/过滤网卡驱动（内核或 UMDF）、或使用专用外置网卡 + 第三方驱动（如 PulseIt/OWL 路线），全部违反「不改驱动、不提权、不引入第三方」。
- 因此只要目标是「与未安装任何 App 的原生 iPhone/Mac 通过 AirDrop 面板互通」，在当前约束下**不存在**可交付的开源实现；这已由 OWL 官方（需要 active monitor mode、不支持 WSL/VM）、PulseIt（指定 USB 网卡 + 管理员驱动配置）、open-airdrop-windows（内置网卡未实现，WSL2 + usbipd + WSL2 不支持 OWL 的官方结论）与 AirDrop-for-Everything（Windows 无 AWDL，只能 LAN）交叉印证。

### 10.3 开发与产品决策

- **不做原生 AirDrop**；界面不展示「AirDrop」字样或「原生 AirDrop」开关，避免误导。若未来 Windows/硬件厂商开放无需驱动的 AWDL/同类系统接口，再另立 ADR 评估。
- 苹果设备互通按优先级提供两条满足约束的路径：
  1. **LocalSend**（§4/§5）：对端装 LocalSend App，Craftools 与其互通；Craftools 侧纯 Rust 自研协议栈，零第三方运行时。
  2. **内置网页互传**（§5.6，M3）：对端零安装，用 Safari 打开局域网页面；Craftools 自研 HTTP 服务，零第三方、无提权、无驱动。
- nekodrop、OWL、OpenDrop、owly 等 GPL/受限项目只读公开文档作协议理解与产品形态参考，不复制代码、资源、配置或文案。

## 11. 风险与待确认项

- **防火墙体验**：无管理员权限无法自动添加防火墙规则，入站可能被 Windows 防火墙拦截，需要用户在弹窗中允许或在防火墙设置中放行；这是产品预期内的限制，不静默提权。
- **端口冲突**：与官方 LocalSend 共用 53317，二者不能同时监听；需明确提示用户关闭其一，或提供高级端口设置（对方 legacy 扫描只认 53317 的兼容影响需在设置中说明）。
- **安全模型**：v2.2 自签证书 + 指纹 pin 防的是发现后的中间人替换与设备身份变化，无法防主动广播伪造；默认接收确认 + 展示 IP/指纹短码是必要补充。
- **跨平台差异**：Android/iOS LocalSend 在后台/锁屏可能停止响应发现或接收；不同版本对 `version` 校验、HTTP 模式、PIN 行为可能有差异，M1 后需要真机走查并据此调整兼容分支。
- **已确认的产品决策（2026-12-26 定稿）**：不接入原生 AirDrop（在「不提权、不改驱动、尽量不引入第三方」约束下无可行实现，见 §10），苹果设备互通采用 LocalSend v2.2 + 内置网页互传（零安装）两条路径。
- **进入实现前仍需按 L3 确认**：新增 `craftools-drop` crate 与 `rcgen`/`rustls` 直接依赖；`config.rs` 配置字段与托盘「互传」入口命名；首版默认关闭、每次接收人工确认、PIN 默认不启用等默认值；M2 是否排在 `feat/d2d-ui` 合并之后。

## 12. 参考资料

- LocalSend 协议规范 v2.2：<https://github.com/localsend/protocol>
- LocalSend 官方客户端：<https://github.com/localsend/localsend>
- nekodrop（仅作公开产品形态与架构参考，GPL-2.0，不复制代码）：<https://github.com/zheznanohana/nekodrop>
  - 架构概览：<https://github.com/zheznanohana/nekodrop/blob/main/docs/ARCHITECTURE.md>
  - LocalSend 互传说明：<https://github.com/zheznanohana/nekodrop/blob/main/docs/wiki/Android-and-LocalSend.md>
- OWL（Open Wireless Link，GPL-3.0，未维护）：<https://github.com/seemoo-lab/owl>
- OpenDrop（GPL-3.0）：<https://github.com/seemoo-lab/opendrop>
- owly（omdrop-owl，MIT，Linux）：<https://github.com/t4t5/owly>
- open-airdrop-windows（GPL-3.0）：<https://github.com/parsakhaz/open-airdrop-windows>
- PulseIt / windows-airdrop（开发者预览，指定 USB 网卡 + 管理员驱动配置）：<https://github.com/gsl0001/windows-airdrop>
- AirDrop-for-Everything（MIT，Windows 仅 LAN + BLE，无 AWDL）：<https://github.com/BenItBuhner/AirDrop-for-Everything>
- LocalSend 官网：<https://localsend.org/>
