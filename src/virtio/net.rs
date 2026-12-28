//! VirtIO-net (`DeviceID = 1`) over VirtIO-MMIO v2 (`VR04`, `0xD000_4000`, IRQ 10)
//! with zero-admin userspace Ethernet/ARP/IPv4/ICMP/UDP/TCP NAT powered by `smoltcp`.

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken};
use smoltcp::socket::tcp;
use smoltcp::time::Instant as SmolInstant;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpListenEndpoint};

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_NET;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

/// Modern VirtIO 1.0+ `struct virtio_net_hdr_v1` size (always 12 bytes with `VIRTIO_F_VERSION_1`).
pub const VIRTIO_NET_HDR_SIZE: usize = 12;

const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
const VIRTIO_NET_S_LINK_UP: u16 = 1;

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

const UPSTREAM_DNS_PRIMARY: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(1, 1, 1, 1), 53);
const UPSTREAM_DNS_FALLBACK: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53);

const ETH_HEADER_LEN: usize = 14;
const ETH_TYPE_IPV4: u16 = 0x0800;
const ETH_TYPE_ARP: u16 = 0x0806;
const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;
const MAX_ETH_FRAME: usize = 1514;
const TCP_SOCKET_BUF_SIZE: usize = 65_536;
const MAX_TCP_SESSIONS: usize = 128;
const MAX_UDP_SESSIONS: usize = 64;
const UDP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const DNS_FALLBACK_DELAY: Duration = Duration::from_millis(500);
const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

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

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

struct NatPhyDevice {
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
}

impl NatPhyDevice {
    fn new() -> Self {
        Self {
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
        }
    }
}

struct NatRxToken(Vec<u8>);

impl RxToken for NatRxToken {
    fn consume<R, F>(self, f: F) -> R
    where
        F: FnOnce(&[u8]) -> R,
    {
        f(&self.0)
    }
}

struct NatTxToken<'a>(&'a mut VecDeque<Vec<u8>>);

impl TxToken for NatTxToken<'_> {
    fn consume<R, F>(self, len: usize, f: F) -> R
    where
        F: FnOnce(&mut [u8]) -> R,
    {
        let mut buf = vec![0u8; len];
        let res = f(&mut buf);
        self.0.push_back(buf);
        res
    }
}

impl Device for NatPhyDevice {
    type RxToken<'a> = NatRxToken;
    type TxToken<'a> = NatTxToken<'a>;

    fn receive(
        &mut self,
        _timestamp: SmolInstant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let frame = self.rx_queue.pop_front()?;
        Some((NatRxToken(frame), NatTxToken(&mut self.tx_queue)))
    }

    fn transmit(&mut self, _timestamp: SmolInstant) -> Option<Self::TxToken<'_>> {
        Some(NatTxToken(&mut self.tx_queue))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ethernet;
        caps.max_transmission_unit = MAX_ETH_FRAME;
        caps.max_burst_size = Some(64);
        caps
    }
}

enum HostTcpState {
    Connecting(mpsc::Receiver<Result<TcpStream, String>>),
    Connected(TcpStream),
    Failed,
}

struct TcpNatSession {
    handle: SocketHandle,
    guest_ep: (Ipv4Addr, u16),
    remote_ep: (Ipv4Addr, u16),
    host_state: HostTcpState,
    to_host_buf: VecDeque<u8>,
    to_guest_buf: VecDeque<u8>,
    host_eof: bool,
    guest_closed_write: bool,
    abort_issued: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct UdpNatKey {
    guest_src_port: u16,
    orig_dst_ip: Ipv4Addr,
    orig_dst_port: u16,
}

struct UdpNatSession {
    socket: UdpSocket,
    is_dns: bool,
    last_query: Vec<u8>,
    retried_fallback: bool,
    replied: bool,
    last_activity: Instant,
}

/// Pure-Rust userspace Ethernet/ARP/IPv4/ICMP/UDP/TCP NAT engine backed by `smoltcp`.
pub struct UserspaceNat {
    phy: NatPhyDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    tcp_sessions: Vec<TcpNatSession>,
    udp_sessions: HashMap<UdpNatKey, UdpNatSession>,
    mesh_dns: HashMap<String, Ipv4Addr>,
    mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    guest_mac: [u8; 6],
    next_ip_id: u16,
    start_instant: Instant,
    waker: VcpuWaker,
}

impl UserspaceNat {
    /// Creates a new userspace NAT gateway bound to `10.0.2.2/24` and `10.0.2.3/24` with `any_ip`.
    #[must_use]
    pub fn new(waker: VcpuWaker) -> Self {
        Self::with_mesh(waker, HashMap::new(), HashMap::new())
    }

