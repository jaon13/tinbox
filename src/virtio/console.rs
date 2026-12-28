//! VirtIO-console (`DeviceID = 3`) over VirtIO-MMIO v2 (`VR00`, `0xD000_0000`, IRQ 5).
//!
//! Supports bidirectional TX (`queue 1`) and RX (`queue 0`) split virtqueues,
//! `VIRTIO_CONSOLE_F_SIZE` (`cols`/`rows` config space + `0x02` config-change IRQ),
//! `VIRTIO_CONSOLE_F_EMERG_WRITE` (`+0x108`), and optional live log file streaming.

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_CONSOLE;
use crate::vmm::vcpu_loop::VcpuWaker;
use crate::whpx::win_ffi::PageBuffer;

const VIRTIO_CONSOLE_F_SIZE: u64 = 1 << 0;
const VIRTIO_CONSOLE_F_EMERG_WRITE: u64 = 1 << 2;

/// Shared captured output and telemetry for [`VirtioConsole`].
#[derive(Debug, Default)]
pub struct ConsoleState {
    pub tx_bytes: Vec<u8>,
    pub first_tx_at: Option<Instant>,
    pub tx_chunks: u64,
    pub rx_chunks: u64,
    pub rx_bytes_delivered: u64,
    pub config_changes: u64,
    pub emerg_writes: u64,
    pub queue_errors: u64,
    pub total_reads: u64,
    pub total_writes: u64,
    pub queue_notifies: u64,
    pub max_status_seen: u32,
}

#[derive(Debug, Default)]
struct ConsoleRxBuffer {
    bytes: VecDeque<u8>,
    pending_resize: Option<(u16, u16)>,
}

/// Thread-safe handle allowing host stdin / resize / Ctrl+C threads to push RX bytes
/// and terminal size updates into [`VirtioConsole`] and immediately wake the WHPX vCPU.
#[derive(Clone)]
pub struct ConsoleInputHandle {
    rx: Arc<Mutex<ConsoleRxBuffer>>,
    waker: VcpuWaker,
}

impl ConsoleInputHandle {
    /// Queues host bytes for delivery into the guest RX virtqueue (`queue 0`) and wakes vCPU 0.
    pub fn push_rx_bytes(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if let Ok(mut buf) = self.rx.lock() {
            buf.bytes.extend(data);
        }
        self.waker.wake();
    }

    /// Updates VirtIO-console config `cols`/`rows`, triggers config-change IRQ (`0x02`),
    /// and wakes vCPU 0.
    pub fn set_size(&self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        if let Ok(mut buf) = self.rx.lock() {
            buf.pending_resize = Some((cols, rows));
        }
        self.waker.wake();
    }
}

/// VirtIO-console (`DeviceID = 3`) with bidirectional RX (`queue 0`), TX (`queue 1`),
/// dynamic `cols`/`rows` config space, and `VIRTIO_CONSOLE_F_EMERG_WRITE` (`+0x108`).
pub struct VirtioConsole {
    transport: MmioTransport,
    state: Arc<Mutex<ConsoleState>>,
    rx: Arc<Mutex<ConsoleRxBuffer>>,
    cols: u16,
    rows: u16,
    stream_to_stdout: bool,
    log_sink: Option<Arc<Mutex<File>>>,
}

impl VirtioConsole {
    /// Creates a new `VirtioConsole` with default `80x24` geometry returning `(device, shared_state)`.
    #[must_use]
    pub fn new(stream_to_stdout: bool) -> (Self, Arc<Mutex<ConsoleState>>) {
        let (dev, state, _input) =
            Self::with_options(stream_to_stdout, 80, 24, VcpuWaker::new(), None);
        (dev, state)
    }

