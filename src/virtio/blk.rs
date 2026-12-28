//! VirtIO-blk (`DeviceID = 2`) over VirtIO-MMIO v2 (`VR01`, `0xD000_1000`, IRQ 6).

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_BLK;
use crate::whpx::win_ffi::PageBuffer;

const VIRTIO_BLK_F_RO: u64 = 1 << 5;
const VIRTIO_BLK_F_BLK_SIZE: u64 = 1 << 6;
const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_T_GET_ID: u32 = 8;

const VIRTIO_BLK_S_OK: u8 = 0;
const VIRTIO_BLK_S_IOERR: u8 = 1;
const VIRTIO_BLK_S_UNSUPP: u8 = 2;

const SECTOR_SIZE: u64 = 512;

/// Shared telemetry counters for [`VirtioBlk`].
#[derive(Debug, Default, Clone)]
pub struct BlkStats {
    pub capacity_sectors: u64,
    pub read_only: bool,
    pub total_reads: u64,
    pub total_writes: u64,
    pub max_status_seen: u32,
    pub queue_notifies: u64,
    pub read_ops: u64,
    pub write_ops: u64,
    pub flush_ops: u64,
    pub get_id_ops: u64,
    pub bytes_read: u64,
    pub bytes_written: u64,
    pub io_errors: u64,
}

/// VirtIO-blk (`DeviceID = 2`) backed by a host disk image (immutable EROFS or RW disk).
pub struct VirtioBlk {
    transport: MmioTransport,
    file: File,
    capacity_sectors: u64,
    read_only: bool,
    stats: Arc<Mutex<BlkStats>>,
}

impl VirtioBlk {
    /// Opens a host image read-only (ideal for immutable `EROFS` rootfs images).
    pub fn open_readonly(path: &Path) -> Result<(Self, Arc<Mutex<BlkStats>>), String> {
        Self::open_internal(path, true)
    }

    /// Opens a host image read-write.
    pub fn open_readwrite(path: &Path) -> Result<(Self, Arc<Mutex<BlkStats>>), String> {
        Self::open_internal(path, false)
    }