    /// Creates a userspace NAT gateway with built-in compose service DNS `A` records
    /// and private mesh `(virtual_ip, service_port) -> 127.0.0.1:<host_port>` TCP routes.
    #[must_use]
    pub fn with_mesh(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    ) -> Self {
        let mut phy = NatPhyDevice::new();
        let config = Config::new(HardwareAddress::Ethernet(EthernetAddress(GATEWAY_MAC)));
        let mut iface = Interface::new(config, &mut phy, SmolInstant::from_micros(0));
        iface.set_any_ip(true);
        iface.update_ip_addrs(|addrs| {
            let _gw_ok = addrs.push(IpCidr::new(IpAddress::Ipv4(GATEWAY_IP), 24));
            let _dns_ok = addrs.push(IpCidr::new(IpAddress::Ipv4(DNS_IP), 24));
        });
        let _route_ok = iface.routes_mut().add_default_ipv4_route(GATEWAY_IP);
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
        }
    }

    fn smol_now(&self) -> SmolInstant {
        SmolInstant::from_micros(self.start_instant.elapsed().as_micros() as i64)
    }

    /// Processes a raw Ethernet frame transmitted by the guest (`virtio-net` TX).
    pub fn handle_guest_frame(&mut self, frame: &[u8], stats: &mut NetStats) {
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

    fn handle_guest_udp(
        &mut self,
        _src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        l4: &[u8],
        stats: &mut NetStats,
    ) {
        if l4.len() < 8 {
            return;
        }
        let src_port = u16::from_be_bytes([l4[0], l4[1]]);
        let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
        let udp_len = usize::from(u16::from_be_bytes([l4[4], l4[5]]));
        if udp_len < 8 || udp_len > l4.len() {
            return;
        }
        let payload = &l4[8..udp_len];
        let key = UdpNatKey {
            guest_src_port: src_port,
            orig_dst_ip: dst_ip,
            orig_dst_port: dst_port,
        };
        let is_dns = dst_ip == DNS_IP && dst_port == 53;
        if is_dns {
            if let Some(reply) = crate::mesh::try_build_dns_reply(payload, &self.mesh_dns) {
                stats.dns_queries += 1;
                stats.dns_replies += 1;
                if let Some(frame) =
                    self.build_udp_reply_frame(DNS_IP, 53, GUEST_IP, src_port, &reply)
                {
                    self.phy.tx_queue.push_back(frame);
                }
                return;
            }
        }
        let target = if is_dns {
            UPSTREAM_DNS_PRIMARY
        } else if dst_ip == GATEWAY_IP {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, dst_port)
        } else {
            SocketAddrV4::new(dst_ip, dst_port)
        };

        if !self.udp_sessions.contains_key(&key) {
            if self.udp_sessions.len() >= MAX_UDP_SESSIONS {
                self.prune_oldest_udp();
            }
            let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else {
                stats.errors += 1;
                return;
            };
            if sock.set_nonblocking(true).is_err() {
                stats.errors += 1;
                return;
            }
            self.udp_sessions.insert(
                key,
                UdpNatSession {
                    socket: sock,
                    is_dns,
                    last_query: Vec::new(),
                    retried_fallback: false,
                    replied: false,
                    last_activity: Instant::now(),
                },
            );
        }

        if let Some(sess) = self.udp_sessions.get_mut(&key) {
            sess.last_activity = Instant::now();
            sess.replied = false;
            sess.retried_fallback = false;
            if is_dns {
                sess.last_query = payload.to_vec();
                stats.dns_queries += 1;
            }
            match sess.socket.send_to(payload, target) {
                Ok(_) => {
                    stats.udp_nat_tx += 1;
                }
                Err(_) => {
                    if is_dns {
                        if sess.socket.send_to(payload, UPSTREAM_DNS_FALLBACK).is_ok() {
                            sess.retried_fallback = true;
                            stats.udp_nat_tx += 1;
                        } else {
                            stats.errors += 1;
                        }
                    } else {
                        stats.errors += 1;
                    }
                }
            }
        }
    }

    fn prune_oldest_udp(&mut self) {
        let oldest = self
            .udp_sessions
            .iter()
            .min_by_key(|(_, s)| s.last_activity)
            .map(|(k, _)| *k);
        if let Some(k) = oldest {
            self.udp_sessions.remove(&k);
        }
    }

