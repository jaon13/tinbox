//! VirtIO-vsock (`DeviceID = 19`) over VirtIO-MMIO v2 (`VR03`, `0xD000_3000`, IRQ 9).
//!
//! Bridges host loopback `TcpListener` ports (`-p <host_port>:<guest_port>`) into guest
//! `AF_VSOCK` stream listeners (`whpx.fwd=<guest_port>`) using the exact 44-byte
//! `virtio_vsock_hdr` wire protocol with full credit-based flow control.

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_VSOCK;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

/// Host context identifier (`VMADDR_CID_HOST`).
pub const VMADDR_CID_HOST: u64 = 2;
/// Default guest context identifier exposed in `virtio_vsock_config.guest_cid`.
pub const DEFAULT_GUEST_CID: u64 = 3;
/// Exact wire size of `struct virtio_vsock_hdr` in bytes.
pub const VSOCK_HDR_SIZE: usize = 44;

/// Stream socket type (`VIRTIO_VSOCK_TYPE_STREAM`).
pub const VIRTIO_VSOCK_TYPE_STREAM: u16 = 1;

/// VirtIO-vsock packet opcodes (`enum virtio_vsock_op`).
pub const VIRTIO_VSOCK_OP_INVALID: u16 = 0;
pub const VIRTIO_VSOCK_OP_REQUEST: u16 = 1;
pub const VIRTIO_VSOCK_OP_RESPONSE: u16 = 2;
pub const VIRTIO_VSOCK_OP_RST: u16 = 3;
pub const VIRTIO_VSOCK_OP_SHUTDOWN: u16 = 4;
pub const VIRTIO_VSOCK_OP_RW: u16 = 5;
pub const VIRTIO_VSOCK_OP_CREDIT_UPDATE: u16 = 6;
pub const VIRTIO_VSOCK_OP_CREDIT_REQUEST: u16 = 7;

/// Half-close shutdown flags (`enum virtio_vsock_shutdown`).
pub const VIRTIO_VSOCK_SHUTDOWN_RCV: u32 = 1 << 0;
pub const VIRTIO_VSOCK_SHUTDOWN_SEND: u32 = 1 << 1;

const HOST_BUF_ALLOC: u32 = 262_144;
const CREDIT_UPDATE_THRESHOLD: u32 = HOST_BUF_ALLOC / 4;
const EPHEMERAL_PORT_MIN: u32 = 40_000;
const EPHEMERAL_PORT_MAX: u32 = 65_000;
const MAX_ACTIVE_CONNS: usize = 128;

/// Host-to-guest TCP-over-vsock port forwarding rule (`-p <host_port>:<guest_port>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PortForwardRule {
    pub host_port: u16,
    pub guest_port: u16,
}

/// Exact 44-byte `struct virtio_vsock_hdr` per VirtIO 1.1/1.2 §5.10.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioVsockHdr {
    pub src_cid: u64,
    pub dst_cid: u64,
    pub src_port: u32,
    pub dst_port: u32,
    pub len: u32,
    pub sock_type: u16,
    pub op: u16,
    pub flags: u32,
    pub buf_alloc: u32,
    pub fwd_cnt: u32,
}

impl VirtioVsockHdr {
    /// Decodes a 44-byte little-endian `virtio_vsock_hdr`.
    #[must_use]
    pub fn from_bytes(buf: &[u8]) -> Option<Self> {
        if buf.len() < VSOCK_HDR_SIZE {
            return None;
        }
        Some(Self {
            src_cid: read_u64(buf, 0)?,
            dst_cid: read_u64(buf, 8)?,
            src_port: read_u32(buf, 16)?,
            dst_port: read_u32(buf, 20)?,
            len: read_u32(buf, 24)?,
            sock_type: read_u16(buf, 28)?,
            op: read_u16(buf, 30)?,
            flags: read_u32(buf, 32)?,
            buf_alloc: read_u32(buf, 36)?,
            fwd_cnt: read_u32(buf, 40)?,
        })
    }

    /// Encodes this header into its exact 44-byte little-endian wire layout.
    #[must_use]
    pub fn to_bytes(self) -> [u8; VSOCK_HDR_SIZE] {
        let mut out = [0u8; VSOCK_HDR_SIZE];
        out[0..8].copy_from_slice(&self.src_cid.to_le_bytes());
        out[8..16].copy_from_slice(&self.dst_cid.to_le_bytes());
        out[16..20].copy_from_slice(&self.src_port.to_le_bytes());
        out[20..24].copy_from_slice(&self.dst_port.to_le_bytes());
        out[24..28].copy_from_slice(&self.len.to_le_bytes());
        out[28..30].copy_from_slice(&self.sock_type.to_le_bytes());
        out[30..32].copy_from_slice(&self.op.to_le_bytes());
        out[32..36].copy_from_slice(&self.flags.to_le_bytes());
        out[36..40].copy_from_slice(&self.buf_alloc.to_le_bytes());
        out[40..44].copy_from_slice(&self.fwd_cnt.to_le_bytes());
        out
    }