    fn open_internal(path: &Path, read_only: bool) -> Result<(Self, Arc<Mutex<BlkStats>>), String> {
        let mut opts = OpenOptions::new();
        opts.read(true).write(!read_only);
        let file = opts
            .open(path)
            .map_err(|e| format!("Failed to open VirtIO-blk disk '{}': {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("Failed to stat VirtIO-blk disk '{}': {e}", path.display()))?;
        let capacity_sectors = meta.len() / SECTOR_SIZE;
        if capacity_sectors == 0 {
            return Err(format!(
                "VirtIO-blk disk '{}' is smaller than 512 bytes",
                path.display()
            ));
        }
        let mut features = VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_BLK_SIZE | VIRTIO_BLK_F_FLUSH;
        if read_only {
            features |= VIRTIO_BLK_F_RO;
        }
        let stats = Arc::new(Mutex::new(BlkStats {
            capacity_sectors,
            read_only,
            ..BlkStats::default()
        }));
        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_BLK, features, 1),
            file,
            capacity_sectors,
            read_only,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    fn config_space(&self) -> [u8; 32] {
        let mut cfg = [0u8; 32];
        cfg[0..8].copy_from_slice(&self.capacity_sectors.to_le_bytes());
        cfg[12..16].copy_from_slice(&128u32.to_le_bytes()); // seg_max
        cfg[20..24].copy_from_slice(&(SECTOR_SIZE as u32).to_le_bytes()); // blk_size
        cfg
    }

    fn sync_transport_stats(&self) {
        if let Ok(mut st) = self.stats.lock() {
            st.total_reads = self.transport.total_reads;
            st.total_writes = self.transport.total_writes;
            st.max_status_seen = self.transport.max_status_seen;
            st.queue_notifies = self.transport.queue_notifies;
        }
    }

    fn record_io_error(&self) {
        if let Ok(mut st) = self.stats.lock() {
            st.io_errors += 1;
        }
    }

    fn process_request_queue(&mut self, ram: &mut PageBuffer) -> IrqAction {
        let mut processed_any = false;
        loop {
            let popped = match self.transport.queues[0].pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.record_io_error();
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            let used_len = self.handle_request(&chain, ram);
            if self.transport.queues[0]
                .push_used(ram, head, used_len)
                .is_err()
            {
                self.record_io_error();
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

    fn handle_request(&mut self, chain: &[VirtDesc], ram: &mut PageBuffer) -> u32 {
        if chain.len() < 2 {
            self.record_io_error();
            return 0;
        }
        let hdr = chain[0];
        let status_desc = chain[chain.len() - 1];
        if hdr.len < 16 || status_desc.len < 1 || (status_desc.flags & VRING_DESC_F_WRITE) == 0 {
            self.record_io_error();
            return 0;
        }
        let Ok(req_type) = ram.read_u32_le(hdr.addr as usize) else {
            self.record_io_error();
            return 0;
        };
        let Ok(sector) = ram.read_u64_le(hdr.addr as usize + 8) else {
            self.record_io_error();
            return 0;
        };
        let data_descs = &chain[1..chain.len() - 1];
        let (status, guest_written) = match req_type {
            VIRTIO_BLK_T_IN => self.exec_read(sector, data_descs, ram),
            VIRTIO_BLK_T_OUT => self.exec_write(sector, data_descs, ram),
            VIRTIO_BLK_T_FLUSH => self.exec_flush(),
            VIRTIO_BLK_T_GET_ID => self.exec_get_id(data_descs, ram),
            _ => (VIRTIO_BLK_S_UNSUPP, 0),
        };
        let status_addr = status_desc.addr as usize + (status_desc.len as usize - 1);
        if ram.write_u8(status_addr, status).is_err() {
            self.record_io_error();
            return 0;
        }
        guest_written.saturating_add(1)
    }

    fn exec_read(&mut self, sector: u64, descs: &[VirtDesc], ram: &mut PageBuffer) -> (u8, u32) {
        let Some(mut byte_off) = sector.checked_mul(SECTOR_SIZE) else {
            self.record_io_error();
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let max_bytes = self.capacity_sectors * SECTOR_SIZE;
        let mut total_written: u32 = 0;
        let mut scratch = Vec::new();
        for d in descs {
            if (d.flags & VRING_DESC_F_WRITE) == 0 {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, total_written);
            }
            let len = d.len as usize;
            let Some(end) = byte_off.checked_add(len as u64) else {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, total_written);
            };
            if end > max_bytes {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, total_written);
            }
            scratch.resize(len, 0);
            if self.file.seek(SeekFrom::Start(byte_off)).is_err()
                || self.file.read_exact(&mut scratch).is_err()
                || ram.write_at(d.addr as usize, &scratch).is_err()
            {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, total_written);
            }
            byte_off = end;
            total_written = total_written.saturating_add(d.len);
        }
        if let Ok(mut st) = self.stats.lock() {
            st.read_ops += 1;
            st.bytes_read += u64::from(total_written);
        }
        (VIRTIO_BLK_S_OK, total_written)
    }

    fn exec_write(&mut self, sector: u64, descs: &[VirtDesc], ram: &PageBuffer) -> (u8, u32) {
        if self.read_only {
            self.record_io_error();
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        let Some(mut byte_off) = sector.checked_mul(SECTOR_SIZE) else {
            self.record_io_error();
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let max_bytes = self.capacity_sectors * SECTOR_SIZE;
        let mut total_bytes: u64 = 0;
        for d in descs {
            if (d.flags & VRING_DESC_F_WRITE) != 0 {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            }
            let len = d.len as usize;
            let Some(end) = byte_off.checked_add(len as u64) else {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            };
            if end > max_bytes {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            }
            let Ok(slice) = ram.read_slice(d.addr as usize, len) else {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            };
            if self.file.seek(SeekFrom::Start(byte_off)).is_err()
                || self.file.write_all(slice).is_err()
            {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            }
            byte_off = end;
            total_bytes += len as u64;
        }
        if let Ok(mut st) = self.stats.lock() {
            st.write_ops += 1;
            st.bytes_written += total_bytes;
        }
        (VIRTIO_BLK_S_OK, 0)
    }

    fn exec_flush(&mut self) -> (u8, u32) {
        if let Ok(mut st) = self.stats.lock() {
            st.flush_ops += 1;
        }
        if !self.read_only && self.file.sync_data().is_err() {
            self.record_io_error();
            return (VIRTIO_BLK_S_IOERR, 0);
        }
        (VIRTIO_BLK_S_OK, 0)
    }

    fn exec_get_id(&mut self, descs: &[VirtDesc], ram: &mut PageBuffer) -> (u8, u32) {
        if let Ok(mut st) = self.stats.lock() {
            st.get_id_ops += 1;
        }
        let id = b"whpx-ctr-erofs0\0\0\0\0\0";
        if let Some(d) = descs.first() {
            let n = (d.len as usize).min(id.len());
            if ram.write_at(d.addr as usize, &id[..n]).is_err() {
                self.record_io_error();
                return (VIRTIO_BLK_S_IOERR, 0);
            }
            return (VIRTIO_BLK_S_OK, n as u32);
        }
        (VIRTIO_BLK_S_OK, 0)
    }
}

impl MmioDevice for VirtioBlk {
    fn name(&self) -> &'static str {
        "virtio-blk"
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
            self.sync_transport_stats();
            return IrqAction::None;
        }
        let val = read_le_u32_from_slice(data, size);
        let (notify_q, irq) = self.transport.write_common_u32(offset, val);
        self.sync_transport_stats();
        if notify_q == Some(0) {
            return self.process_request_queue(ram);
        }
        irq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::virtio::queue::VRING_DESC_F_NEXT;

    #[test]
    fn virtio_blk_readonly_reads_sector_and_rejects_write() {
        let mut tmp_path = std::env::temp_dir();
        tmp_path.push(format!("tinbox_vblk_ro_{}.img", std::process::id()));
        let mut init_data = vec![0u8; 4096];
        init_data[512..524].copy_from_slice(b"WHPX-EROFS01");
        std::fs::write(&tmp_path, &init_data).unwrap();

        let mut ram = PageBuffer::allocate(0x10000).unwrap();
        let (mut blk, stats) = VirtioBlk::open_readonly(&tmp_path).unwrap();

        let desc_gpa = 0x1000u64;
        let avail_gpa = 0x2000u64;
        let used_gpa = 0x3000u64;
        let hdr_gpa = 0x4000u64;
        let data_gpa = 0x5000u64;
        let status_gpa = 0x6000u64;

        ram.write_u32_le(hdr_gpa as usize, VIRTIO_BLK_T_IN).unwrap();
        ram.write_u64_le(hdr_gpa as usize + 8, 1).unwrap();
        ram.write_u64_le(desc_gpa as usize, hdr_gpa).unwrap();
        ram.write_u32_le(desc_gpa as usize + 8, 16).unwrap();
        ram.write_u16_le(desc_gpa as usize + 12, VRING_DESC_F_NEXT)
            .unwrap();
        ram.write_u16_le(desc_gpa as usize + 14, 1).unwrap();
        ram.write_u64_le(desc_gpa as usize + 16, data_gpa).unwrap();
        ram.write_u32_le(desc_gpa as usize + 24, 512).unwrap();
        ram.write_u16_le(
            desc_gpa as usize + 28,
            VRING_DESC_F_NEXT | VRING_DESC_F_WRITE,
        )
        .unwrap();
        ram.write_u16_le(desc_gpa as usize + 30, 2).unwrap();
        ram.write_u64_le(desc_gpa as usize + 32, status_gpa)
            .unwrap();
        ram.write_u32_le(desc_gpa as usize + 40, 1).unwrap();
        ram.write_u16_le(desc_gpa as usize + 44, VRING_DESC_F_WRITE)
            .unwrap();
        ram.write_u16_le(avail_gpa as usize + 2, 1).unwrap();
        ram.write_u16_le(avail_gpa as usize + 4, 0).unwrap();

        let mut write_blk = |off: u32, val: u32, r: &mut PageBuffer| {
            let mut b = [0u8; 8];
            b[0..4].copy_from_slice(&val.to_le_bytes());
            blk.mmio_write(off, 4, &b, r)
        };
        write_blk(0x030, 0, &mut ram);
        write_blk(0x038, 16, &mut ram);
        write_blk(0x080, desc_gpa as u32, &mut ram);
        write_blk(0x090, avail_gpa as u32, &mut ram);
        write_blk(0x0A0, used_gpa as u32, &mut ram);
        write_blk(0x044, 1, &mut ram);
        assert_eq!(write_blk(0x050, 0, &mut ram), IrqAction::Assert);

        assert_eq!(
            ram.read_slice(status_gpa as usize, 1).unwrap()[0],
            VIRTIO_BLK_S_OK
        );
        assert_eq!(
            ram.read_slice(data_gpa as usize, 12).unwrap(),
            b"WHPX-EROFS01"
        );
        let st = stats.lock().unwrap();
        assert_eq!(st.read_ops, 1);
        assert_eq!(st.bytes_read, 512);
        assert_eq!(st.write_ops, 0);
        drop(st);
        drop(blk);
        std::fs::remove_file(&tmp_path).unwrap();
    }
}
