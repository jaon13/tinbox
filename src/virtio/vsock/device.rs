//! VirtIO-vsock MMIO device lifecycle and host TCP port forwarding listeners.

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1,
};
use crate::virtio::VIRTIO_DEVICE_ID_VSOCK;
use crate::vmm::openvmm_rpc::set_tcp_buffer_sizes;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

use super::conn::{AcceptedConn, ListenerHandle, VsockConn};
use super::protocol::VirtioVsockHdr;
use super::{
    PortForwardRule, VsockStats, DEFAULT_GUEST_CID, EPHEMERAL_PORT_MAX, EPHEMERAL_PORT_MIN,
    HOST_BUF_ALLOC, HOST_BUF_ALLOC_FAST, MAX_ACTIVE_CONNS, VIRTIO_VSOCK_OP_REQUEST,
    VSOCK_QUEUE_MAX_FAST, VSOCK_QUEUE_MAX_STD, VSOCK_SOCK_BUF_BYTES,
};

/// VirtIO-vsock (`DeviceID = 19`) device with 3 queues (RX=0, TX=1, Event=2)
/// and host TCP port forwarding listeners.
pub struct VirtioVsock {
    pub(super) transport: MmioTransport,
    pub(super) guest_cid: u64,
    next_ephemeral_port: u32,
    pub(super) conns: HashMap<(u32, u32), VsockConn>,
    pub(super) pending_ctrl: VecDeque<VirtioVsockHdr>,
    accept_rx: mpsc::Receiver<AcceptedConn>,
    listeners: Vec<ListenerHandle>,
    pub(super) waker: VcpuWaker,
    pub(super) local_stats: VsockStats,
    stats: Arc<Mutex<VsockStats>>,
    pub(super) fast_path: bool,
    pub(super) host_buf_alloc: u32,
    pub(super) credit_threshold: u32,
    pub(super) rx_scratch: Vec<u8>,
    pub(super) tx_scratch: Vec<u8>,
    pub(super) chain_scratch: Vec<VirtDesc>,
    pub(super) keys_scratch: Vec<(u32, u32)>,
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

    pub(super) fn make_hdr(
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

    pub(super) fn sync_stats(&mut self, force: bool) {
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
