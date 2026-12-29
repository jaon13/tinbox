//! VirtIO 1.1 Split Virtqueue and common VirtIO-MMIO v2 transport registers.

use std::sync::atomic::{fence, Ordering};

use crate::whpx::win_ffi::PageBuffer;

pub const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
pub const VIRTIO_MMIO_VERSION: u32 = 2;
pub const VIRTIO_VENDOR_ID_QEMU: u32 = 0x554D_4551; // "QEMU"

pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VRING_DESC_F_NEXT: u16 = 1;
pub const VRING_DESC_F_WRITE: u16 = 2;

const DEFAULT_QUEUE_MAX: u16 = 256;

/// IRQ line transition requested by a VirtIO-MMIO device after an MMIO access or poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqAction {
    None,
    Assert,
    Deassert,
}

/// Single descriptor in a Split Virtqueue chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
}

/// Split Virtqueue state per VirtIO 1.1 specification (§2.6).
#[derive(Debug, Clone)]
pub struct SplitVirtqueue {
    pub max_size: u16,
    pub size: u16,
    pub ready: bool,
    pub desc_addr: u64,
    pub avail_addr: u64,
    pub used_addr: u64,
    last_avail_idx: u16,
    used_idx: u16,
}

impl Default for SplitVirtqueue {
    fn default() -> Self {
        Self::with_max_size(DEFAULT_QUEUE_MAX)
    }
}

impl SplitVirtqueue {
    /// Creates a split virtqueue with a custom maximum queue depth.
    #[must_use]
    pub fn with_max_size(max_size: u16) -> Self {
        Self {
            max_size,
            size: max_size,
            ready: false,
            desc_addr: 0,
            avail_addr: 0,
            used_addr: 0,
            last_avail_idx: 0,
            used_idx: 0,
        }
    }

    /// Resets queue addresses, readiness, and ring indices.
    pub fn reset(&mut self) {
        self.size = self.max_size;
        self.ready = false;
        self.desc_addr = 0;
        self.avail_addr = 0;
        self.used_addr = 0;
        self.last_avail_idx = 0;
        self.used_idx = 0;
    }

    /// Pops the next available descriptor chain into `chain`, reusing its capacity without allocating.
    pub fn pop_avail_into(
        &mut self,
        ram: &PageBuffer,
        chain: &mut Vec<VirtDesc>,
    ) -> Result<Option<u16>, String> {
        chain.clear();
        if !self.ready || self.size == 0 {
            return Ok(None);
        }
        fence(Ordering::Acquire);
        let avail_idx = ram.read_u16_le(self.avail_addr as usize + 2)?;
        if self.last_avail_idx == avail_idx {
            return Ok(None);
        }
        let ring_slot = usize::from(self.last_avail_idx % self.size);
        let head = ram.read_u16_le(self.avail_addr as usize + 4 + ring_slot * 2)?;
        self.last_avail_idx = self.last_avail_idx.wrapping_add(1);

        let mut idx = head;
        for _ in 0..self.size {
            if idx >= self.size {
                return Err(format!("virtqueue descriptor index {idx} >= {}", self.size));
            }
            let base = self.desc_addr as usize + usize::from(idx) * 16;
            let addr = ram.read_u64_le(base)?;
            let len = ram.read_u32_le(base + 8)?;
            let flags = ram.read_u16_le(base + 12)?;
            let next = ram.read_u16_le(base + 14)?;
            chain.push(VirtDesc { addr, len, flags });
            if (flags & VRING_DESC_F_NEXT) == 0 {
                break;
            }
            idx = next;
        }
        Ok(Some(head))
    }

    /// Pops the next available descriptor chain from guest RAM, if any.
    pub fn pop_avail(&mut self, ram: &PageBuffer) -> Result<Option<(u16, Vec<VirtDesc>)>, String> {
        let mut chain = Vec::with_capacity(4);
        match self.pop_avail_into(ram, &mut chain)? {
            Some(head) => Ok(Some((head, chain))),
            None => Ok(None),
        }
    }