    /// Creates a `VirtioConsole` with explicit geometry, async [`VcpuWaker`], and optional live log sink.
    #[must_use]
    pub fn with_options(
        stream_to_stdout: bool,
        cols: u16,
        rows: u16,
        waker: VcpuWaker,
        log_sink: Option<Arc<Mutex<File>>>,
    ) -> (Self, Arc<Mutex<ConsoleState>>, ConsoleInputHandle) {
        let features = VIRTIO_F_VERSION_1 | VIRTIO_CONSOLE_F_SIZE | VIRTIO_CONSOLE_F_EMERG_WRITE;
        let state = Arc::new(Mutex::new(ConsoleState::default()));
        let rx = Arc::new(Mutex::new(ConsoleRxBuffer::default()));
        let input = ConsoleInputHandle {
            rx: Arc::clone(&rx),
            waker,
        };
        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_CONSOLE, features, 2),
            state: Arc::clone(&state),
            rx,
            cols: cols.max(1),
            rows: rows.max(1),
            stream_to_stdout,
            log_sink,
        };
        (dev, state, input)
    }

    /// Directly queues RX bytes on the device (useful for unit tests and local injection).
    pub fn push_rx_bytes(&self, bytes: &[u8]) {
        if let Ok(mut buf) = self.rx.lock() {
            buf.bytes.extend(bytes);
        }
    }

    /// Directly updates terminal size and flags a pending config-change interrupt (`0x02`).
    pub fn request_resize(&self, cols: u16, rows: u16) {
        if cols > 0 && rows > 0 {
            if let Ok(mut buf) = self.rx.lock() {
                buf.pending_resize = Some((cols, rows));
            }
        }
    }

    fn config_space(&self) -> [u8; 12] {
        let mut cfg = [0u8; 12];
        cfg[0..2].copy_from_slice(&self.cols.to_le_bytes()); // cols
        cfg[2..4].copy_from_slice(&self.rows.to_le_bytes()); // rows
        cfg[4..8].copy_from_slice(&1u32.to_le_bytes()); // max_nr_ports
        cfg
    }

    fn sync_transport_stats(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.total_reads = self.transport.total_reads;
            st.total_writes = self.transport.total_writes;
            st.queue_notifies = self.transport.queue_notifies;
            st.max_status_seen = self.transport.max_status_seen;
        }
    }

    fn record_tx(&self, bytes: &[u8], is_emerg: bool) {
        if self.stream_to_stdout {
            let mut stdout = std::io::stdout().lock();
            if let Err(err) = stdout.write_all(bytes).and_then(|()| stdout.flush()) {
                eprintln!("virtio-console stdout write error: {err}");
            }
        }
        if let Some(sink) = &self.log_sink {
            if let Ok(mut file) = sink.lock() {
                if let Err(err) = file.write_all(bytes).and_then(|()| file.flush()) {
                    eprintln!("virtio-console log sink write error: {err}");
                }
            }
        }
        if let Ok(mut st) = self.state.lock() {
            if st.first_tx_at.is_none() {
                st.first_tx_at = Some(Instant::now());
            }
            st.tx_bytes.extend_from_slice(bytes);
            if is_emerg {
                st.emerg_writes += 1;
            } else {
                st.tx_chunks += 1;
            }
        }
    }

    fn inc_queue_error(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.queue_errors += 1;
        }
    }

    fn process_rx_queue(&mut self, ram: &mut PageBuffer) -> IrqAction {
        if !self.transport.queues[0].ready {
            return IrqAction::None;
        }
        let mut delivered_any = false;
        let mut total_bytes_delivered = 0u64;
        let mut total_chunks = 0u64;

        loop {
            let has_pending = self.rx.lock().map(|b| !b.bytes.is_empty()).unwrap_or(false);
            if !has_pending {
                break;
            }
            let popped = match self.transport.queues[0].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.inc_queue_error();
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };

            let mut written_in_chain = 0u32;
            for desc in &chain {
                if (desc.flags & VRING_DESC_F_WRITE) == 0 || desc.len == 0 {
                    continue;
                }
                let chunk: Vec<u8> = match self.rx.lock() {
                    Ok(mut buf) => {
                        let take = (desc.len as usize).min(buf.bytes.len());
                        buf.bytes.drain(..take).collect()
                    }
                    Err(_) => Vec::new(),
                };
                if chunk.is_empty() {
                    break;
                }
                if ram.write_at(desc.addr as usize, &chunk).is_ok() {
                    written_in_chain = written_in_chain.saturating_add(chunk.len() as u32);
                } else {
                    self.inc_queue_error();
                    break;
                }
            }

            if self.transport.queues[0]
                .push_used(ram, head, written_in_chain)
                .is_err()
            {
                self.inc_queue_error();
            }
            if written_in_chain > 0 {
                delivered_any = true;
                total_bytes_delivered += u64::from(written_in_chain);
                total_chunks += 1;
            }
        }

        if delivered_any {
            if let Ok(mut st) = self.state.lock() {
                st.rx_chunks += total_chunks;
                st.rx_bytes_delivered += total_bytes_delivered;
            }
            self.sync_transport_stats();
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }

    fn process_tx_queue(&mut self, ram: &mut PageBuffer) -> IrqAction {
        let mut processed_any = false;
        loop {
            let popped = match self.transport.queues[1].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.inc_queue_error();
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            for desc in &chain {
                if (desc.flags & VRING_DESC_F_WRITE) == 0 && desc.len > 0 {
                    if let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) {
                        self.record_tx(slice, false);
                    } else {
                        self.inc_queue_error();
                    }
                }
            }
            if self.transport.queues[1].push_used(ram, head, 0).is_err() {
                self.inc_queue_error();
            }
            processed_any = true;
        }
        self.sync_transport_stats();
        if processed_any {
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }
}