    fn maybe_spawn_tcp_session(
        &mut self,
        src_ip: Ipv4Addr,
        dst_ip: Ipv4Addr,
        l4: &[u8],
        stats: &mut NetStats,
    ) {
        if l4.len() < 20 {
            return;
        }
        let src_port = u16::from_be_bytes([l4[0], l4[1]]);
        let dst_port = u16::from_be_bytes([l4[2], l4[3]]);
        let flags = l4[13];
        let is_pure_syn = (flags & 0x02) != 0 && (flags & 0x10) == 0;
        if !is_pure_syn {
            return;
        }
        if self
            .tcp_sessions
            .iter()
            .any(|s| s.guest_ep == (src_ip, src_port) && s.remote_ep == (dst_ip, dst_port))
        {
            return;
        }
        if self.tcp_sessions.len() >= MAX_TCP_SESSIONS {
            stats.errors += 1;
            return;
        }

        let rx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_SOCKET_BUF_SIZE]);
        let tx_buf = tcp::SocketBuffer::new(vec![0u8; TCP_SOCKET_BUF_SIZE]);
        let mut sock = tcp::Socket::new(rx_buf, tx_buf);
        let listen_ep = IpListenEndpoint {
            addr: Some(IpAddress::Ipv4(dst_ip)),
            port: dst_port,
        };
        if sock.listen(listen_ep).is_err() {
            stats.errors += 1;
            return;
        }
        let handle = self.sockets.add(sock);

        let host_target = if let Some(&mesh_port) = self.mesh_tcp_routes.get(&(dst_ip, dst_port)) {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, mesh_port)
        } else if dst_ip == GATEWAY_IP {
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, dst_port)
        } else {
            SocketAddrV4::new(dst_ip, dst_port)
        };
        let (tx, rx) = mpsc::channel::<Result<TcpStream, String>>();
        let waker = self.waker.clone();
        thread::spawn(move || {
            let res = TcpStream::connect_timeout(&host_target.into(), TCP_CONNECT_TIMEOUT)
                .map_err(|e| e.to_string())
                .and_then(|stream| {
                    stream.set_nodelay(true).map_err(|e| e.to_string())?;
                    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
                    Ok(stream)
                });
            let _sent = tx.send(res);
            waker.wake();
        });

        stats.tcp_sessions_opened += 1;
        self.tcp_sessions.push(TcpNatSession {
            handle,
            guest_ep: (src_ip, src_port),
            remote_ep: (dst_ip, dst_port),
            host_state: HostTcpState::Connecting(rx),
            to_host_buf: VecDeque::new(),
            to_guest_buf: VecDeque::new(),
            host_eof: false,
            guest_closed_write: false,
            abort_issued: false,
        });
    }

    /// Advances `smoltcp`, drains host UDP/TCP sockets, and emits pending Ethernet frames.
    pub fn poll(&mut self, stats: &mut NetStats) {
        let now = self.smol_now();
        let _poll1 = self.iface.poll(now, &mut self.phy, &mut self.sockets);
        self.poll_udp_sessions(stats);
        self.poll_tcp_sessions(stats);
        let now2 = self.smol_now();
        let _poll2 = self.iface.poll(now2, &mut self.phy, &mut self.sockets);
    }

    fn poll_udp_sessions(&mut self, stats: &mut NetStats) {
        let mut recv_buf = [0u8; 2048];
        let mut replies: Vec<(UdpNatKey, Vec<u8>)> = Vec::new();
        let now = Instant::now();

        for (&key, sess) in &mut self.udp_sessions {
            loop {
                match sess.socket.recv_from(&mut recv_buf) {
                    Ok((n, _peer)) => {
                        sess.last_activity = now;
                        sess.replied = true;
                        stats.udp_nat_rx += 1;
                        if sess.is_dns {
                            stats.dns_replies += 1;
                        }
                        replies.push((key, recv_buf[..n].to_vec()));
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }

            if sess.is_dns
                && !sess.replied
                && !sess.retried_fallback
                && !sess.last_query.is_empty()
                && now.duration_since(sess.last_activity) >= DNS_FALLBACK_DELAY
            {
                sess.retried_fallback = true;
                if sess
                    .socket
                    .send_to(&sess.last_query, UPSTREAM_DNS_FALLBACK)
                    .is_ok()
                {
                    stats.udp_nat_tx += 1;
                }
            }
        }

        self.udp_sessions
            .retain(|_, s| now.duration_since(s.last_activity) < UDP_IDLE_TIMEOUT);

        for (key, payload) in replies {
            if let Some(frame) = self.build_udp_reply_frame(
                key.orig_dst_ip,
                key.orig_dst_port,
                GUEST_IP,
                key.guest_src_port,
                &payload,
            ) {
                self.phy.tx_queue.push_back(frame);
            }
        }
    }

    fn poll_tcp_sessions(&mut self, stats: &mut NetStats) {
        let mut scratch = [0u8; 16_384];
        let mut finished_indices: Vec<usize> = Vec::new();

        for (idx, sess) in self.tcp_sessions.iter_mut().enumerate() {
            // 1. Check async TCP connect completion
            if let HostTcpState::Connecting(rx) = &sess.host_state {
                match rx.try_recv() {
                    Ok(Ok(stream)) => {
                        sess.host_state = HostTcpState::Connected(stream);
                        stats.tcp_sessions_established += 1;
                    }
                    Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                        sess.host_state = HostTcpState::Failed;
                        stats.tcp_connect_errors += 1;
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }

            let sock = self.sockets.get_mut::<tcp::Socket<'_>>(sess.handle);

            if matches!(sess.host_state, HostTcpState::Failed) {
                if !sess.abort_issued {
                    sock.abort();
                    sess.abort_issued = true;
                }
                if sock.state() == tcp::State::Closed {
                    finished_indices.push(idx);
                }
                continue;
            }

            if let HostTcpState::Connected(stream) = &mut sess.host_state {
                // Guest -> Host
                while sock.can_recv() && sess.to_host_buf.len() < TCP_SOCKET_BUF_SIZE {
                    let cap = TCP_SOCKET_BUF_SIZE - sess.to_host_buf.len();
                    let recv_res = sock.recv(|data| {
                        let take = data.len().min(cap);
                        sess.to_host_buf.extend(&data[..take]);
                        (take, take)
                    });
                    match recv_res {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                while !sess.to_host_buf.is_empty() {
                    let (front, _) = sess.to_host_buf.as_slices();
                    if front.is_empty() {
                        sess.to_host_buf.make_contiguous();
                        continue;
                    }
                    match stream.write(front) {
                        Ok(0) => {
                            sock.abort();
                            break;
                        }
                        Ok(n) => {
                            sess.to_host_buf.drain(..n);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            sock.abort();
                            break;
                        }
                    }
                }
                if sock.state() == tcp::State::CloseWait
                    && sess.to_host_buf.is_empty()
                    && !sess.guest_closed_write
                {
                    let _sd = stream.shutdown(Shutdown::Write);
                    sess.guest_closed_write = true;
                }

                // Host -> Guest
                if !sess.host_eof {
                    while sess.to_guest_buf.len() < TCP_SOCKET_BUF_SIZE {
                        let cap =
                            (TCP_SOCKET_BUF_SIZE - sess.to_guest_buf.len()).min(scratch.len());
                        match stream.read(&mut scratch[..cap]) {
                            Ok(0) => {
                                sess.host_eof = true;
                                break;
                            }
                            Ok(n) => {
                                sess.to_guest_buf.extend(&scratch[..n]);
                            }
                            Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => {
                                sess.host_eof = true;
                                break;
                            }
                        }
                    }
                }
                while sock.can_send() && !sess.to_guest_buf.is_empty() {
                    let (front, _) = sess.to_guest_buf.as_slices();
                    if front.is_empty() {
                        sess.to_guest_buf.make_contiguous();
                        continue;
                    }
                    match sock.send_slice(front) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            sess.to_guest_buf.drain(..n);
                        }
                    }
                }
                if sess.host_eof
                    && sess.to_guest_buf.is_empty()
                    && matches!(
                        sock.state(),
                        tcp::State::Established | tcp::State::CloseWait
                    )
                {
                    sock.close();
                }
            }

            if sock.state() == tcp::State::Closed {
                finished_indices.push(idx);
            }
        }

        for idx in finished_indices.into_iter().rev() {
            let sess = self.tcp_sessions.remove(idx);
            self.sockets.remove(sess.handle);
            stats.tcp_sessions_closed += 1;
        }
    }

    fn build_udp_reply_frame(
        &mut self,
        src_ip: Ipv4Addr,
        src_port: u16,
        dst_ip: Ipv4Addr,
        dst_port: u16,
        payload: &[u8],
    ) -> Option<Vec<u8>> {
        let udp_len = 8usize.checked_add(payload.len())?;
        let ip_len = 20usize.checked_add(udp_len)?;
        let total_len = ETH_HEADER_LEN.checked_add(ip_len)?;
        if total_len > MAX_ETH_FRAME {
            return None;
        }

        let mut frame = vec![0u8; total_len];
        // Ethernet header
        frame[0..6].copy_from_slice(&self.guest_mac);
        frame[6..12].copy_from_slice(&GATEWAY_MAC);
        frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());

        // IPv4 header
        let ip_id = self.next_ip_id;
        self.next_ip_id = self.next_ip_id.wrapping_add(1);
        let ip = &mut frame[ETH_HEADER_LEN..ETH_HEADER_LEN + 20];
        ip[0] = 0x45;
        ip[1] = 0;
        ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
        ip[4..6].copy_from_slice(&ip_id.to_be_bytes());
        ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't Fragment
        ip[8] = 64; // TTL
        ip[9] = IP_PROTO_UDP;
        ip[10..12].copy_from_slice(&[0, 0]);
        ip[12..16].copy_from_slice(&src_ip.octets());
        ip[16..20].copy_from_slice(&dst_ip.octets());
        let ip_cksum = internet_checksum(ip);
        ip[10..12].copy_from_slice(&ip_cksum.to_be_bytes());

        // UDP header + payload
        let udp_off = ETH_HEADER_LEN + 20;
        frame[udp_off..udp_off + 2].copy_from_slice(&src_port.to_be_bytes());
        frame[udp_off + 2..udp_off + 4].copy_from_slice(&dst_port.to_be_bytes());
        frame[udp_off + 4..udp_off + 6].copy_from_slice(&(udp_len as u16).to_be_bytes());
        frame[udp_off + 6..udp_off + 8].copy_from_slice(&[0, 0]);
        frame[udp_off + 8..].copy_from_slice(payload);

        let udp_cksum = udp_ipv4_checksum(src_ip, dst_ip, &frame[udp_off..]);
        frame[udp_off + 6..udp_off + 8].copy_from_slice(&udp_cksum.to_be_bytes());
        Some(frame)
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

fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let (chunks, remainder) = data.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    if let Some(&rem) = remainder.first() {
        sum += u32::from(u16::from_be_bytes([rem, 0]));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn udp_ipv4_checksum(src_ip: Ipv4Addr, dst_ip: Ipv4Addr, udp_segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let s = src_ip.octets();
    let d = dst_ip.octets();
    sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
    sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
    sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
    sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
    sum += u32::from(IP_PROTO_UDP);
    sum += udp_segment.len() as u32;

    let (chunks, remainder) = udp_segment.as_chunks::<2>();
    for c in chunks {
        sum += u32::from(u16::from_be_bytes(*c));
    }
    if let Some(&rem) = remainder.first() {
        sum += u32::from(u16::from_be_bytes([rem, 0]));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let res = !(sum as u16);
    if res == 0 {
        0xFFFF
    } else {
        res
    }
}

/// VirtIO-net (`DeviceID = 1`) device exposing guest `eth0` backed by [`UserspaceNat`].
pub struct VirtioNet {
    transport: MmioTransport,
    nat: UserspaceNat,
    local_stats: NetStats,
    stats: Arc<Mutex<NetStats>>,
}

impl VirtioNet {
    /// Creates a new `VirtioNet` device with MAC `02:57:48:50:58:01` and `smoltcp` userspace NAT.
    #[must_use]
    pub fn new(waker: VcpuWaker) -> (Self, Arc<Mutex<NetStats>>) {
        Self::with_mesh(waker, HashMap::new(), HashMap::new())
    }

    /// Creates a `VirtioNet` device configured with compose service DNS and private mesh routes.
    #[must_use]
    pub fn with_mesh(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    ) -> (Self, Arc<Mutex<NetStats>>) {
        let features = VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;
        let local_stats = NetStats {
            guest_mac: format_mac(GUEST_MAC),
            gateway_ip: GATEWAY_IP.to_string(),
            dns_ip: DNS_IP.to_string(),
            ..NetStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));
        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_NET, features, 2),
            nat: UserspaceNat::with_mesh(waker, mesh_dns, mesh_tcp_routes),
            local_stats,
            stats: Arc::clone(&stats),
        };
        (dev, stats)
    }

    fn config_space() -> [u8; 12] {
        let mut cfg = [0u8; 12];
        cfg[0..6].copy_from_slice(&GUEST_MAC);
        cfg[6..8].copy_from_slice(&VIRTIO_NET_S_LINK_UP.to_le_bytes());
        cfg[8..10].copy_from_slice(&1u16.to_le_bytes()); // max_virtqueue_pairs
        cfg[10..12].copy_from_slice(&1500u16.to_le_bytes()); // mtu
        cfg
    }

    fn sync_stats(&mut self) {
        self.local_stats.total_reads = self.transport.total_reads;
        self.local_stats.total_writes = self.transport.total_writes;
        self.local_stats.queue_notifies = self.transport.queue_notifies;
        self.local_stats.max_status_seen = self.transport.max_status_seen;
        if let Ok(mut st) = self.stats.lock() {
            *st = self.local_stats.clone();
        }
    }

    fn process_tx_queue(&mut self, ram: &mut PageBuffer) -> bool {
        let mut processed_any = false;
        loop {
            let popped = match self.transport.queues[1].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            self.handle_tx_chain(&chain, ram);
            if self.transport.queues[1].push_used(ram, head, 0).is_err() {
                self.local_stats.errors += 1;
            }
            processed_any = true;
        }
        processed_any
    }

    fn handle_tx_chain(&mut self, chain: &[VirtDesc], ram: &PageBuffer) {
        let mut raw = Vec::new();
        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 && desc.len > 0 {
                let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) else {
                    self.local_stats.errors += 1;
                    return;
                };
                raw.extend_from_slice(slice);
            }
        }
        if raw.len() <= VIRTIO_NET_HDR_SIZE {
            return;
        }
        let frame = &raw[VIRTIO_NET_HDR_SIZE..];
        self.local_stats.tx_frames += 1;
        self.local_stats.tx_bytes += frame.len() as u64;
        self.nat.handle_guest_frame(frame, &mut self.local_stats);
    }

    fn write_rx_chain(
        chain: &[VirtDesc],
        frame: &[u8],
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        let hdr = [0u8; VIRTIO_NET_HDR_SIZE];
        let total_len = VIRTIO_NET_HDR_SIZE + frame.len();
        let mut written = 0usize;

        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 || desc.len == 0 {
                continue;
            }
            if written >= total_len {
                break;
            }
            let mut desc_off = 0usize;
            let desc_len = desc.len as usize;
            while desc_off < desc_len && written < total_len {
                if written < VIRTIO_NET_HDR_SIZE {
                    let take = (VIRTIO_NET_HDR_SIZE - written).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &hdr[written..written + take])?;
                    written += take;
                    desc_off += take;
                } else {
                    let f_off = written - VIRTIO_NET_HDR_SIZE;
                    let take = (frame.len() - f_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &frame[f_off..f_off + take])?;
                    written += take;
                    desc_off += take;
                }
            }
        }

        if written != total_len {
            return Err(format!(
                "virtio-net RX chain too small: wrote {written}/{total_len} bytes"
            ));
        }
        Ok(written as u32)
    }

    fn flush_rx_queue(&mut self, ram: &mut PageBuffer) -> bool {
        if !self.transport.queues[0].ready {
            return false;
        }
        let mut pushed_any = false;
        while self.nat.peek_guest_rx().is_some() {
            let popped = match self.transport.queues[0].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            let Some(frame) = self.nat.pop_guest_rx() else {
                break;
            };
            match Self::write_rx_chain(&chain, &frame, ram) {
                Ok(written) => {
                    if self.transport.queues[0]
                        .push_used(ram, head, written)
                        .is_ok()
                    {
                        self.local_stats.rx_frames += 1;
                        self.local_stats.rx_bytes += frame.len() as u64;
                        pushed_any = true;
                    } else {
                        self.local_stats.errors += 1;
                    }
                }
                Err(_) => {
                    self.local_stats.errors += 1;
                    if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                        self.local_stats.errors += 1;
                    }
                }
            }
        }
        pushed_any
    }
}

