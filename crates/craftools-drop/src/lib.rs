//! craftools-drop — 纯 Rust 的 LocalSend v2.2 局域网互传能力层（M1，不含 UI/配置接入）。
//!
//! # 设计意图与边界
//!
//! - 面向「不引入第三方运行时、不提权、不改驱动」：只使用标准库线程/socket、`rustls`、`ureq`、
//!   `rcgen` 与现有 `windows` crate；不启动独立进程或 Windows 服务，所有后台线程属于主程序进程，
//!   `DropService::shutdown()` 关闭端口并结束线程。
//! - 对外只暴露 `DropService` + 事件/命令/快照与 `register_peer`（供手动添加设备/回环自测）；
//!   协议 DTO、HTTP 解析、证书细节全部留在内部模块，后续接 UI 时不需要了解 LocalSend 报文。
//! - 默认安全策略：HTTPS 自签证书 + 对端证书指纹 pin；接收前人工确认；收到的文件先写随机
//!   `.craftools-part`，校验 SHA-256 后原子发布且不覆盖同名文件；PIN 只允许 4–8 位数字并限流。
//! - 发现采用「多播 Announcement + `/register` 单播应答」，多播不可用或手动刷新时按网卡掩码做
//!   并发 16 的网段回退扫描（大网段截断为本机 `/24`）。
//! - 发送端在 prepare 前流式计算 SHA-256 并报告进度；上传 2 路并发、422 自动重试一次；
//!   任意失败/取消都会调用 `/cancel` 清理接收端临时文件。发送事件使用本地 `transfer_id`
//!   作为 `session_id`，因此哈希/等待对端确认阶段也能通过 `CancelSession` 取消。
//! - 内置网页互传（设计 §5.6）不在 M1 范围；`download` 固定为 `false`，`GET /` 返回 404。
//!
//! 验证：`cargo test -p craftools-drop`（协议、净化、发布、回环注册/上传/确认/PIN/取消），
//! 离线探针 `cargo run -p craftools-drop --bin drop_selftest`（回环流程，不依赖真实局域网）。

mod cert;
mod client;
mod http;
mod model;
mod net;
mod server;
mod service;
mod util;

pub use model::{
    DeviceInfo, DropCommand, DropEvent, DropOptions, DropSnapshot, DropStatus, IncomingFile,
    IncomingRequest, TransferDirection, TransferProgress, DEFAULT_PORT, MULTICAST_ADDR,
    PROTOCOL_VERSION,
};
pub use service::{probe_port_available, DropService};

#[cfg(test)]
mod tests;
