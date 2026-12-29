//! VirtIO-net MMIO device exposing guest `eth0` backed by [`UserspaceNat`].

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_NET;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

use super::nat::UserspaceNat;
use super::{
    format_mac, NetStats, VirtioNetTuning, DNS_IP, GATEWAY_IP, GUEST_MAC, JUMBO_ETH_FRAME,
    JUMBO_MTU, MAX_ETH_FRAME, NET_QUEUE_MAX_FAST, NET_QUEUE_MAX_STD, VIRTIO_NET_F_CSUM,
    VIRTIO_NET_F_GUEST_CSUM, VIRTIO_NET_F_MAC, VIRTIO_NET_F_MTU, VIRTIO_NET_F_STATUS,
    VIRTIO_NET_HDR_F_DATA_VALID, VIRTIO_NET_HDR_SIZE, VIRTIO_NET_S_LINK_UP,
};

/// VirtIO-net (`DeviceID = 1`) device exposing guest `eth0` backed by [`UserspaceNat`].
pub struct VirtioNet {
    pub(super) transport: MmioTransport,
    pub(super) nat: UserspaceNat,
    tuning: VirtioNetTuning,
    tx_scratch: Vec<u8>,
    chain_scratch: Vec<VirtDesc>,
    ops_since_sync: u32,
    last_stats_sync: Instant,
    local_stats: NetStats,
    stats: Arc<Mutex<NetStats>>,
}

impl VirtioNet {
    /// Creates a new `VirtioNet` device with MAC `02:57:48:50:58:01` and `smoltcp` userspace NAT.
    #[must_use]
    pub fn new(waker: VcpuWaker) -> (Self, Arc<Mutex<NetStats>>) {
        Self::with_mesh_and_tuning(
            waker,
            HashMap::new(),
            HashMap::new(),
            VirtioNetTuning::default(),
        )
    }

    /// Creates a `VirtioNet` device configured with compose service DNS and private mesh routes.
    #[must_use]
    pub fn with_mesh(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
    ) -> (Self, Arc<Mutex<NetStats>>) {
        Self::with_mesh_and_tuning(waker, mesh_dns, mesh_tcp_routes, VirtioNetTuning::default())
    }

    /// Creates a `VirtioNet` device with compose mesh routes and optional fast-path / jumbo MTU tuning.
    #[must_use]
    pub fn with_mesh_and_tuning(
        waker: VcpuWaker,
        mesh_dns: HashMap<String, Ipv4Addr>,
        mesh_tcp_routes: HashMap<(Ipv4Addr, u16), u16>,
        tuning: VirtioNetTuning,
    ) -> (Self, Arc<Mutex<NetStats>>) {
        let mut features = VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS;
        if tuning.jumbo_mtu {
            features |= VIRTIO_NET_F_MTU | VIRTIO_NET_F_GUEST_CSUM | VIRTIO_NET_F_CSUM;
        }
        let queue_max = if tuning.fast_path {
            NET_QUEUE_MAX_FAST
        } else {
            NET_QUEUE_MAX_STD
        };
        let local_stats = NetStats {
            guest_mac: format_mac(GUEST_MAC),
            gateway_ip: GATEWAY_IP.to_string(),
            dns_ip: DNS_IP.to_string(),
            ..NetStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));
        let dev = Self {
            transport: MmioTransport::with_queue_max(VIRTIO_DEVICE_ID_NET, features, 2, queue_max),
            nat: UserspaceNat::with_mesh_and_tuning(waker, mesh_dns, mesh_tcp_routes, tuning),
            tuning,
            tx_scratch: Vec::with_capacity(if tuning.jumbo_mtu {
                JUMBO_ETH_FRAME + VIRTIO_NET_HDR_SIZE
            } else {
                MAX_ETH_FRAME + VIRTIO_NET_HDR_SIZE
            }),
            chain_scratch: Vec::with_capacity(8),
            ops_since_sync: 0,
            last_stats_sync: Instant::now(),
            local_stats,
            stats: Arc::clone(&stats),
        };
        (dev, stats)
    }

    pub(super) fn config_space(&self) -> [u8; 12] {
        let mtu = if self.tuning.jumbo_mtu {
            JUMBO_MTU
        } else {
            1500u16
        };
        let mut cfg = [0u8; 12];
        cfg[0..6].copy_from_slice(&GUEST_MAC);
        cfg[6..8].copy_from_slice(&VIRTIO_NET_S_LINK_UP.to_le_bytes());
        cfg[8..10].copy_from_slice(&1u16.to_le_bytes()); // max_virtqueue_pairs
        cfg[10..12].copy_from_slice(&mtu.to_le_bytes()); // mtu
        cfg
    }

    fn sync_stats(&mut self, force: bool) {
        if self.tuning.fast_path && !force {
            self.ops_since_sync += 1;
            if self.ops_since_sync < 256
                && self.last_stats_sync.elapsed() < Duration::from_millis(50)
            {
                return;
            }
        }
        self.ops_since_sync = 0;
        self.last_stats_sync = Instant::now();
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
        if self.tx_scratch.len() <= VIRTIO_NET_HDR_SIZE {
            return;
        }
        let frame_len = self.tx_scratch.len() - VIRTIO_NET_HDR_SIZE;
        self.local_stats.tx_frames += 1;
        self.local_stats.tx_bytes += frame_len as u64;
        if self.tuning.fast_path {
            self.nat.ingest_guest_frame(
                &self.tx_scratch[VIRTIO_NET_HDR_SIZE..],
                &mut self.local_stats,
            );
        } else {
            self.nat.handle_guest_frame(
                &self.tx_scratch[VIRTIO_NET_HDR_SIZE..],
                &mut self.local_stats,
            );
        }
    }

    fn write_rx_chain(
        chain: &[VirtDesc],
        frame: &[u8],
        ram: &mut PageBuffer,
        data_valid_flag: bool,
    ) -> Result<u32, String> {
        let mut hdr = [0u8; VIRTIO_NET_HDR_SIZE];
        if data_valid_flag {
            hdr[0] = VIRTIO_NET_HDR_F_DATA_VALID;
        }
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
        let mut chain = std::mem::take(&mut self.chain_scratch);
        while self.nat.peek_guest_rx().is_some() {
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
            let Some(frame) = self.nat.pop_guest_rx() else {
                break;
            };
            match Self::write_rx_chain(&chain, &frame, ram, self.tuning.jumbo_mtu) {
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
        self.chain_scratch = chain;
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
        self.sync_stats(notify_q.is_none());
        if signal {
            self.transport.signal_used_ring()
        } else {
            irq
        }
    }

    fn poll(&mut self, ram: &mut PageBuffer) -> IrqAction {
        self.nat.poll(&mut self.local_stats);
        let pushed = self.flush_rx_queue(ram);
        self.sync_stats(false);
        if pushed {
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }
}