impl MmioDevice for VirtioNet {
    fn name(&self) -> &'static str {
        "virtio-net"
    }

    fn mmio_read(
        &mut self,
        offset: u32,
        size: usize,
        data: &mut [u8; 8],
        _ram: &mut PageBuffer,
    ) -> IrqAction {
        if offset >= 0x100 {
            self.transport.total_reads += 1;
            let cfg = Self::config_space();
            read_config_bytes(&cfg, (offset - 0x100) as usize, size, data);
        } else {
            let val = self.transport.read_common_u32(offset);
            write_le_u32_to_slice(val, size, data);
        }
        self.sync_stats();
        IrqAction::None
    }

    fn mmio_write(
        &mut self,
        offset: u32,
        size: usize,
        data: &[u8; 8],
        ram: &mut PageBuffer,
    ) -> IrqAction {
        if offset >= 0x100 {
            self.transport.total_writes += 1;
            self.sync_stats();
            return IrqAction::None;
        }
        let val = read_le_u32_from_slice(data, size);
        let (notify_q, irq) = self.transport.write_common_u32(offset, val);
        let mut signal = false;
        match notify_q {
            Some(0) => {
                self.nat.poll(&mut self.local_stats);
                if self.flush_rx_queue(ram) {
                    signal = true;
                }
            }
            Some(1) => {
                if self.process_tx_queue(ram) {
                    signal = true;
                }
                self.nat.poll(&mut self.local_stats);
                if self.flush_rx_queue(ram) {
                    signal = true;
                }
            }
            Some(_) | None => {}
        }
        self.sync_stats();
        if signal {
            self.transport.signal_used_ring()
        } else {
            irq
        }
    }

    fn poll(&mut self, ram: &mut PageBuffer) -> IrqAction {
        self.nat.poll(&mut self.local_stats);
        let pushed = self.flush_rx_queue(ram);
        self.sync_stats();
        if pushed {
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_arp_request(sender_mac: [u8; 6], sender_ip: Ipv4Addr, target_ip: Ipv4Addr) -> Vec<u8> {
        let mut frame = vec![0u8; 42];
        // Ethernet broadcast
        frame[0..6].copy_from_slice(&[0xFF; 6]);
        frame[6..12].copy_from_slice(&sender_mac);
        frame[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
        // ARP header (Ethernet=1, IPv4=0x0800, hlen=6, plen=4, op=1 Request)
        frame[14..16].copy_from_slice(&1u16.to_be_bytes());
        frame[16..18].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        frame[18] = 6;
        frame[19] = 4;
        frame[20..22].copy_from_slice(&1u16.to_be_bytes());
        frame[22..28].copy_from_slice(&sender_mac);
        frame[28..32].copy_from_slice(&sender_ip.octets());
        frame[32..38].copy_from_slice(&[0u8; 6]);
        frame[38..42].copy_from_slice(&target_ip.octets());
        frame
    }

    #[test]
    fn userspace_nat_replies_to_arp_for_gateway_and_dns() {
        let mut nat = UserspaceNat::new(VcpuWaker::new());
        let mut stats = NetStats::default();

        for target_ip in [GATEWAY_IP, DNS_IP] {
            let req = build_arp_request(GUEST_MAC, GUEST_IP, target_ip);
            nat.handle_guest_frame(&req, &mut stats);

            let reply = nat.pop_guest_rx().expect("expected ARP reply frame");
            assert!(reply.len() >= 42);
            // Ethernet dst == guest MAC, src == gateway MAC, type == ARP
            assert_eq!(&reply[0..6], &GUEST_MAC);
            assert_eq!(&reply[6..12], &GATEWAY_MAC);
            assert_eq!(u16::from_be_bytes([reply[12], reply[13]]), ETH_TYPE_ARP);
            // ARP op == 2 (Reply), sender MAC == gateway MAC, sender IP == target_ip
            assert_eq!(u16::from_be_bytes([reply[20], reply[21]]), 2);
            assert_eq!(&reply[22..28], &GATEWAY_MAC);
            assert_eq!(&reply[28..32], &target_ip.octets());
            assert_eq!(&reply[32..38], &GUEST_MAC);
            assert_eq!(&reply[38..42], &GUEST_IP.octets());
        }
        assert_eq!(stats.arp_requests, 2);
    }

    #[test]
    fn userspace_nat_replies_to_icmp_echo_for_gateway() {
        let mut nat = UserspaceNat::new(VcpuWaker::new());
        let mut stats = NetStats::default();

        // Populate ARP first
        let arp = build_arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
        nat.handle_guest_frame(&arp, &mut stats);
        let _arp_reply = nat.pop_guest_rx().unwrap();

        // Build Ethernet + IPv4 + ICMP Echo Request (type=8, code=0, id=0x1234, seq=1)
        let mut frame = vec![0u8; 14 + 20 + 12];
        frame[0..6].copy_from_slice(&GATEWAY_MAC);
        frame[6..12].copy_from_slice(&GUEST_MAC);
        frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        let ip = &mut frame[14..34];
        ip[0] = 0x45;
        ip[2..4].copy_from_slice(&32u16.to_be_bytes());
        ip[8] = 64;
        ip[9] = IP_PROTO_ICMP;
        ip[12..16].copy_from_slice(&GUEST_IP.octets());
        ip[16..20].copy_from_slice(&GATEWAY_IP.octets());
        let ip_ck = internet_checksum(ip);
        ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

        let icmp = &mut frame[34..46];
        icmp[0] = 8; // Echo Request
        icmp[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
        icmp[6..8].copy_from_slice(&1u16.to_be_bytes());
        icmp[8..12].copy_from_slice(b"PING");
        let icmp_ck = internet_checksum(icmp);
        icmp[2..4].copy_from_slice(&icmp_ck.to_be_bytes());

        nat.handle_guest_frame(&frame, &mut stats);
        let reply = nat.pop_guest_rx().expect("expected ICMP Echo Reply frame");
        assert_eq!(u16::from_be_bytes([reply[12], reply[13]]), ETH_TYPE_IPV4);
        assert_eq!(reply[14 + 9], IP_PROTO_ICMP);
        assert_eq!(&reply[14 + 12..14 + 16], &GATEWAY_IP.octets());
        assert_eq!(&reply[14 + 16..14 + 20], &GUEST_IP.octets());
        assert_eq!(reply[34], 0); // Echo Reply
        assert_eq!(&reply[42..46], b"PING");
        assert_eq!(stats.icmp_echo_requests, 1);
    }

    #[test]
    fn userspace_nat_tcp_syn_to_external_ip_emits_syn_ack() {
        let mut nat = UserspaceNat::new(VcpuWaker::new());
        let mut stats = NetStats::default();

        // Populate ARP
        let arp = build_arp_request(GUEST_MAC, GUEST_IP, GATEWAY_IP);
        nat.handle_guest_frame(&arp, &mut stats);
        let _arp_reply = nat.pop_guest_rx().unwrap();

        // Build Ethernet + IPv4 + TCP SYN from 10.0.2.15:54321 -> 104.20.23.154:80
        let dst_ip = Ipv4Addr::new(104, 20, 23, 154);
        let mut frame = vec![0u8; 14 + 20 + 20];
        frame[0..6].copy_from_slice(&GATEWAY_MAC);
        frame[6..12].copy_from_slice(&GUEST_MAC);
        frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        let ip = &mut frame[14..34];
        ip[0] = 0x45;
        ip[2..4].copy_from_slice(&40u16.to_be_bytes());
        ip[8] = 64;
        ip[9] = IP_PROTO_TCP;
        ip[12..16].copy_from_slice(&GUEST_IP.octets());
        ip[16..20].copy_from_slice(&dst_ip.octets());
        let ip_ck = internet_checksum(ip);
        ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

        let tcp = &mut frame[34..54];
        tcp[0..2].copy_from_slice(&54321u16.to_be_bytes());
        tcp[2..4].copy_from_slice(&80u16.to_be_bytes());
        tcp[4..8].copy_from_slice(&0x0102_0304u32.to_be_bytes()); // seq
        tcp[12] = 0x50; // data offset = 5 (20 bytes)
        tcp[13] = 0x02; // SYN
        tcp[14..16].copy_from_slice(&65535u16.to_be_bytes()); // window
                                                              // TCP pseudo-header checksum
        let mut sum: u32 = 0;
        let s = GUEST_IP.octets();
        let d = dst_ip.octets();
        sum += u32::from(u16::from_be_bytes([s[0], s[1]]));
        sum += u32::from(u16::from_be_bytes([s[2], s[3]]));
        sum += u32::from(u16::from_be_bytes([d[0], d[1]]));
        sum += u32::from(u16::from_be_bytes([d[2], d[3]]));
        sum += u32::from(IP_PROTO_TCP);
        sum += 20u32;
        let (chunks, _) = tcp.as_chunks::<2>();
        for c in chunks {
            sum += u32::from(u16::from_be_bytes(*c));
        }
        while (sum >> 16) != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        let tcp_ck = !(sum as u16);
        tcp[16..18].copy_from_slice(&tcp_ck.to_be_bytes());

        nat.handle_guest_frame(&frame, &mut stats);
        let syn_ack = nat
            .pop_guest_rx()
            .expect("expected TCP SYN-ACK from smoltcp for external IP");
        assert_eq!(
            u16::from_be_bytes([syn_ack[12], syn_ack[13]]),
            ETH_TYPE_IPV4
        );
        assert_eq!(syn_ack[14 + 9], IP_PROTO_TCP);
        assert_eq!(&syn_ack[14 + 12..14 + 16], &dst_ip.octets());
        assert_eq!(&syn_ack[14 + 16..14 + 20], &GUEST_IP.octets());
        let flags = syn_ack[34 + 13];
        assert_eq!(flags & 0x12, 0x12, "expected SYN|ACK flags");
    }

    #[test]
    fn virtio_net_config_space_exposes_mac_and_link_up() {
        let mut ram = PageBuffer::allocate(0x4000).unwrap();
        let (mut dev, _stats) = VirtioNet::new(VcpuWaker::new());

        let mut buf = [0u8; 8];
        dev.mmio_read(0x100, 4, &mut buf, &mut ram);
        assert_eq!(&buf[0..4], &GUEST_MAC[0..4]);
        dev.mmio_read(0x104, 4, &mut buf, &mut ram);
        assert_eq!(&buf[0..2], &GUEST_MAC[4..6]);
        assert_eq!(u16::from_le_bytes([buf[2], buf[3]]), VIRTIO_NET_S_LINK_UP);
    }

    #[test]
    fn userspace_nat_answers_mesh_dns_a_query_locally() {
        let mut dns_map = HashMap::new();
        dns_map.insert("backend".to_owned(), Ipv4Addr::new(10, 89, 0, 10));
        let mut nat = UserspaceNat::with_mesh(VcpuWaker::new(), dns_map, HashMap::new());
        let mut stats = NetStats::default();

        // Build DNS query payload for "backend" (QTYPE=A, QCLASS=IN)
        let mut dns_q = vec![
            0xAB, 0xCD, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        dns_q.push(7);
        dns_q.extend_from_slice(b"backend");
        dns_q.push(0);
        dns_q.extend_from_slice(&1u16.to_be_bytes());
        dns_q.extend_from_slice(&1u16.to_be_bytes());

        let udp_len = 8 + dns_q.len();
        let ip_len = 20 + udp_len;
        let mut frame = vec![0u8; ETH_HEADER_LEN + ip_len];
        frame[0..6].copy_from_slice(&GATEWAY_MAC);
        frame[6..12].copy_from_slice(&GUEST_MAC);
        frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        let ip = &mut frame[ETH_HEADER_LEN..ETH_HEADER_LEN + 20];
        ip[0] = 0x45;
        ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
        ip[8] = 64;
        ip[9] = IP_PROTO_UDP;
        ip[12..16].copy_from_slice(&GUEST_IP.octets());
        ip[16..20].copy_from_slice(&DNS_IP.octets());
        let ip_ck = internet_checksum(ip);
        ip[10..12].copy_from_slice(&ip_ck.to_be_bytes());

        let udp = &mut frame[ETH_HEADER_LEN + 20..];
        udp[0..2].copy_from_slice(&53000u16.to_be_bytes());
        udp[2..4].copy_from_slice(&53u16.to_be_bytes());
        udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
        udp[8..].copy_from_slice(&dns_q);

        nat.handle_guest_frame(&frame, &mut stats);
        let reply = nat
            .pop_guest_rx()
            .expect("expected local DNS A reply frame");
        assert_eq!(stats.dns_queries, 1);
        assert_eq!(stats.dns_replies, 1);
        let dns_resp = &reply[ETH_HEADER_LEN + 20 + 8..];
        assert_eq!(&dns_resp[0..2], &[0xAB, 0xCD]);
        assert_eq!(&dns_resp[dns_resp.len() - 4..], &[10, 89, 0, 10]);
    }
}