    /// Writes a completed descriptor chain into the guest used ring.
    pub fn push_used(
        &mut self,
        ram: &mut PageBuffer,
        head: u16,
        bytes_written: u32,
    ) -> Result<(), String> {
        if !self.ready || self.size == 0 {
            return Ok(());
        }
        let slot = usize::from(self.used_idx % self.size);
        let elem_off = self.used_addr as usize + 4 + slot * 8;
        ram.write_u32_le(elem_off, u32::from(head))?;
        ram.write_u32_le(elem_off + 4, bytes_written)?;
        self.used_idx = self.used_idx.wrapping_add(1);
        fence(Ordering::Release);
        ram.write_u16_le(self.used_addr as usize + 2, self.used_idx)?;
        Ok(())
    }
}

/// Common VirtIO-MMIO v2 transport state shared by all concrete VirtIO devices.
#[derive(Debug)]
pub struct MmioTransport {
    pub device_id: u32,
    pub device_features: u64,
    pub device_features_sel: u32,
    pub driver_features_sel: u32,
    pub driver_features: [u32; 2],
    pub queue_sel: u32,
    pub queues: Vec<SplitVirtqueue>,
    pub interrupt_status: u32,
    pub status: u32,
    pub max_status_seen: u32,
    pub config_generation: u32,
    pub queue_notifies: u64,
    pub total_reads: u64,
    pub total_writes: u64,
}

impl MmioTransport {
    /// Creates a VirtIO-MMIO v2 transport with `num_queues` split virtqueues.
    #[must_use]
    pub fn new(device_id: u32, device_features: u64, num_queues: usize) -> Self {
        Self::with_queue_max(device_id, device_features, num_queues, DEFAULT_QUEUE_MAX)
    }

    /// Creates a VirtIO-MMIO v2 transport with a custom maximum queue depth.
    #[must_use]
    pub fn with_queue_max(
        device_id: u32,
        device_features: u64,
        num_queues: usize,
        max_size: u16,
    ) -> Self {
        Self {
            device_id,
            device_features,
            device_features_sel: 0,
            driver_features_sel: 0,
            driver_features: [0; 2],
            queue_sel: 0,
            queues: vec![SplitVirtqueue::with_max_size(max_size); num_queues],
            interrupt_status: 0,
            status: 0,
            max_status_seen: 0,
            config_generation: 0,
            queue_notifies: 0,
            total_reads: 0,
            total_writes: 0,
        }
    }

