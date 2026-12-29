//! VirtIO-vsock (`DeviceID = 19`) over VirtIO-MMIO v2 (`VR03`, `0xD000_3000`, IRQ 9).
//!
//! Bridges host loopback `TcpListener` ports (`-p <host_port>:<guest_port>`) into guest
//! `AF_VSOCK` stream listeners (`whpx.fwd=<guest_port>`) using the exact 44-byte
//! `virtio_vsock_hdr` wire protocol with full credit-based flow control.

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_VSOCK;
use crate::vmm::openvmm_rpc::{set_tcp_buffer_sizes, wait_tcp_readable};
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
const HOST_BUF_ALLOC_FAST: u32 = 1_048_576;
const VSOCK_QUEUE_MAX_STD: u16 = 256;
const VSOCK_QUEUE_MAX_FAST: u16 = 1024;
const VSOCK_SOCK_BUF_BYTES: usize = 1_048_576;
const EPHEMERAL_PORT_MIN: u32 = 40_000;
const EPHEMERAL_PORT_MAX: u32 = 65_000;
const MAX_ACTIVE_CONNS: usize = 128;

struct AsyncRxBuf {
    buf: VecDeque<u8>,
    eof: bool,
}

struct AsyncTcpRx {
    shared: Arc<(Mutex<AsyncRxBuf>, Condvar)>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl AsyncTcpRx {
    fn spawn(stream: TcpStream, cap: usize, waker: VcpuWaker) -> Self {
        let shared = Arc::new((
            Mutex::new(AsyncRxBuf {
                buf: VecDeque::new(),
                eof: false,
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let shared_c = Arc::clone(&shared);
        let stop_c = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            let mut scratch = vec![0u8; 65_536];
            let (lock, cvar) = &*shared_c;
            while !stop_c.load(Ordering::Relaxed) {
                let need_wait = match lock.lock() {
                    Ok(st) => {
                        if st.buf.len() >= cap {
                            let waited = cvar.wait_timeout(st, Duration::from_millis(50));
                            match waited {
                                Ok((g, _)) => g.buf.len() >= cap,
                                Err(_) => break,
                            }
                        } else {
                            false
                        }
                    }
                    Err(_) => break,
                };
                if need_wait {
                    continue;
                }
                match wait_tcp_readable(&stream, Duration::from_millis(50)) {
                    Ok(false) => continue,
                    Ok(true) => {}
                    Err(_) => {
                        if let Ok(mut st) = lock.lock() {
                            st.eof = true;
                        }
                        waker.wake();
                        break;
                    }
                }
                if stop_c.load(Ordering::Relaxed) {
                    break;
                }
                let mut pushed = false;
                let mut hit_eof = false;
                let mut avail = match lock.lock() {
                    Ok(st) => cap.saturating_sub(st.buf.len()),
                    Err(_) => break,
                };
                while avail > 0 && !stop_c.load(Ordering::Relaxed) {
                    let take = avail.min(scratch.len());
                    match (&stream).read(&mut scratch[..take]) {
                        Ok(0) => {
                            hit_eof = true;
                            break;
                        }
                        Ok(n) => {
                            if let Ok(mut st) = lock.lock() {
                                st.buf.extend(&scratch[..n]);
                                avail = cap.saturating_sub(st.buf.len());
                            } else {
                                hit_eof = true;
                                break;
                            }
                            pushed = true;
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(_) => {
                            hit_eof = true;
                            break;
                        }
                    }
                }
                if hit_eof {
                    if let Ok(mut st) = lock.lock() {
                        st.eof = true;
                    }
                    waker.wake();
                    break;
                }
                if pushed {
                    waker.wake();
                }
            }
        });

        Self {
            shared,
            stop,
            handle: Some(handle),
        }
    }

    fn drain_into(&self, dst: &mut VecDeque<u8>, dst_cap: usize) -> (usize, bool) {
        let (lock, cvar) = &*self.shared;
        let Ok(mut st) = lock.lock() else {
            return (0, true);
        };
        let room = dst_cap.saturating_sub(dst.len());
        let mut moved = 0usize;
        if room > 0 && !st.buf.is_empty() {
            let take = room.min(st.buf.len());
            let (front, back) = st.buf.as_slices();
            let take_front = take.min(front.len());
            dst.extend(&front[..take_front]);
            let take_back = take - take_front;
            if take_back > 0 {
                dst.extend(&back[..take_back]);
            }
            st.buf.drain(..take);
            moved = take;
            cvar.notify_one();
        }
        let eof = st.eof && st.buf.is_empty();
        (moved, eof)
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let (_, cvar) = &*self.shared;
        cvar.notify_all();
        if let Some(h) = self.handle.take() {
            if h.join().is_err() {
                eprintln!("virtio-vsock async RX reader thread panicked");
            }
        }
    }
}

impl Drop for AsyncTcpRx {
    fn drop(&mut self) {
        self.stop();
    }
}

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

    /// Builds a host-originated header targeting `guest_cid` with an explicit `buf_alloc`.
    #[must_use]
    pub fn host_to_guest_with_alloc(
        guest_cid: u64,
        host_port: u32,
        guest_port: u32,
        op: u16,
        len: u32,
        flags: u32,
        fwd_cnt: u32,
        buf_alloc: u32,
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
            buf_alloc,
            fwd_cnt,
        }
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
        Self::host_to_guest_with_alloc(
            guest_cid,
            host_port,
            guest_port,
            op,
            len,
            flags,
            fwd_cnt,
            HOST_BUF_ALLOC,
        )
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
    rx_reader: Option<AsyncTcpRx>,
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
            rx_reader: None,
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

    fn shutdown_and_join(&mut self) -> bool {
        let mut had_err = false;
        if let Err(err) = self.stream.shutdown(Shutdown::Both) {
            if err.kind() != ErrorKind::NotConnected {
                had_err = true;
            }
        }
        if let Some(mut reader) = self.rx_reader.take() {
            reader.stop();
        }
        had_err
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
    waker: VcpuWaker,
    local_stats: VsockStats,
    stats: Arc<Mutex<VsockStats>>,
    fast_path: bool,
    host_buf_alloc: u32,
    credit_threshold: u32,
    rx_scratch: Vec<u8>,
    tx_scratch: Vec<u8>,
    chain_scratch: Vec<VirtDesc>,
    keys_scratch: Vec<(u32, u32)>,
    ops_since_sync: u32,
    last_stats_sync: std::time::Instant,
}

impl VirtioVsock {
    /// Creates a `VirtioVsock` device and binds `127.0.0.1:<host_port>` for each rule.
    pub fn new(
        rules: &[PortForwardRule],
        waker: VcpuWaker,
    ) -> Result<(Self, Arc<Mutex<VsockStats>>), String> {
        Self::new_with_tuning(rules, waker, false)
    }

    /// Creates a `VirtioVsock` device with optional high-throughput buffering and throttled stats.
    pub fn new_with_tuning(
        rules: &[PortForwardRule],
        waker: VcpuWaker,
        fast_path: bool,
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
                            if fast_path {
                                set_tcp_buffer_sizes(&stream, VSOCK_SOCK_BUF_BYTES);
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
                            thread::sleep(Duration::from_millis(if fast_path { 1 } else { 5 }));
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

        let host_buf_alloc = if fast_path {
            HOST_BUF_ALLOC_FAST
        } else {
            HOST_BUF_ALLOC
        };
        let queue_max = if fast_path {
            VSOCK_QUEUE_MAX_FAST
        } else {
            VSOCK_QUEUE_MAX_STD
        };
        let scratch_len = if fast_path { 65_536 } else { 16_384 };
        let dev = Self {
            transport: MmioTransport::with_queue_max(
                VIRTIO_DEVICE_ID_VSOCK,
                VIRTIO_F_VERSION_1,
                3,
                queue_max,
            ),
            guest_cid: DEFAULT_GUEST_CID,
            next_ephemeral_port: EPHEMERAL_PORT_MIN,
            conns: HashMap::new(),
            pending_ctrl: VecDeque::new(),
            accept_rx,
            listeners,
            waker,
            local_stats,
            stats: Arc::clone(&stats),
            fast_path,
            host_buf_alloc,
            credit_threshold: host_buf_alloc / 4,
            rx_scratch: vec![0u8; scratch_len],
            tx_scratch: Vec::with_capacity(scratch_len),
            chain_scratch: Vec::with_capacity(8),
            keys_scratch: Vec::with_capacity(16),
            ops_since_sync: 0,
            last_stats_sync: std::time::Instant::now(),
        };
        Ok((dev, stats))
    }

    fn make_hdr(
        &self,
        host_port: u32,
        guest_port: u32,
        op: u16,
        len: u32,
        flags: u32,
        fwd_cnt: u32,
    ) -> VirtioVsockHdr {
        VirtioVsockHdr::host_to_guest_with_alloc(
            self.guest_cid,
            host_port,
            guest_port,
            op,
            len,
            flags,
            fwd_cnt,
            self.host_buf_alloc,
        )
    }

    /// Returns the actual bound host socket addresses (useful when binding ephemeral port `0` in tests).
    #[must_use]
    pub fn bound_addrs(&self) -> Vec<SocketAddr> {
        self.listeners.iter().map(|l| l.local_addr).collect()
    }

    fn config_space(&self) -> [u8; 8] {
        self.guest_cid.to_le_bytes()
    }

    fn sync_stats(&mut self, force: bool) {
        if self.fast_path && !force {
            self.ops_since_sync += 1;
            if self.ops_since_sync < 256
                && self.last_stats_sync.elapsed() < Duration::from_millis(50)
            {
                return;
            }
        }
        self.ops_since_sync = 0;
        self.last_stats_sync = std::time::Instant::now();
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
            self.pending_ctrl.push_back(self.make_hdr(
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
        let mut chain = std::mem::take(&mut self.chain_scratch);
        loop {
            let popped = match self.transport.queues[1].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some(head) = popped else {
                break;
            };
            self.handle_tx_chain(&chain, ram);
            if self.transport.queues[1].push_used(ram, head, 0).is_err() {
                self.local_stats.errors += 1;
            }
            processed_any = true;
        }
        self.chain_scratch = chain;
        processed_any
    }

    fn handle_tx_chain(&mut self, chain: &[VirtDesc], ram: &PageBuffer) {
        self.tx_scratch.clear();
        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 && desc.len > 0 {
                let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) else {
                    self.local_stats.errors += 1;
                    return;
                };
                self.tx_scratch.extend_from_slice(slice);
            }
        }
        let Some(hdr) = VirtioVsockHdr::from_bytes(&self.tx_scratch) else {
            self.local_stats.errors += 1;
            return;
        };
        let payload_len =
            (hdr.len as usize).min(self.tx_scratch.len().saturating_sub(VSOCK_HDR_SIZE));
        let payload_end = VSOCK_HDR_SIZE + payload_len;
        self.local_stats.tx_packets += 1;

        let key = (hdr.dst_port, hdr.src_port);
        match hdr.op {
            VIRTIO_VSOCK_OP_RESPONSE => {
                let waker = self.waker.clone();
                let fast = self.fast_path;
                let cap = self.host_buf_alloc as usize;
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if conn.state == ConnState::Connecting {
                        conn.state = ConnState::Established;
                        self.local_stats.connections_established += 1;
                        if fast && conn.rx_reader.is_none() {
                            if let Ok(cloned) = conn.stream.try_clone() {
                                conn.rx_reader = Some(AsyncTcpRx::spawn(cloned, cap, waker));
                            }
                        }
                    }
                } else {
                    self.enqueue_rst(hdr.dst_port, hdr.src_port, 0);
                }
            }
            VIRTIO_VSOCK_OP_RW => {
                if let Some(conn) = self.conns.get_mut(&key) {
                    conn.update_peer_credit(&hdr);
                    if payload_len > 0 {
                        let mut rem = &self.tx_scratch[VSOCK_HDR_SIZE..payload_end];
                        if conn.guest_to_host.is_empty() {
                            while !rem.is_empty() {
                                match conn.stream.write(rem) {
                                    Ok(0) => {
                                        conn.reset_needed = true;
                                        break;
                                    }
                                    Ok(n) => {
                                        rem = &rem[n..];
                                        conn.local_fwd_cnt =
                                            conn.local_fwd_cnt.wrapping_add(n as u32);
                                        self.local_stats.bytes_guest_to_host += n as u64;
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
                        if !rem.is_empty() && !conn.reset_needed {
                            conn.guest_to_host.extend(rem);
                        }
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
                    let hdr_out =
                        self.make_hdr(key.0, key.1, VIRTIO_VSOCK_OP_CREDIT_UPDATE, 0, 0, fwd_cnt);
                    self.pending_ctrl.push_back(hdr_out);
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
                    if conn.shutdown_and_join() {
                        self.local_stats.errors += 1;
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
        let hdr = self.make_hdr(host_port, guest_port, VIRTIO_VSOCK_OP_RST, 0, 0, fwd_cnt);
        self.pending_ctrl.push_back(hdr);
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
        let credit_threshold = self.credit_threshold;
        if delta >= credit_threshold && !conn.reset_needed && !conn.guest_shutdown_send {
            let fwd_cnt = conn.local_fwd_cnt;
            conn.last_sent_fwd_cnt = fwd_cnt;
            let buf_alloc = self.host_buf_alloc;
            self.pending_ctrl
                .push_back(VirtioVsockHdr::host_to_guest_with_alloc(
                    self.guest_cid,
                    conn.host_port,
                    conn.guest_port,
                    VIRTIO_VSOCK_OP_CREDIT_UPDATE,
                    0,
                    0,
                    fwd_cnt,
                    buf_alloc,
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
        let mut keys = std::mem::take(&mut self.keys_scratch);
        keys.clear();
        keys.extend(self.conns.keys().copied());
        let mut to_remove: Vec<(u32, u32, bool, u32)> = Vec::new();
        let mut scratch = std::mem::take(&mut self.rx_scratch);
        let host_buf_cap = self.host_buf_alloc as usize;

        for &key in &keys {
            self.flush_conn_guest_to_host(key);

            let mut emit_shutdown: Option<(u32, u32, u32)> = None;
            let Some(conn) = self.conns.get_mut(&key) else {
                continue;
            };
            if conn.state == ConnState::Established && !conn.host_eof && !conn.reset_needed {
                if let Some(reader) = &conn.rx_reader {
                    let (_moved, eof) = reader.drain_into(&mut conn.host_to_guest, host_buf_cap);
                    if eof {
                        conn.host_eof = true;
                    }
                } else {
                    while conn.host_to_guest.len() < host_buf_cap {
                        let cap = (host_buf_cap - conn.host_to_guest.len()).min(scratch.len());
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
                emit_shutdown = Some((conn.host_port, conn.guest_port, fwd_cnt));
            }

            if conn.host_shutdown_sent && conn.guest_shutdown_send && conn.guest_to_host.is_empty()
            {
                to_remove.push((key.0, key.1, true, conn.local_fwd_cnt));
            }

            if let Some((hp, gp, fwd_cnt)) = emit_shutdown {
                let sd_hdr = self.make_hdr(
                    hp,
                    gp,
                    VIRTIO_VSOCK_OP_SHUTDOWN,
                    0,
                    VIRTIO_VSOCK_SHUTDOWN_SEND,
                    fwd_cnt,
                );
                self.pending_ctrl.push_back(sd_hdr);
            }
        }
        self.rx_scratch = scratch;
        self.keys_scratch = keys;

        for (host_port, guest_port, send_rst, fwd_cnt) in to_remove {
            if let Some(mut conn) = self.conns.remove(&(host_port, guest_port)) {
                if conn.shutdown_and_join() {
                    self.local_stats.errors += 1;
                }
                self.local_stats.connections_closed += 1;
                if send_rst {
                    self.enqueue_rst(host_port, guest_port, fwd_cnt);
                }
            }
        }
    }

    fn write_rx_chain_slices(
        chain: &[VirtDesc],
        hdr: &VirtioVsockHdr,
        front: &[u8],
        back: &[u8],
        chunk_len: usize,
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        let hdr_bytes = hdr.to_bytes();
        let front_take = front.len().min(chunk_len);
        let back_take = chunk_len - front_take;
        let front_end = VSOCK_HDR_SIZE + front_take;
        let total_len = front_end + back_take;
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
                } else if written < front_end {
                    let p_off = written - VSOCK_HDR_SIZE;
                    let take = (front_take - p_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &front[p_off..p_off + take])?;
                    written += take;
                    desc_off += take;
                } else {
                    let p_off = written - front_end;
                    let take = (back_take - p_off).min(desc_len - desc_off);
                    ram.write_at(desc.addr as usize + desc_off, &back[p_off..p_off + take])?;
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

    fn write_rx_chain(
        chain: &[VirtDesc],
        hdr: &VirtioVsockHdr,
        payload: &[u8],
        ram: &mut PageBuffer,
    ) -> Result<u32, String> {
        Self::write_rx_chain_slices(chain, hdr, payload, &[], payload.len(), ram)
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
        let mut chain = std::mem::take(&mut self.chain_scratch);

        // 1. Drain control packets first (REQUEST, RST, SHUTDOWN, CREDIT_UPDATE/REQUEST).
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
            let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some(head) = popped else {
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
        let mut keys = std::mem::take(&mut self.keys_scratch);
        keys.clear();
        keys.extend(self.conns.keys().copied());
        for &key in &keys {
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
                        let cr_hdr = self.make_hdr(
                            key.0,
                            key.1,
                            VIRTIO_VSOCK_OP_CREDIT_REQUEST,
                            0,
                            0,
                            fwd_cnt,
                        );
                        self.pending_ctrl.push_back(cr_hdr);
                    }
                    break;
                }

                let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                    Ok(v) => v,
                    Err(_) => {
                        self.local_stats.errors += 1;
                        break;
                    }
                };
                let Some(head) = popped else {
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
                let buf_alloc = self.host_buf_alloc;
                let write_res = if let Some(conn) = self.conns.get_mut(&key) {
                    let rw_hdr = VirtioVsockHdr::host_to_guest_with_alloc(
                        self.guest_cid,
                        key.0,
                        key.1,
                        VIRTIO_VSOCK_OP_RW,
                        chunk_len as u32,
                        0,
                        conn.local_fwd_cnt,
                        buf_alloc,
                    );
                    let res = {
                        let (front, back) = conn.host_to_guest.as_slices();
                        Self::write_rx_chain_slices(&chain, &rw_hdr, front, back, chunk_len, ram)
                    };
                    conn.host_to_guest.drain(..chunk_len);
                    conn.tx_cnt = conn.tx_cnt.wrapping_add(chunk_len as u32);
                    conn.last_sent_fwd_cnt = conn.local_fwd_cnt;
                    res
                } else {
                    Err("vsock connection vanished".to_owned())
                };

                match write_res {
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
        self.keys_scratch = keys;

        // 3. Flush any newly queued CREDIT_REQUEST / SHUTDOWN packets immediately.
        while let Some(ctrl_hdr) = self.pending_ctrl.front().copied() {
            let popped = match self.transport.queues[0].pop_avail_into(ram, &mut chain) {
                Ok(v) => v,
                Err(_) => break,
            };
            let Some(head) = popped else {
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
        self.chain_scratch = chain;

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
        for (_, mut conn) in self.conns.drain() {
            if conn.shutdown_and_join() {
                eprintln!("virtio-vsock stream shutdown error during drop");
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
        self.sync_stats(false);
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
            self.sync_stats(true);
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
        self.sync_stats(notify_q.is_none());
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
        self.sync_stats(false);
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

    #[test]
    fn vsock_fast_path_advertises_1mib_alloc_and_streams_256kib() {
        let mut ram = PageBuffer::allocate(0x40000).unwrap();
        let waker = VcpuWaker::new();
        let rule = PortForwardRule {
            host_port: 0,
            guest_port: 9090,
        };
        let (mut dev, stats) = VirtioVsock::new_with_tuning(&[rule], waker, true).unwrap();
        let bound = dev.bound_addrs()[0];

        // Queue max should be 1024 in fast_path mode
        write_mmio_u32(&mut dev, 0x030, 0, &mut ram);
        assert_eq!(read_mmio_u32(&mut dev, 0x034, &mut ram), 1024);

        let rx_desc = 0x1000u64;
        let rx_avail = 0x5000u64;
        let rx_used = 0x6000u64;
        let tx_desc = 0x8000u64;
        let tx_avail = 0xC000u64;
        let tx_used = 0xD000u64;
        setup_queue(&mut dev, 0, 16, rx_desc, rx_avail, rx_used, &mut ram);
        setup_queue(&mut dev, 1, 16, tx_desc, tx_avail, tx_used, &mut ram);

        // Post 8 RX slots of 44 + 65536? Wait: keep RAM compact: 16 slots of 44 + 16384 would be >256KiB.
        // We can reuse 8 slots of 44 + 4096 in a ring loop.
        let slot_buf_base = 0x10000u64;
        let slot_stride = 0x1100u64; // 4352 B per slot (8 slots = 34.8 KiB)
        let mut rx_avail_idx = 0u16;
        let post_rx_slot = |ram: &mut PageBuffer, slot: u16, avail_idx: &mut u16| {
            let d_hdr = rx_desc + u64::from(slot * 2) * 16;
            let d_dat = rx_desc + u64::from(slot * 2 + 1) * 16;
            let buf_hdr = slot_buf_base + u64::from(slot) * slot_stride;
            let buf_dat = buf_hdr + 64;
            ram.write_u64_le(d_hdr as usize, buf_hdr).unwrap();
            ram.write_u32_le(d_hdr as usize + 8, 44).unwrap();
            ram.write_u16_le(d_hdr as usize + 12, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT)
                .unwrap();
            ram.write_u16_le(d_hdr as usize + 14, slot * 2 + 1).unwrap();

            ram.write_u64_le(d_dat as usize, buf_dat).unwrap();
            ram.write_u32_le(d_dat as usize + 8, 4096).unwrap();
            ram.write_u16_le(d_dat as usize + 12, VRING_DESC_F_WRITE)
                .unwrap();

            let ring_pos = usize::from(*avail_idx % 16);
            ram.write_u16_le(rx_avail as usize + 4 + ring_pos * 2, slot * 2)
                .unwrap();
            *avail_idx = avail_idx.wrapping_add(1);
            ram.write_u16_le(rx_avail as usize + 2, *avail_idx).unwrap();
        };
        for slot in 0..8u16 {
            post_rx_slot(&mut ram, slot, &mut rx_avail_idx);
        }

        let payload: Vec<u8> = (0..262_144).map(|i| (i % 251) as u8).collect();
        let payload_tx = payload.clone();
        let client_thread = thread::spawn(move || {
            let mut client = TcpStream::connect(bound).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            client.write_all(&payload_tx).unwrap();
            client.shutdown(Shutdown::Write).unwrap();
            let mut received = Vec::new();
            client.read_to_end(&mut received).unwrap();
            received
        });

        // Wait for OP_REQUEST
        let mut got_req = false;
        for _ in 0..100 {
            if dev.poll(&mut ram) == IrqAction::Assert {
                got_req = true;
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
        assert!(got_req, "expected OP_REQUEST");
        let cur_used = ram.read_u16_le(rx_used as usize + 2).unwrap();
        assert_eq!(cur_used, 1);
        let req_hdr =
            VirtioVsockHdr::from_bytes(ram.read_slice(slot_buf_base as usize, 44).unwrap())
                .unwrap();
        assert_eq!(req_hdr.op, VIRTIO_VSOCK_OP_REQUEST);
        assert_eq!(req_hdr.buf_alloc, HOST_BUF_ALLOC_FAST);
        let host_ephem = req_hdr.src_port;
        let mut rx_used_idx = cur_used;
        post_rx_slot(&mut ram, 0, &mut rx_avail_idx);

        // Send OP_RESPONSE with 1 MiB guest credit window
        let resp_hdr = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 9090,
            dst_port: host_ephem,
            len: 0,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_RESPONSE,
            flags: 0,
            buf_alloc: HOST_BUF_ALLOC_FAST,
            fwd_cnt: 0,
        };
        let tx_buf0 = 0x20000u64;
        ram.write_at(tx_buf0 as usize, &resp_hdr.to_bytes())
            .unwrap();
        ram.write_u64_le(tx_desc as usize, tx_buf0).unwrap();
        ram.write_u32_le(tx_desc as usize + 8, 44).unwrap();
        ram.write_u16_le(tx_desc as usize + 12, 0).unwrap();
        ram.write_u16_le(tx_avail as usize + 4, 0).unwrap();
        ram.write_u16_le(tx_avail as usize + 2, 1).unwrap();
        let _irq = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);

        let mut got_from_host = Vec::with_capacity(262_144);
        let mut saw_rw_1mib = false;
        let mut tx_avail_idx = 1u16;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while got_from_host.len() < 262_144 && std::time::Instant::now() < deadline {
            let _ = dev.poll(&mut ram);
            let now_used = ram.read_u16_le(rx_used as usize + 2).unwrap();
            while rx_used_idx != now_used {
                let ring_pos = usize::from(rx_used_idx % 16);
                let head = ram
                    .read_u32_le(rx_used as usize + 4 + ring_pos * 8)
                    .unwrap() as u16;
                let slot = head / 2;
                let buf_hdr = slot_buf_base + u64::from(slot) * slot_stride;
                let buf_dat = buf_hdr + 64;
                let hdr = VirtioVsockHdr::from_bytes(ram.read_slice(buf_hdr as usize, 44).unwrap())
                    .unwrap();
                if hdr.op == VIRTIO_VSOCK_OP_RW {
                    if hdr.buf_alloc == HOST_BUF_ALLOC_FAST {
                        saw_rw_1mib = true;
                    }
                    let chunk = ram.read_slice(buf_dat as usize, hdr.len as usize).unwrap();
                    got_from_host.extend_from_slice(chunk);
                }
                rx_used_idx = rx_used_idx.wrapping_add(1);
                post_rx_slot(&mut ram, slot, &mut rx_avail_idx);
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(got_from_host, payload);
        assert!(saw_rw_1mib, "expected OP_RW to advertise 1 MiB buf_alloc");

        // Echo 256 KiB back to host via TX queue in 16 KiB chunks (fast direct-write path)
        let tx_chunk_buf = 0x22000u64;
        for chunk in payload.chunks(16_384) {
            let tx_rw = VirtioVsockHdr {
                src_cid: DEFAULT_GUEST_CID,
                dst_cid: VMADDR_CID_HOST,
                src_port: 9090,
                dst_port: host_ephem,
                len: chunk.len() as u32,
                sock_type: VIRTIO_VSOCK_TYPE_STREAM,
                op: VIRTIO_VSOCK_OP_RW,
                flags: 0,
                buf_alloc: HOST_BUF_ALLOC_FAST,
                fwd_cnt: got_from_host.len() as u32,
            };
            ram.write_at(tx_chunk_buf as usize, &tx_rw.to_bytes())
                .unwrap();
            ram.write_at(tx_chunk_buf as usize + 44, chunk).unwrap();
            let desc_idx = tx_avail_idx % 16;
            ram.write_u64_le(tx_desc as usize + usize::from(desc_idx) * 16, tx_chunk_buf)
                .unwrap();
            ram.write_u32_le(
                tx_desc as usize + usize::from(desc_idx) * 16 + 8,
                (44 + chunk.len()) as u32,
            )
            .unwrap();
            ram.write_u16_le(tx_desc as usize + usize::from(desc_idx) * 16 + 12, 0)
                .unwrap();
            ram.write_u16_le(tx_avail as usize + 4 + usize::from(desc_idx) * 2, desc_idx)
                .unwrap();
            tx_avail_idx = tx_avail_idx.wrapping_add(1);
            ram.write_u16_le(tx_avail as usize + 2, tx_avail_idx)
                .unwrap();
            let _ = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);
        }

        // Guest sends SHUTDOWN(SEND)
        let tx_sd = VirtioVsockHdr {
            src_cid: DEFAULT_GUEST_CID,
            dst_cid: VMADDR_CID_HOST,
            src_port: 9090,
            dst_port: host_ephem,
            len: 0,
            sock_type: VIRTIO_VSOCK_TYPE_STREAM,
            op: VIRTIO_VSOCK_OP_SHUTDOWN,
            flags: VIRTIO_VSOCK_SHUTDOWN_SEND,
            buf_alloc: HOST_BUF_ALLOC_FAST,
            fwd_cnt: got_from_host.len() as u32,
        };
        let desc_idx = tx_avail_idx % 16;
        ram.write_at(tx_chunk_buf as usize, &tx_sd.to_bytes())
            .unwrap();
        ram.write_u64_le(tx_desc as usize + usize::from(desc_idx) * 16, tx_chunk_buf)
            .unwrap();
        ram.write_u32_le(tx_desc as usize + usize::from(desc_idx) * 16 + 8, 44)
            .unwrap();
        ram.write_u16_le(tx_desc as usize + usize::from(desc_idx) * 16 + 12, 0)
            .unwrap();
        ram.write_u16_le(tx_avail as usize + 4 + usize::from(desc_idx) * 2, desc_idx)
            .unwrap();
        tx_avail_idx = tx_avail_idx.wrapping_add(1);
        ram.write_u16_le(tx_avail as usize + 2, tx_avail_idx)
            .unwrap();
        let _ = write_mmio_u32(&mut dev, 0x050, 1, &mut ram);

        let echoed = client_thread.join().unwrap();
        assert_eq!(echoed, payload);

        dev.sync_stats(true);
        let st = stats.lock().unwrap();
        assert_eq!(st.bytes_host_to_guest, 262_144);
        assert_eq!(st.bytes_guest_to_host, 262_144);
        assert_eq!(st.errors, 0);
    }
}
