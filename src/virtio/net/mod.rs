//! VirtIO-net (`DeviceID = 1`) over VirtIO-MMIO v2 (`VR04`, `0xD000_4000`, IRQ 10)
//! with zero-admin userspace Ethernet/ARP/IPv4/ICMP/UDP/TCP NAT powered by `smoltcp`.

mod device;
mod nat;
mod phy;
mod tcp;
mod tcp_rx;
mod udp;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::Duration;

use serde::Serialize;

pub use device::VirtioNet;
pub use nat::UserspaceNat;

/// Modern VirtIO 1.0+ `struct virtio_net_hdr_v1` size (always 12 bytes with `VIRTIO_F_VERSION_1`).
pub const VIRTIO_NET_HDR_SIZE: usize = 12;

pub(super) const VIRTIO_NET_F_CSUM: u64 = 1 << 0;
pub(super) const VIRTIO_NET_F_GUEST_CSUM: u64 = 1 << 1;
pub(super) const VIRTIO_NET_F_MTU: u64 = 1 << 3;
pub(super) const VIRTIO_NET_F_MAC: u64 = 1 << 5;
pub(super) const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
pub(super) const VIRTIO_NET_S_LINK_UP: u16 = 1;
pub(super) const VIRTIO_NET_HDR_F_DATA_VALID: u8 = 0x02;

/// Tuning flags for [`UserspaceNat`] and [`VirtioNet`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VirtioNetTuning {
    /// Batch TX ring drain before single `smoltcp` poll, 512 KiB TCP buffers, direct copy, throttled stats.
    pub fast_path: bool,
    /// Advertise MTU 9000 + `GUEST_CSUM` offload (`ChecksumCapabilities::ignored()`).
    pub jumbo_mtu: bool,
}

/// Guest interface MAC address (`02:57:48:50:58:01`, locally administered `"WHPX"`).
pub const GUEST_MAC: [u8; 6] = [0x02, 0x57, 0x48, 0x50, 0x58, 0x01];
/// Userspace NAT gateway MAC address (`02:57:48:50:58:02`).
pub const GATEWAY_MAC: [u8; 6] = [0x02, 0x57, 0x48, 0x50, 0x58, 0x02];

/// Guest IPv4 address configured by `whpx-ctr-init` (`whpx.net=1`).
pub const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);
/// Userspace NAT gateway IPv4 address (also maps outbound TCP/UDP to host `127.0.0.1`).
pub const GATEWAY_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
/// Virtual DNS forwarder IPv4 address written to `/etc/resolv.conf`.
pub const DNS_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 3);

pub(super) const UPSTREAM_DNS_PRIMARY: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53);
pub(super) const UPSTREAM_DNS_FALLBACK: SocketAddrV4 =
    SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53);

pub(super) const ETH_HEADER_LEN: usize = 14;
pub(super) const ETH_TYPE_IPV4: u16 = 0x0800;
pub(super) const ETH_TYPE_ARP: u16 = 0x0806;
pub(super) const IP_PROTO_ICMP: u8 = 1;
pub(super) const IP_PROTO_TCP: u8 = 6;
pub(super) const IP_PROTO_UDP: u8 = 17;
pub(super) const MAX_ETH_FRAME: usize = 1514;
pub(super) const JUMBO_MTU: u16 = 9000;
pub(super) const JUMBO_ETH_FRAME: usize = 9014;
pub(super) const NET_QUEUE_MAX_STD: u16 = 256;
pub(super) const NET_QUEUE_MAX_FAST: u16 = 1024;
pub(super) const TCP_SOCKET_BUF_SIZE: usize = 65_536;
pub(super) const TCP_SOCKET_BUF_FAST: usize = 1_048_576;
pub(super) const MAX_TCP_SESSIONS: usize = 128;
pub(super) const MAX_UDP_SESSIONS: usize = 64;
pub(super) const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const DNS_FALLBACK_DELAY: Duration = Duration::from_millis(500);
pub(super) const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Shared telemetry counters for [`VirtioNet`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct NetStats {
    pub guest_mac: String,
    pub gateway_ip: String,
    pub dns_ip: String,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub max_status_seen: u32,
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub arp_requests: u64,
    pub icmp_echo_requests: u64,
    pub udp_nat_tx: u64,
    pub udp_nat_rx: u64,
    pub dns_queries: u64,
    pub dns_replies: u64,
    pub tcp_sessions_opened: u64,
    pub tcp_sessions_established: u64,
    pub tcp_sessions_closed: u64,
    pub tcp_connect_errors: u64,
    pub errors: u64,
}

pub(super) fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

#[cfg(test)]
mod tests;
