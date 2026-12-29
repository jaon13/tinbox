//! Userspace Ethernet/ARP/IPv4/ICMP/UDP/TCP NAT engine backed by `smoltcp`.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::Instant;

use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};

use crate::vmm::vcpu_loop::VcpuWaker;

use super::phy::{self, NatPhyDevice};
use super::tcp::TcpNatSession;
use super::udp::{UdpNatKey, UdpNatSession};
use super::{
    NetStats, VirtioNetTuning, DNS_IP, ETH_HEADER_LEN, ETH_TYPE_ARP, ETH_TYPE_IPV4, GATEWAY_IP,
    GATEWAY_MAC, GUEST_MAC, IP_PROTO_ICMP, IP_PROTO_TCP, IP_PROTO_UDP, TCP_SOCKET_BUF_FAST,
    TCP_SOCKET_BUF_SIZE,
};

/// Pure-Rust userspace Ethernet/ARP/IPv4/ICMP/UDP/TCP NAT engine backed by `smoltcp`.
pub struct UserspaceNat {
    pub(super) phy: NatPhyDevice,
    iface: Interface,
    pub(super) sockets: SocketSet<'static>,
    pub(super) tcp_sessions: Vec<TcpNatSession>,
    pub(super) udp_sessions: HashMap<UdpNatKey, UdpNatSession>,
    pub(super) mesh_dns: HashMap<String, Ipv4Addr>,
    pub(super) mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    guest_mac: [u8; 6],
    next_ip_id: u16,
    start_instant: Instant,
    pub(super) waker: VcpuWaker,
    pub(super) tuning: VirtioNetTuning,
    pub(super) tcp_buf_size: usize,
    pub(super) poll_scratch: Vec<u8>,
}

impl UserspaceNat {
    /// Creates a new userspace NAT gateway bound to `10.0.2.2/24` and `10.0.2.3/24` with `any_ip`.
    #[must_use]
    pub fn new(waker: VcpuWaker) -> Self {
        Self::with_mesh_and_tuning(
            waker,
            HashMap::new(),
            HashMap::new(),
            VirtioNetTuning::default(),
        )
    }

    /// Creates a new userspace NAT gateway with compose mesh DNS/routes and default tuning.
    #[must_use]
    pub fn with_mesh(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    ) -> Self {
        Self::with_mesh_and_tuning(waker, mesh_dns, mesh_tcp_routes, VirtioNetTuning::default())
    }

    /// Creates a new userspace NAT gateway with compose service DNS, mesh routes, and tuning flags.
    #[must_use]
    pub fn with_mesh_and_tuning(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
        tuning: VirtioNetTuning,
    ) -> Self {
        let mut phy = NatPhyDevice::new(tuning.fast_path, tuning.jumbo_mtu);
        let config = Config::new(HardwareAddress::Ethernet(EthernetAddress(GATEWAY_MAC)));
        let mut iface = Interface::new(config, &mut phy, SmolInstant::from_micros(0));
        iface.set_any_ip(true);
        iface.update_ip_addrs(|addrs| {
            let _gw_ok = addrs.push(IpCidr::new(IpAddress::Ipv4(GATEWAY_IP), 24));
            let _dns_ok = addrs.push(IpCidr::new(IpAddress::Ipv4(DNS_IP), 24));
        });
        let _route_ok = iface.routes_mut().add_default_ipv4_route(GATEWAY_IP);
        let tcp_buf_size = if tuning.fast_path {
            TCP_SOCKET_BUF_FAST
        } else {
            TCP_SOCKET_BUF_SIZE
        };
        let scratch_len = if tuning.fast_path { 65_536 } else { 16_384 };
        Self {
            phy,
            iface,
            sockets: SocketSet::new(Vec::new()),
            tcp_sessions: Vec::new(),
            udp_sessions: HashMap::new(),
            mesh_dns,
            mesh_tcp_routes,
            guest_mac: GUEST_MAC,
            next_ip_id: 1,
            start_instant: Instant::now(),
            waker,
            tuning,
            tcp_buf_size,
            poll_scratch: vec![0u8; scratch_len],
        }
    }

    fn smol_now(&self) -> SmolInstant {
        SmolInstant::from_micros(self.start_instant.elapsed().as_micros() as i64)
    }