impl MmioDevice for VirtioConsole {
    fn name(&self) -> &'static str {
        "virtio-console"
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
        self.sync_transport_stats();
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
            let cfg_off = (offset - 0x100) as usize;
            if cfg_off == 0x08 {
                self.record_tx(&[data[0]], true);
            }
            self.sync_transport_stats();
            return IrqAction::None;
        }

        let val = read_le_u32_from_slice(data, size);
        let (notify_q, irq) = self.transport.write_common_u32(offset, val);
        self.sync_transport_stats();
        match notify_q {
            Some(0) => self.process_rx_queue(ram),
            Some(1) => self.process_tx_queue(ram),
            _ => irq,
        }
    }

    fn poll(&mut self, ram: &mut PageBuffer) -> IrqAction {
        let resize = self
            .rx
            .lock()
            .ok()
            .and_then(|mut b| b.pending_resize.take());
        let mut need_irq = false;

        if let Some((cols, rows)) = resize {
            self.cols = cols;
            self.rows = rows;
            if let Ok(mut st) = self.state.lock() {
                st.config_changes += 1;
            }
            let _ = self.transport.signal_config_change();
            need_irq = true;
        }

        if self.process_rx_queue(ram) == IrqAction::Assert {
            need_irq = true;
        }

        if need_irq {
            self.sync_transport_stats();
            IrqAction::Assert
        } else {
            IrqAction::None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_u32(
        dev: &mut VirtioConsole,
        offset: u32,
        val: u32,
        ram: &mut PageBuffer,
    ) -> IrqAction {
        let mut buf = [0u8; 8];
        buf[0..4].copy_from_slice(&val.to_le_bytes());
        dev.mmio_write(offset, 4, &buf, ram)
    }

    fn read_u32(dev: &mut VirtioConsole, offset: u32, ram: &mut PageBuffer) -> u32 {
        let mut buf = [0u8; 8];
        let _ = dev.mmio_read(offset, 4, &mut buf, ram);
        u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
    }

    #[test]
    fn virtio_console_tx_split_virtqueue_and_emerg_write() {
        let mut ram = PageBuffer::allocate(0x10000).unwrap();
        let (mut con, state) = VirtioConsole::new(false);

        let mut emerg = [0u8; 8];
        emerg[0] = b'!';
        assert_eq!(con.mmio_write(0x108, 4, &emerg, &mut ram), IrqAction::None);

        let desc_gpa = 0x1000u64;
        let avail_gpa = 0x2000u64;
        let used_gpa = 0x3000u64;
        let msg_gpa = 0x4000u64;
        ram.write_at(msg_gpa as usize, b"hello-hvc0").unwrap();
        ram.write_u64_le(desc_gpa as usize, msg_gpa).unwrap();
        ram.write_u32_le(desc_gpa as usize + 8, 10).unwrap();
        ram.write_u16_le(desc_gpa as usize + 12, 0).unwrap();
        ram.write_u16_le(avail_gpa as usize + 2, 1).unwrap();
        ram.write_u16_le(avail_gpa as usize + 4, 0).unwrap();

        write_u32(&mut con, 0x030, 1, &mut ram);
        write_u32(&mut con, 0x038, 16, &mut ram);
        write_u32(&mut con, 0x080, desc_gpa as u32, &mut ram);
        write_u32(&mut con, 0x090, avail_gpa as u32, &mut ram);
        write_u32(&mut con, 0x0A0, used_gpa as u32, &mut ram);
        write_u32(&mut con, 0x044, 1, &mut ram);
        assert_eq!(write_u32(&mut con, 0x050, 1, &mut ram), IrqAction::Assert);

        let st = state.lock().unwrap();
        assert_eq!(st.tx_bytes, b"!hello-hvc0");
        assert_eq!(ram.read_u16_le(used_gpa as usize + 2).unwrap(), 1);
    }

    #[test]
    fn virtio_console_rx_queue_and_config_resize_irq() {
        let mut ram = PageBuffer::allocate(0x10000).unwrap();
        let (mut con, state, input) =
            VirtioConsole::with_options(false, 80, 24, VcpuWaker::new(), None);

        let desc_gpa = 0x1000u64;
        let avail_gpa = 0x2000u64;
        let used_gpa = 0x3000u64;
        let rx_buf_gpa = 0x4000u64;
        ram.write_u64_le(desc_gpa as usize, rx_buf_gpa).unwrap();
        ram.write_u32_le(desc_gpa as usize + 8, 64).unwrap();
        ram.write_u16_le(desc_gpa as usize + 12, VRING_DESC_F_WRITE)
            .unwrap();
        ram.write_u16_le(avail_gpa as usize + 2, 1).unwrap();
        ram.write_u16_le(avail_gpa as usize + 4, 0).unwrap();

        // Configure RX queue 0
        write_u32(&mut con, 0x030, 0, &mut ram);
        write_u32(&mut con, 0x038, 16, &mut ram);
        write_u32(&mut con, 0x080, desc_gpa as u32, &mut ram);
        write_u32(&mut con, 0x090, avail_gpa as u32, &mut ram);
        write_u32(&mut con, 0x0A0, used_gpa as u32, &mut ram);
        write_u32(&mut con, 0x044, 1, &mut ram);

        input.push_rx_bytes(b"echo ok\n");
        assert_eq!(con.poll(&mut ram), IrqAction::Assert);
        assert_eq!(
            ram.read_slice(rx_buf_gpa as usize, 8).unwrap(),
            b"echo ok\n"
        );
        assert_eq!(ram.read_u16_le(used_gpa as usize + 2).unwrap(), 1);
        assert_eq!(ram.read_u32_le(used_gpa as usize + 8).unwrap(), 8);
        assert_eq!(read_u32(&mut con, 0x060, &mut ram) & 0x01, 0x01);

        // Ack used IRQ and trigger resize -> config change interrupt bit 0x02
        write_u32(&mut con, 0x064, 0x01, &mut ram);
        assert_eq!(read_u32(&mut con, 0x0FC, &mut ram), 0);
        input.set_size(120, 40);
        assert_eq!(con.poll(&mut ram), IrqAction::Assert);
        assert_eq!(read_u32(&mut con, 0x060, &mut ram) & 0x02, 0x02);
        assert_eq!(read_u32(&mut con, 0x0FC, &mut ram), 1);

        let cfg_word = read_u32(&mut con, 0x100, &mut ram);
        assert_eq!((cfg_word & 0xFFFF) as u16, 120);
        assert_eq!((cfg_word >> 16) as u16, 40);

        let st = state.lock().unwrap();
        assert_eq!(st.rx_bytes_delivered, 8);
        assert_eq!(st.config_changes, 1);
    }
}
