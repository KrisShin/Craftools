//! 本机 IPv4 网卡枚举与网段候选计算（只依赖现有 `windows` crate，不新增网卡库）。
//!
//! 用途：
//! 1. 多播发现时在每个可用 IPv4 接口上加入 224.0.0.167 组，避免只绑定默认网卡漏掉有线/无线之一；
//! 2. 多播失败或手动刷新时按各网卡掩码生成同网段主机地址做 `/register` 回退扫描。
//!
//! 对 `/16` 等大网段只扫描本机所在 `/24` 的 254 个地址，避免一次刷新发出数万请求；
//! 过滤回环、未指定与 169.254/16 链路本地地址，减少无意义探测。

use std::net::{Ipv4Addr, UdpSocket};
use std::os::windows::io::AsRawSocket;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, NO_ERROR};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST,
    IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{
    setsockopt, AF_INET, IPPROTO_IP, IP_MULTICAST_IF, SOCKADDR_IN, SOCKET,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalInterface {
    pub ip: Ipv4Addr,
    pub prefix_len: u8,
}

/// 枚举处于 Up 状态、拥有 IPv4 单播地址的网卡地址（同一 IP 只保留一次）。
pub(crate) fn local_ipv4_interfaces() -> Vec<LocalInterface> {
    let mut size: u32 = 16 * 1024;
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
    let mut buffer: Vec<u64>;
    loop {
        // 用 u64 缓冲区保证 IP_ADAPTER_ADDRESSES_LH 所需指针对齐；按 8 字节向上取整。
        let words = (size as usize).div_ceil(8).max(1);
        buffer = vec![0u64; words];
        let ret = unsafe {
            GetAdaptersAddresses(
                AF_INET.0 as u32,
                flags,
                None,
                Some(buffer.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut size,
            )
        };
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            // API 已把实际所需字节数写回 size；上限防止异常环境无限增长。
            if size > 16 * 1024 * 1024 {
                return Vec::new();
            }
            continue;
        }
        if ret != NO_ERROR.0 {
            return Vec::new();
        }
        break;
    }

    let mut out: Vec<LocalInterface> = Vec::new();
    unsafe {
        let mut adapter = buffer.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        let mut adapter_guard = 0usize;
        while !adapter.is_null() && adapter_guard < 1024 {
            adapter_guard += 1;
            let a = &*adapter;
            if a.OperStatus == IfOperStatusUp {
                let mut unicast = a.FirstUnicastAddress;
                let mut unicast_guard = 0usize;
                while !unicast.is_null() && unicast_guard < 256 {
                    unicast_guard += 1;
                    let u = &*unicast;
                    if !u.Address.lpSockaddr.is_null()
                        && (u.Address.iSockaddrLength as usize)
                            >= std::mem::size_of::<SOCKADDR_IN>()
                    {
                        let sa = &*(u.Address.lpSockaddr as *const SOCKADDR_IN);
                        if sa.sin_family == AF_INET {
                            // S_addr 是网络字节序；from_be 后按 Ipv4Addr 的数值表示解析。
                            let ip = Ipv4Addr::from(u32::from_be(sa.sin_addr.S_un.S_addr));
                            let usable = !ip.is_loopback()
                                && !ip.is_unspecified()
                                && !ip.is_link_local()
                                && !ip.is_multicast();
                            if usable && !out.iter().any(|item| item.ip == ip) {
                                let prefix_len = if u.OnLinkPrefixLength == 0 {
                                    24
                                } else {
                                    u.OnLinkPrefixLength.min(32)
                                };
                                out.push(LocalInterface { ip, prefix_len });
                            }
                        }
                    }
                    unicast = u.Next;
                }
            }
            adapter = a.Next;
        }
    }
    out
}

/// 计算同网段候选主机：前缀长度小于 24 时按 /24 截断（最多 254 个候选），
/// 跳过本机、网络地址和广播地址；`/31`、`/32` 不产生候选。
pub(crate) fn subnet_candidates(local: Ipv4Addr, prefix_len: u8) -> Vec<Ipv4Addr> {
    let effective = prefix_len.clamp(24, 32);
    if effective >= 32 {
        return Vec::new();
    }
    let mask: u32 = u32::MAX << (32 - effective as u32);
    let ip = u32::from(local);
    let network = ip & mask;
    let broadcast = network | !mask;
    let mut out = Vec::new();
    if effective == 31 {
        // RFC 3021 /31 点对点：两个地址都可能是主机。
        for value in [network, broadcast] {
            let addr = Ipv4Addr::from(value);
            if addr != local {
                out.push(addr);
            }
        }
        return out;
    }
    for value in (network + 1)..broadcast {
        let addr = Ipv4Addr::from(value);
        if addr != local {
            out.push(addr);
            if out.len() >= 254 {
                break;
            }
        }
    }
    out
}

/// 设置 IPv4 多播出口网卡（`IP_MULTICAST_IF`），让 Announcement 从每个可用网卡发出。
/// 失败返回 false，由调用方回退到系统默认路由发送。
pub(crate) fn set_multicast_interface_v4(socket: &UdpSocket, iface: Ipv4Addr) -> bool {
    let octets = iface.octets();
    unsafe {
        setsockopt(
            SOCKET(socket.as_raw_socket() as usize),
            IPPROTO_IP.0,
            IP_MULTICAST_IF,
            Some(&octets),
        ) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_subnets_are_capped_to_local_slash_24() {
        let local = Ipv4Addr::new(10, 1, 5, 7);
        let candidates = subnet_candidates(local, 16);
        assert_eq!(candidates.len(), 253);
        assert!(candidates.len() <= 254);
        assert!(candidates
            .iter()
            .all(|ip| ip.octets()[0..3] == [10, 1, 5] && *ip != local));
        assert!(!candidates.contains(&Ipv4Addr::new(10, 1, 5, 0)));
        assert!(!candidates.contains(&Ipv4Addr::new(10, 1, 5, 255)));
    }

    #[test]
    fn small_subnet_candidates_exclude_network_broadcast_and_self() {
        let local = Ipv4Addr::new(192, 168, 1, 10);
        let candidates = subnet_candidates(local, 28);
        assert_eq!(candidates.len(), 13);
        assert!(candidates.contains(&Ipv4Addr::new(192, 168, 1, 1)));
        assert!(candidates.contains(&Ipv4Addr::new(192, 168, 1, 14)));
        assert!(!candidates.contains(&local));
        assert!(subnet_candidates(local, 32).is_empty());
    }
}