    /// Ingests one guest TX Ethernet frame into the queues without polling `smoltcp` yet.
    pub fn ingest_guest_frame(&mut self, frame: &[u8], stats: &mut NetStats) {
        if frame.len() < ETH_HEADER_LEN {
            return;
        }
        let mut src_mac = [0u8; 6];
        src_mac.copy_from_slice(&frame[6..12]);
        if (src_mac[0] & 1) == 0 && src_mac != [0; 6] {
            self.guest_mac = src_mac;
        }
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        match ethertype {
            ETH_TYPE_ARP => {
                stats.arp_requests += 1;
                self.phy.rx_queue.push_back(frame.to_vec());
            }
            ETH_TYPE_IPV4 => {
                self.handle_ipv4_frame(frame, stats);
            }
            _ => {}
        }
    }

    /// Processes a raw Ethernet frame transmitted by the guest (`virtio-net` TX) and polls immediately.
    pub fn handle_guest_frame(&mut self, frame: &[u8], stats: &mut NetStats) {
        self.ingest_guest_frame(frame, stats);
        self.poll(stats);
    }

    fn handle_ipv4_frame(&mut self, frame: &[u8], stats: &mut NetStats) {
        let ip = &frame[ETH_HEADER_LEN..];
        if ip.len() < 20 || (ip[0] >> 4) != 4 {
            return;
        }
        let ihl = usize::from(ip[0] & 0x0F) * 4;
        if ihl < 20 || ip.len() < ihl {
            return;
        }
        let total_len = usize::from(u16::from_be_bytes([ip[2], ip[3]])).min(ip.len());
        if total_len < ihl {
            return;
        }
        let proto = ip[9];
        let src_ip = Ipv4Addr::new(ip[12], ip[13], ip[14], ip[15]);
        let dst_ip = Ipv4Addr::new(ip[16], ip[17], ip[18], ip[19]);
        let l4 = &ip[ihl..total_len];

        match proto {
            IP_PROTO_UDP => {
                self.handle_guest_udp(src_ip, dst_ip, l4, stats);
            }
            IP_PROTO_TCP => {
                self.maybe_spawn_tcp_session(src_ip, dst_ip, l4, stats);
                self.phy.rx_queue.push_back(frame.to_vec());
            }
            IP_PROTO_ICMP => {
                if !l4.is_empty() && l4[0] == 8 {
                    stats.icmp_echo_requests += 1;
                }
                self.phy.rx_queue.push_back(frame.to_vec());
            }
            _ => {}
        }
    }

    /// Advances `smoltcp`, drains host UDP/TCP sockets, and emits pending Ethernet frames.
    pub fn poll(&mut self, stats: &mut NetStats) {
        let max_iters = if self.tuning.fast_path { 8 } else { 1 };
        for iter in 0..max_iters {
            let now = self.smol_now();
            let _poll1 = self.iface.poll(now, &mut self.phy, &mut self.sockets);
            if iter == 0 {
                self.poll_udp_sessions(stats);
            }
            let moved = self.poll_tcp_sessions(stats);
            let now2 = self.smol_now();
            let _poll2 = self.iface.poll(now2, &mut self.phy, &mut self.sockets);
            if !moved && self.phy.rx_queue.is_empty() {
                break;
            }
        }
    }

    pub(super) fn build_udp_reply_frame(
        &mut self,
        src_ip: Ipv4Addr,
        src_port: u16,
        dst_ip: Ipv4Addr,
        dst_port: u16,
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        let ip_id = self.next_ip_id;
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        phy::build_udp_reply_frame(
            self.guest_mac,
            ip_id,
            src_ip,
            src_port,
            dst_ip,
            dst_port,
            payload,
        )
    }

    /// Peeks the next Ethernet frame destined for the guest RX queue.
    #[must_use]
    pub fn peek_guest_rx(&self) -> Option<&Vec<u8>> {
        self.phy.tx_queue.front()
    }

    /// Pops the next Ethernet frame destined for the guest RX queue.
    pub fn pop_guest_rx(&mut self) -> Option<Vec<u8>> {
        self.phy.tx_queue.pop_front()
    }
}