    /// Builds a host-originated header targeting `guest_cid`.
    #[must_use]
    pub fn host_to_guest(
        guest_cid: u64,
        host_port: u32,
        guest_port: u32,
        op: u16,
        len: u32,
        flags: u32,
        fwd_cnt: u32,
    ) -> Self {
        Self {
            src_cid: VMADDR_CID_HOST,
            dst_cid: guest_cid,
            src_port: host_port,
            dst_port: guest_port,
            len,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op,
            flags,
            buf_alloc: HOST_BUF_ALLOC,
            fwd_cnt,
        }
    }
}

fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let slice = buf.get(off..off + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let slice = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let slice = buf.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Shared telemetry counters for [`VirtioVsock`].
#[derive(Debug, Default, Clone, Serialize)]
pub struct VsockStats {
    pub guest_cid: u64,
    pub port_forwards: Vec<String>,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub max_status_seen: u32,
    pub connections_accepted: u64,
    pub connections_established: u64,
    pub connections_closed: u64,
    pub rst_sent: u64,
    pub rst_received: u64,
    pub rx_packets: u64,
    pub tx_packets: u64,
    pub bytes_host_to_guest: u64,
    pub bytes_guest_to_host: u64,
    pub errors: u64,
}

struct AcceptedConn {
    guest_port: u16,
    stream: TcpStream,
}

struct ListenerHandle {
    local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnState {
    Connecting,
    Established,
}

struct VsockConn {
    host_port: u32,
    guest_port: u32,
    state: ConnState,
    stream: TcpStream,
    host_to_guest: VecDeque<u8>,
    guest_to_host: VecDeque<u8>,
    peer_buf_alloc: u32,
    peer_fwd_cnt: u32,
    tx_cnt: u32,
    local_fwd_cnt: u32,
    last_sent_fwd_cnt: u32,
    credit_requested: bool,
    host_eof: bool,
    host_shutdown_sent: bool,
    guest_shutdown_send: bool,
    guest_shutdown_rcv: bool,
    host_write_shutdown_done: bool,
    reset_needed: bool,
}

impl VsockConn {
    fn new(host_port: u32, guest_port: u32, stream: TcpStream) -> Self {
        Self {
            host_port,
            guest_port,
            state: ConnState::Connecting,
            stream,
            host_to_guest: VecDeque::new(),
            guest_to_host: VecDeque::new(),
            peer_buf_alloc: 0,
            peer_fwd_cnt: 0,
            tx_cnt: 0,
            local_fwd_cnt: 0,
            last_sent_fwd_cnt: 0,
            credit_requested: false,
            host_eof: false,
            host_shutdown_sent: false,
            guest_shutdown_send: false,
            guest_shutdown_rcv: false,
            host_write_shutdown_done: false,
            reset_needed: false,
        }
    }

    fn peer_credit_avail(&self) -> u32 {
        let in_flight = self.tx_cnt.wrapping_sub(self.peer_fwd_cnt);
        self.peer_buf_alloc.saturating_sub(in_flight)
    }

    fn update_peer_credit(&mut self, hdr: &VirtioVsockHdr) {
        self.peer_buf_alloc = hdr.buf_alloc;
        self.peer_fwd_cnt = hdr.fwd_cnt;
        if self.peer_credit_avail() > 0 {
            self.credit_requested = false;
        }
    }
}

/// VirtIO-vsock (`DeviceID = 19`) device with 3 queues (RX=0, TX=1, Event=2)
/// and host TCP port forwarding listeners.
pub struct VirtioVsock {
    transport: MmioTransport,
    guest_cid: u64,
    next_ephemeral_port: u32,
    conns: HashMap<(u32, u32), VsockConn>,
    pending_ctrl: VecDeque<VirtioVsockHdr>,
    accept_rx: mpsc::Receiver<AcceptedConn>,
    listeners: Vec<ListenerHandle>,
    local_stats: VsockStats,
    stats: Arc<Mutex<VsockStats>>,
}

impl VirtioVsock {
    /// Creates a `VirtioVsock` device and binds `127.0.0.1:<host_port>` for each rule.
    pub fn new(
        rules: &[PortForwardRule],
        waker: VcpuWaker,
    ) -> Result<(Self, Arc<Mutex<VsockStats>>), String> {
        let (accept_tx, accept_rx) = mpsc::channel::<AcceptedConn>();
        let mut listeners = Vec::with_capacity(rules.len());
        let mut port_forwards = Vec::with_capacity(rules.len());

        for &rule in rules {
            let listener = TcpListener::bind(("127.0.0.1", rule.host_port)).map_err(|e| {
                format!(
                    "Failed to bind virtio-vsock host port 127.0.0.1:{}: {e}",
                    rule.host_port
                )
            })?;
            let local_addr = listener.local_addr().map_err(|e| {
                format!(
                    "Failed to query local address for 127.0.0.1:{}: {e}",
                    rule.host_port
                )
            })?;
            port_forwards.push(format!(
                "127.0.0.1:{}->guest:{}",
                local_addr.port(),
                rule.guest_port
            ));

            let stop = Arc::new(AtomicBool::new(false));
            let stop_clone = Arc::clone(&stop);
            let tx_clone = accept_tx.clone();
            let waker_clone = waker.clone();
            let guest_port = rule.guest_port;

            let thread = thread::spawn(move || {
                while !stop_clone.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            if stop_clone.load(Ordering::SeqCst) {
                                break;
                            }
                            if let Err(err) = stream.set_nodelay(true) {
                                eprintln!("virtio-vsock set_nodelay failed: {err}");
                            }
                            if let Err(err) = stream.set_nonblocking(true) {
                                eprintln!("virtio-vsock set_nonblocking failed: {err}");
                                continue;
                            }
                            if tx_clone.send(AcceptedConn { guest_port, stream }).is_err() {
                                break;
                            }
                            waker_clone.wake();
                        }
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            if stop_clone.load(Ordering::SeqCst) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            });

            listeners.push(ListenerHandle {
                local_addr,
                stop,
                thread: Some(thread),
            });
        }

        let local_stats = VsockStats {
            guest_cid: DEFAULT_GUEST_CID,
            port_forwards,
            ..VsockStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));

        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_VSOCK, VIRTIO_F_VERSION_1, 3),
            guest_cid: DEFAULT_GUEST_CID,
            next_ephemeral_port: EPHEMERAL_PORT_MIN,
            conns: HashMap::new(),
            pending_ctrl: VecDeque::new(),
            accept_rx,
            listeners,
            local_stats,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    /// Returns the actual bound host socket addresses (useful when binding ephemeral port `0` in tests).
    #[must_use]
    pub fn bound_addrs(&self) -> Vec<SocketAddr> {
        self.listeners.iter().map(|l| l.local_addr).collect()
    }

    fn config_space(&self) -> [u8; 8] {
        self.guest_cid.to_le_bytes()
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

    fn alloc_ephemeral_port(&mut self, guest_port: u32) -> Option<u32> {
        let range = EPHEMERAL_PORT_MAX - EPHEMERAL_PORT_MIN + 1;
        for _ in 0..range {
            let port = self.next_ephemeral_port;
            self.next_ephemeral_port = if port >= EPHEMERAL_PORT_MAX {
                EPHEMERAL_PORT_MIN
            } else {
                port + 1
            };
            if !self.conns.contains_key(&(port, guest_port)) {
                return Some(port);
            }
        }
        None
    }

    fn accept_new_connections(&mut self) {
        if !self.transport.queues[0].ready {
            return;
        }
        while self.conns.len() < MAX_ACTIVE_CONNS {
            let Ok(accepted) = self.accept_rx.try_recv() else {
                break;
            };
            let guest_port = u32::from(accepted.guest_port);
            let Some(host_port) = self.alloc_ephemeral_port(guest_port) else {
                self.local_stats.errors += 1;
                continue;
            };
            self.local_stats.connections_accepted += 1;
            self.conns.insert(
                (host_port, guest_port),
                VsockConn::new(host_port, guest_port, accepted.stream),
            );
            self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
                self.guest_cid,
                host_port,
                guest_port,
                VIRTIO_VSOCK_OP_REQUEST,
                0,
                0,
                0,
            ));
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
        let Some(hdr) = VirtioVsockHdr::from_bytes(&raw) else {
            self.local_stats.errors += 1;
            return;
        };
        let payload_len = (hdr.len as usize).min(raw.len().saturating_sub(VSOCK_HDR_SIZE));
        let payload = &raw[VSOCK_HDR_SIZE..VSOCK_HDR_SIZE + payload_len];
        self.local_stats.tx_packets += 1;

        let key = (hdr.dst_port, hdr.src_port);
        match hdr.op {
            VIRTIO_VSOCK_OP_RESPONSE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if conn.state == ConnState::Connecting {
                        conn.state = ConnState::Established;
                        self.local_stats.connections_established += 1;
                    }
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_RW => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if !payload.is_empty() {
                        conn.guest_to_host.extend(payload);
                    }
                    self.flush_conn_guest_to_host(key);
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_UPDATE => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                }
            }
            VIRTIO_VSOCK_OP_CREDIT_REQUEST => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    let fwd_cnt = conn.local_fwd_cnt;
                    conn.last_sent_fwd_cnt = fwd_cnt;
                    self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
                        self.guest_cid,
                        key.0,
                        key.1,
                        VIRTIO_VSOCK_OP_CREDIT_UPDATE,
                        0,
                        0,
                        fwd_cnt,
                    ));
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_SHUTDOWN => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if (hdr.flags & VIRTIO_VSOCK_SHUTDOWN_SEND) != 0 {
                        conn.guest_shutdown_send = true;
                    }
                    if (hdr.flags & VIRTIO_VSOCK_SHUTDOWN_RCV) != 0 {
                        conn.guest_shutdown_rcv = true;
                    }
                    self.flush_conn_guest_to_host(key);
                }
            }
            VIRTIO_VSOCK_OP_RST => {
                self.local_stats.rst_received += 1;
                if let Some(mut conn) = self.conns.remove(&key) {
                    Self::drain_remaining_to_stream(&mut conn, &mut self.local_stats);
                    if let Err(err) = conn.stream.shutdown(Shutdown::Both) {
                        if err.kind() != ErrorKind::NotConnected {
                            self.local_stats.errors += 1;
                        }
                    }
                    self.local_stats.connections_closed += 1;
                }
            }
            VIRTIO_VSOCK_OP_REQUEST => {
                // Guest-initiated connections to host CID 2 are not exposed; reject immediately.
                self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
            }
            _ => {}
        }
    }

    fn enqueue_rst(&mut self, host_port: u32, guest_port: u32, fwd_cnt: u32) {
        self.local_stats.rst_sent += 1;
        self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
            self.guest_cid,
            host_port,
            guest_port,
            VIRTIO_VSOCK_OP_RST,
            0,
            0,
            fwd_cnt,
        ));
    }

    fn drain_remaining_to_stream(conn: &mut VsockConn, stats: &mut VsockStats) {
        while !conn.guest_to_host.is_empty() {
            let (front, _) = conn.guest_to_host.as_slices();
            if front.is_empty() {
                conn.guest_to_host.make_contiguous();
                continue;
            }
            match conn.stream.write(front) {
                Ok(0) => {
                    conn.reset_needed = true;
                    break;
                }
                Ok(n) => {
                    conn.guest_to_host.drain(..n);
                    conn.local_fwd_cnt = conn.local_fwd_cnt.wrapping_add(n as u32);
                    stats.bytes_guest_to_host += n as u64;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    conn.reset_needed = true;
                    break;
                }
            }
        }
    }

    fn flush_conn_guest_to_host(&mut self, key: (u32, u32)) {
        let Some(conn) = self.conns.get_mut(&key) else {
            return;
        };
        Self::drain_remaining_to_stream(conn, &mut self.local_stats);

        let delta = conn.local_fwd_cnt.wrapping_sub(conn.last_sent_fwd_cnt);
        if delta >= CREDIT_UPDATE_THRESHOLD && !conn.reset_needed && !conn.guest_shutdown_send {
            let fwd_cnt = conn.local_fwd_cnt;
            conn.last_sent_fwd_cnt = fwd_cnt;
            self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
                self.guest_cid,
                conn.host_port,
                conn.guest_port,
                VIRTIO_VSOCK_OP_CREDIT_UPDATE,
                0,
                0,
                fwd_cnt,
            ));
        }

        if conn.guest_shutdown_send
            && conn.guest_to_host.is_empty()
            && !conn.host_write_shutdown_done
        {
            if let Err(err) = conn.stream.shutdown(Shutdown::Write) {
                if err.kind() != ErrorKind::NotConnected {
                    conn.reset_needed = true;
                }
            }
            conn.host_write_shutdown_done = true;
        }
    }

    fn pump_host_sockets(&mut self) {
        let keys: Vec<(u32, u32)> = self.conns.keys().copied().collect();
        let mut to_remove: Vec<(u32, u32, bool, u32)> = Vec::new();
        let mut scratch = [0u8; 16_384];

        for key in keys {
            self.flush_conn_guest_to_host(key);

            let Some(conn) = self.conns.get_mut(&key) else {
                continue;
            };
            if conn.state == ConnState::Established && !conn.host_eof && !conn.reset_needed {
                while conn.host_to_guest.len() < HOST_BUF_ALLOC as usize {
                    let cap =
                        (HOST_BUF_ALLOC as usize - conn.host_to_guest.len()).min(scratch.len());
                    match conn.stream.read(&mut scratch[..cap]) {
                        Ok(0) => {
                            conn.host_eof = true;
                            break;
                        }
                        Ok(n) => {
                            conn.host_to_guest.extend(&scratch[..n]);
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            conn.host_eof = true;
                            break;
                        }
                    }
                }
            }

            if conn.reset_needed {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
                continue;
            }

            if conn.guest_shutdown_send && conn.guest_shutdown_rcv && conn.guest_to_host.is_empty()
            {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
                continue;
            }

            if conn.state == ConnState::Established
                && conn.host_eof
                && conn.host_to_guest.is_empty()
                && !conn.host_shutdown_sent
            {
                let fwd_cnt = conn.local_fwd_cnt;
                conn.last_sent_fwd_cnt = fwd_cnt;
                conn.host_shutdown_sent = true;
                self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
                    self.guest_cid,
                    conn.host_port,
                    conn.guest_port,
                    VIRTIO_VSOCK_OP_SHUTDOWN,
                    0,
                    VIRTIO_VSOCK_SHUTDOWN_SEND,
                    fwd_cnt,
                ));
            }

            if conn.host_shutdown_sent && conn.guest_shutdown_send && conn.guest_to_host.is_empty()
            {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
            }
        }

        for (host_port, guest_port, send_rst, fwd_cnt) in to_remove {
            if let Some(conn) = self.conns.remove(&(host_port, guest_port)) {
                if let Err(err) = conn.stream.shutdown(Shutdown::Both) {
                    if err.kind() != ErrorKind::NotConnected {
                        self.local_stats.errors += 1;
                    }
                }
                self.local_stats.connections_closed += 1;
                if send_rst {
                    self.enqueue_rst(host_port, guest_port, fwd_cnt);
                }
            }
        }
    }

    fn write_rx_chain(
        chain: &[VirtDesc],
        hdr: &VirtioVsockHdr,
        payload: &[u8],
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        let hdr_bytes = hdr.to_bytes();
        let total_len = VSOCK_HDR_SIZE + payload.len();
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
                if written < VSOCK_HDR_SIZE {
                    let take = (VSOCK_HDR_SIZE - written).min(desc_len - desc_off);
                    ram.write_at(
                        desc.addr as usize + desc_off,
                        &hdr_bytes[written..written + take],
                    )?;
                    written += take;
                    desc_off += take;
                } else {
                    let p_off = written - VSOCK_HDR_SIZE;
                    let take = (payload.len() - p_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &payload[p_off..p_off + take])?;
                    written += take;
                    desc_off += take;
                }
            }
        }

        if written != total_len {
            return Err(format!(
                "vsock RX chain too small: wrote {written}/{total_len} bytes"
            ));
        }
        Ok(written as u32)
    }

    fn chain_write_capacity(chain: &[VirtDesc]) -> usize {
        chain
            .iter()
            .filter(|d| (d.flags & VRING_DESC_F_WRITE) != 0)
            .map(|d| d.len as usize)
            .sum()
    }

    fn flush_rx_queue(&mut self, ram: &mut PageBuffer) -> bool {
        if !self.transport.queues[0].ready {
            return false;
        }
        let mut pushed_any = false;

        // 1. Drain control packets first (REQUEST, RST, SHUTDOWN, CREDIT_UPDATE/REQUEST).
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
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
            self.pending_ctrl.pop_front();
            match Self::write_rx_chain(&chain, &ctrl_hdr, &[], ram) {
                Ok(written) => {
                    if self.transport.queues[0]
                        .push_used(ram, head, written)
                        .is_err()
                    {
                        self.local_stats.errors += 1;
                    } else {
                        self.local_stats.rx_packets += 1;
                        pushed_any = true;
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

        // 2. Drain host->guest stream data across Established connections.
        let keys: Vec<(u32, u32)> = self.conns.keys().copied().collect();
        for key in keys {
            loop {
                let (can_send, avail_credit, pending_len, need_credit_req, fwd_cnt) = {
                    let Some(conn) = self.conns.get(&key) else {
                        break;
                    };
                    if conn.state != ConnState::Established || conn.host_to_guest.is_empty() {
                        break;
                    }
                    let avail = conn.peer_credit_avail();
                    (
                        avail > 0,
                        avail as usize,
                        conn.host_to_guest.len(),
                        avail == 0 && !conn.credit_requested,
                        conn.local_fwd_cnt,
                    )
                };

                if !can_send {
                    if need_credit_req {
                        if let Some(conn) = self.conns.get_mut(&key) {
                            conn.credit_requested = true;
                            conn.last_sent_fwd_cnt = fwd_cnt;
                        }
                        self.pending_ctrl.push_back(VirtioVsockHdr::host_to_guest(
                            self.guest_cid,
                            key.0,
                            key.1,
                            VIRTIO_VSOCK_OP_CREDIT_REQUEST,
                            0,
                            0,
                            fwd_cnt,
                        ));
                    }
                    break;
                }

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
                let max_payload = Self::chain_write_capacity(&chain).saturating_sub(VSOCK_HDR_SIZE);
                if max_payload == 0 {
                    self.local_stats.errors += 1;
                    if self.transport.queues[0].push_used(ram, head, 0).is_err() {
                        self.local_stats.errors += 1;
                    }
                    continue;
                }
                let chunk_len = pending_len.min(avail_credit).min(max_payload);
                let mut chunk = vec![0u8; chunk_len];
                let fwd_cnt_now = if let Some(conn) = self.conns.get_mut(&key) {
                    for slot in &mut chunk {
                        if let Some(b) = conn.host_to_guest.pop_front() {
                            *slot = b;
                        }
                    }
                    conn.tx_cnt = conn.tx_cnt.wrapping_add(chunk_len as u32);
                    conn.last_sent_fwd_cnt = conn.local_fwd_cnt;
                    conn.local_fwd_cnt
                } else {
                    0
                };

                let rw_hdr = VirtioVsockHdr::host_to_guest(
                    self.guest_cid,
                    key.0,
                    key.1,
                    VIRTIO_VSOCK_OP_RW,
                    chunk_len as u32,
                    0,
                    fwd_cnt_now,
                );
                match Self::write_rx_chain(&chain, &rw_hdr, &chunk, ram) {
                    Ok(written) => {
                        if self.transport.queues[0]
                            .push_used(ram, head, written)
                            .is_err()
                        {
                            self.local_stats.errors += 1;
                        } else {
                            self.local_stats.rx_packets += 1;
                            self.local_stats.bytes_host_to_guest += chunk_len as u64;
                            pushed_any = true;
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
        }

        // 3. Flush any newly queued CREDIT_REQUEST / SHUTDOWN packets immediately.
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
            let popped = match self.transport.queues[0].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => break,
            };
            let Some((head, chain)) = popped else {
                break;
            };
            self.pending_ctrl.pop_front();
            match Self::write_rx_chain(&chain, &ctrl_hdr, &[], ram) {
                Ok(written) => {
                    if self.transport.queues[0]
                        .push_used(ram, head, written)
                        .is_ok()
                    {
                        self.local_stats.rx_packets += 1;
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

impl Drop for VirtioVsock {
    fn drop(&mut self) {
        for listener in &mut self.listeners {
            listener.stop.store(true, Ordering::SeqCst);
            // Wake blocking `TcpListener::accept()` via loopback connect so thread exits immediately.
            if let Ok(stream) =
                TcpStream::connect_timeout(&listener.local_addr, Duration::from_millis(50))
            {
                drop(stream);
            }
            if let Some(handle) = listener.thread.take() {
                if handle.join().is_err() {
                    eprintln!("virtio-vsock listener thread panicked");
                }
            }
        }
        for (_, conn) in self.conns.drain() {
            if let Err(err) = conn.stream.shutdown(Shutdown::Both) {
                if err.kind() != ErrorKind::NotConnected {
                    eprintln!("virtio-vsock stream shutdown during drop: {err}");
                }
            }
        }
    }
}

impl MmioDevice for VirtioVsock {
    fn name(&self) -> &'static str {
        "virtio-vsock"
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
            let cfg = self.config_space();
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
                self.accept_new_connections();
                self.pump_host_sockets();
                if self.flush_rx_queue(ram) {
                    signal = true;
                }
            }
            Some(1) => {
                if self.process_tx_queue(ram) {
                    signal = true;
                }
                self.accept_new_connections();
                self.pump_host_sockets();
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
        self.accept_new_connections();
        self.pump_host_sockets();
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
    use crate::virtio::queue::VRING_DESC_F_NEXT;

    fn write_mmio_u32(
        dev: &mut VirtioVsock,
        offset: u32,
        val: u32,
        ram: &mut PageBuffer,
    ) -> IrqAction {
        let mut buf = [0u8; 8];
        buf[0..4].copy_from_slice(&val.to_le_bytes());
        dev.mmio_write(offset, 4, &buf, ram)
    }

    fn read_mmio_u32(dev: &mut VirtioVsock, offset: u32, ram: &mut PageBuffer) -> u32 {
        let mut buf = [0u8; 8];
        dev.mmio_read(offset, 4, &mut buf, ram);
        u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
    }

    fn setup_queue(
        dev: &mut VirtioVsock,
        q_idx: u32,
        size: u32,
        desc: u64,
        avail: u64,
        used: u64,
        ram: &mut PageBuffer,
    ) {
        write_mmio_u32(dev, 0x030, q_idx, ram);
        write_mmio_u32(dev, 0x038, size, ram);
        write_mmio_u32(dev, 0x080, desc as u32, ram);
        write_mmio_u32(dev, 0x090, avail as u32, ram);
        write_mmio_u32(dev, 0x0A0, used as u32, ram);
        write_mmio_u32(dev, 0x044, 1, ram);
    }

    #[test]
    fn vsock_hdr_roundtrip_exact_44_bytes() {
        let hdr = VirtioVsockHdr {
            src_cid: VMADDR_CID_HOST,
            dst_cid: DEFAULT_GUEST_CID,
            src_port: 40_001,
            dst_port: 8080,
            len: 123,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RW,
            flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
            buf_alloc: HOST_BUF_ALLOC,
            fwd_cnt: 4096,
        };
        let raw = hdr.to_bytes();
        assert_eq!(raw.len(), 44);
        assert_eq!(u64::from_le_bytes(raw[0..8].try_into().unwrap()), 2);
        assert_eq!(u64::from_le_bytes(raw[8..16].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(raw[16..20].try_into().unwrap()), 40_001);
        assert_eq!(u32::from_le_bytes(raw[20..24].try_into().unwrap()), 8080);
        assert_eq!(u32::from_le_bytes(raw[24..28].try_into().unwrap()), 123);
        assert_eq!(u16::from_le_bytes(raw[28..30].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(raw[30..32].try_into().unwrap()), 5);
        assert_eq!(VirtioVsockHdr::from_bytes(&raw), Some(hdr));
        assert_eq!(VirtioVsockHdr::from_bytes(&raw[..43]), None);
    }

    #[test]
    fn vsock_stream_state_machine_full_roundtrip() {
        let mut ram = PageBuffer::allocate(0x20000).unwrap();
        let waker = VcpuWaker::new();
        let rule = PortForwardRule {
            host_port: 0,
            guest_port: 8080,
        };
        let (mut dev, stats) = VirtioVsock::new(&[rule], waker).unwrap();
        let bound = dev.bound_addrs()[0];

        // Verify config space guest_cid == 3
        let cid_lo = read_mmio_u32(&mut dev, 0x100, &mut ram);
        let cid_hi = read_mmio_u32(&mut dev, 0x104, &mut ram);
        assert_eq!(u64::from(cid_lo) | (u64::from(cid_hi) << 32), 3);

        // Setup RX (queue 0) and TX (queue 1)
        let rx_desc = 0x1000u64;
        let rx_avail = 0x2000u64;
        let rx_used = 0x3000u64;
        let tx_desc = 0x4000u64;
        let tx_avail = 0x5000u64;
        let tx_used = 0x6000u64;
        setup_queue(&mut dev, 0, 16, rx_desc, rx_avail, rx_used, &mut ram);
        setup_queue(&mut dev, 1, 16, tx_desc, tx_avail, tx_used, &mut ram);

        // Post 4 RX buffers (split into 2 descriptors each: 44 B header + 1024 B data)
        for i in 0..4u16 {
            let d_hdr = rx_desc + u64::from(i * 2) * 16;
            let d_dat = rx_desc + u64::from(i * 2 + 1) * 16;
            let buf_hdr = 0x8000u64 + u64::from(i) * 0x1000;
            let buf_dat = buf_hdr + 0x100;
            ram.write_u64_le(d_hdr as usize, buf_hdr).unwrap();
            ram.write_u32_le(d_hdr as usize + 8, 44).unwrap();
            ram.write_u16_le(d_hdr as usize + 12, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT)
                .unwrap();
            ram.write_u16_le(d_hdr as usize + 14, i * 2 + 1).unwrap();

            ram.write_u64_le(d_dat as usize, buf_dat).unwrap();
            ram.write_u32_le(d_dat as usize + 8, 1024).unwrap();
            ram.write_u16_le(d_dat as usize + 12, VRING_DESC_F_WRITE)
                .unwrap();

            ram.write_u16_le(rx_avail as usize + 4 + usize::from(i) * 2, i * 2)
                .unwrap();
        }
        ram.write_u16_le(rx_avail as usize + 2, 4).unwrap();

        // Connect host TCP client & send HTTP GET
        let mut client = TcpStream::connect(bound).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();

        // Wait briefly for listener thread to forward connection, then poll device -> OP_REQUEST
        let mut got_req = false;
        for _ in 0..50 {
            if dev.poll(&mut ram) == IrqAction::Assert {
                got_req = true;
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(got_req, "expected OP_REQUEST on RX ring");
        assert_eq!(ram.read_u16_le(rx_used as usize + 2).unwrap(), 1);
        let req_hdr = VirtioVsockHdr::from_bytes(ram.read_slice(0x8000, 44).unwrap()).unwrap();
        assert_eq!(req_hdr.op, VIRTIO_VSOCK_OP_REQUEST);
        assert_eq!(req_hdr.src_cid, VMADDR_CID_HOST);
        assert_eq!(req_hdr.dst_cid, DEFAULT_GUEST_CID);
        assert_eq!(req_hdr.dst_port, 8080);
        let host_ephem = req_hdr.src_port;
        assert!(host_ephem >= EPHEMERAL_PORT_MIN);

        // Guest sends OP_RESPONSE on TX queue 1
        let resp_hdr = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 8080,
            dst_port: host_ephem,
            len: 0,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RESPONSE,
            flags: 0,
            buf_alloc: 65_536,
            fwd_cnt: 0,
        };
        let tx_buf0 = 0x10000u64;
        ram.write_at(tx_buf0 as usize, &resp_hdr.to_bytes())
            .unwrap();
        ram.write_u64_le(tx_desc as usize, tx_buf0).unwrap();
        ram.write_u32_le(tx_desc as usize + 8, 44).unwrap();
        ram.write_u16_le(tx_desc as usize + 12, 0).unwrap();
        ram.write_u16_le(tx_avail as usize + 4, 0).unwrap();
        ram.write_u16_le(tx_avail as usize + 2, 1).unwrap();
        assert_eq!(
            write_mmio_u32(&mut dev, 0x050, 1, &mut ram),
            IrqAction::Assert
        );

        // Host should immediately deliver OP_RW with "GET / HTTP/1.0\r\n\r\n" in RX slot 1
        assert_eq!(ram.read_u16_le(rx_used as usize + 2).unwrap(), 2);
        let rw_hdr = VirtioVsockHdr::from_bytes(ram.read_slice(0x9000, 44).unwrap()).unwrap();
        assert_eq!(rw_hdr.op, VIRTIO_VSOCK_OP_RW);
        assert_eq!(rw_hdr.len, 18);
        assert_eq!(
            ram.read_slice(0x9100, 18).unwrap(),
            b"GET / HTTP/1.0\r\n\r\n"
        );

        // Guest replies with OP_RW ("HTTP/1.0 200 OK\r\n\r\nHI") + OP_SHUTDOWN(SEND)
        let reply = b"HTTP/1.0 200 OK\r\n\r\nHI";
        let tx_rw = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 8080,
            dst_port: host_ephem,
            len: reply.len() as u32,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RW,
            flags: 0,
            buf_alloc: 65_536,
            fwd_cnt: 18,
        };
        let tx_buf1 = 0x11000u64;
        ram.write_at(tx_buf1 as usize, &tx_rw.to_bytes()).unwrap();
        ram.write_at(tx_buf1 as usize + 44, reply).unwrap();
        ram.write_u64_le(tx_desc as usize + 16, tx_buf1).unwrap();
        ram.write_u32_le(tx_desc as usize + 24, (44 + reply.len()) as u32)
            .unwrap();
        ram.write_u16_le(tx_desc as usize + 28, 0).unwrap();

        let tx_sd = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 8080,
            dst_port: host_ephem,
            len: 0,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_SHUTDOWN,
            flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
            buf_alloc: 65_536,
            fwd_cnt: 18,
        };
        let tx_buf2 = 0x12000u64;
        ram.write_at(tx_buf2 as usize, &tx_sd.to_bytes()).unwrap();
        ram.write_u64_le(tx_desc as usize + 32, tx_buf2).unwrap();
        ram.write_u32_le(tx_desc as usize + 40, 44).unwrap();
        ram.write_u16_le(tx_desc as usize + 44, 0).unwrap();

        ram.write_u16_le(tx_avail as usize + 6, 1).unwrap();
        ram.write_u16_le(tx_avail as usize + 8, 2).unwrap();
        ram.write_u16_le(tx_avail as usize + 2, 3).unwrap();
        assert_eq!(
            write_mmio_u32(&mut dev, 0x050, 1, &mut ram),
            IrqAction::Assert
        );

        // Windows client reads exact HTTP response + EOF!
        let mut resp_bytes = Vec::new();
        client.read_to_end(&mut resp_bytes).unwrap();
        assert_eq!(resp_bytes, reply);

        let st = stats.lock().unwrap();
        assert_eq!(st.connections_accepted, 1);
        assert_eq!(st.connections_established, 1);
        assert_eq!(st.bytes_host_to_guest, 18);
        assert_eq!(st.bytes_guest_to_host, reply.len() as u64);
        assert_eq!(st.errors, 0);
    }
}