    /// Reads a common VirtIO-MMIO v2 register (`offset < 0x100`).
    pub fn read_common_u32(&mut self, offset: u32) -> u32 {
        self.total_reads += 1;
        match offset {
            0x000 => VIRTIO_MMIO_MAGIC,
            0x004 => VIRTIO_MMIO_VERSION,
            0x008 => self.device_id,
            0x00C => VIRTIO_VENDOR_ID_QEMU,
            0x010 => match self.device_features_sel {
                0 => (self.device_features & 0xFFFF_FFFF) as u32,
                1 => (self.device_features >> 32) as u32,
                _ => 0,
            },
            0x034 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u32::from(q.max_size)),
            0x044 => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| u32::from(q.ready)),
            0x060 => self.interrupt_status,
            0x070 => self.status,
            0x0FC => self.config_generation,
            _ => 0,
        }
    }

    /// Writes a common VirtIO-MMIO v2 register (`offset < 0x100`).
    /// Returns `(Option<notified_queue_idx>, IrqAction)`.
    pub fn write_common_u32(&mut self, offset: u32, val: u32) -> (Option<usize>, IrqAction) {
        self.total_writes += 1;
        let q_idx = self.queue_sel as usize;
        match offset {
            0x014 => self.device_features_sel = val,
            0x020 => {
                if let Some(slot) = self
                    .driver_features
                    .get_mut(self.driver_features_sel as usize)
                {
                    *slot = val;
                }
            }
            0x024 => self.driver_features_sel = val,
            0x030 => self.queue_sel = val,
            0x038 => {
                if let Some(q) = self.queues.get_mut(q_idx) {
                    q.size = (val as u16).min(q.max_size);
                }
            }
            0x044 => {
                if let Some(q) = self.queues.get_mut(q_idx) {
                    q.ready = val != 0;
                }
            }
            0x050 => {
                self.queue_notifies += 1;
                return (Some(val as usize), IrqAction::None);
            }
            0x064 => {
                self.interrupt_status &= !val;
                if self.interrupt_status == 0 {
                    return (None, IrqAction::Deassert);
                }
            }
            0x070 => {
                if val == 0 {
                    self.status = 0;
                    self.interrupt_status = 0;
                    for q in &mut self.queues {
                        q.reset();
                    }
                    return (None, IrqAction::Deassert);
                }
                self.status = val;
                self.max_status_seen |= val;
            }
            0x080 => self.update_queue_addr(q_idx, |q| &mut q.desc_addr, false, val),
            0x084 => self.update_queue_addr(q_idx, |q| &mut q.desc_addr, true, val),
            0x090 => self.update_queue_addr(q_idx, |q| &mut q.avail_addr, false, val),
            0x094 => self.update_queue_addr(q_idx, |q| &mut q.avail_addr, true, val),
            0x0A0 => self.update_queue_addr(q_idx, |q| &mut q.used_addr, false, val),
            0x0A4 => self.update_queue_addr(q_idx, |q| &mut q.used_addr, true, val),
            _ => {}
        }
        (None, IrqAction::None)
    }

    fn update_queue_addr(
        &mut self,
        q_idx: usize,
        field: fn(&mut SplitVirtqueue) -> &mut u64,
        high: bool,
        val: u32,
    ) {
        if let Some(q) = self.queues.get_mut(q_idx) {
            let target = field(q);
            if high {
                *target = (*target & 0x0000_0000_FFFF_FFFF) | (u64::from(val) << 32);
            } else {
                *target = (*target & 0xFFFF_FFFF_0000_0000) | u64::from(val);
            }
        }
    }

    /// Raises the Used Buffer Notification interrupt status bit (`bit 0`).
    pub fn signal_used_ring(&mut self) -> IrqAction {
        self.interrupt_status |= 1;
        IrqAction::Assert
    }

    /// Raises the Configuration Change Notification interrupt bit (`bit 1`, `0x02`)
    /// and increments `ConfigGeneration` (`0x0FC`).
    pub fn signal_config_change(&mut self) -> IrqAction {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.interrupt_status |= 2;
        IrqAction::Assert
    }
}

/// Copies up to 8 bytes from device config space into an MMIO read data buffer.
pub fn read_config_bytes(cfg: &[u8], cfg_offset: usize, size: usize, data: &mut [u8; 8]) {
    *data = [0u8; 8];
    for (i, slot) in data.iter_mut().take(size.min(8)).enumerate() {
        *slot = cfg.get(cfg_offset + i).copied().unwrap_or(0);
    }
}

/// Reads a little-endian `u32` from an MMIO write data buffer.
#[must_use]
pub fn read_le_u32_from_slice(data: &[u8; 8], size: usize) -> u32 {
    let mut bytes = [0u8; 4];
    let n = size.min(4);
    bytes[..n].copy_from_slice(&data[..n]);
    u32::from_le_bytes(bytes)
}

/// Writes a little-endian `u32` into an MMIO read data buffer.
pub fn write_le_u32_to_slice(val: u32, size: usize, data: &mut [u8; 8]) {
    let bytes = val.to_le_bytes();
    *data = [0u8; 8];
    let n = size.min(4);
    data[..n].copy_from_slice(&bytes[..n]);
}
