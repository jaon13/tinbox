//! VirtIO-FS MMIO device lifecycle, virtqueue processing, and FUSE request dispatcher.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::virtio::fuse_abi::*;
use crate::virtio::mmio_bus::MmioDevice;
use crate::virtio::queue::{
    read_config_bytes, read_le_u32_from_slice, write_le_u32_to_slice, IrqAction, MmioTransport,
    VirtDesc, VIRTIO_F_VERSION_1, VRING_DESC_F_WRITE,
};
use crate::virtio::VIRTIO_DEVICE_ID_FS;
use crate::whpx::win_ffi::PageBuffer;

use super::path::{encode_fuse_reply, validate_component};
use super::{FsCacheMode, FsStats, VIRTIO_FS_CONFIG_LEN, VIRTIO_FS_TAG_LEN};

#[derive(Debug, Clone)]
pub(super) struct InodeEntry {
    pub(super) rel_path: PathBuf,
    pub(super) generation: u64,
    pub(super) nlookup: u64,
    pub(super) mode_override: Option<u32>,
}

pub(super) struct FileHandle {
    pub(super) file: File,
    pub(super) nodeid: u64,
}

#[derive(Debug, Clone)]
pub(super) struct DirEntrySnapshot {
    pub(super) ino: u64,
    pub(super) typ: u32,
    pub(super) name: Vec<u8>,
}

pub(super) struct DirHandle {
    pub(super) entries: Vec<DirEntrySnapshot>,
}

/// VirtIO-FS (`DeviceID = 26`) device exposing a confined host folder (or virtual multi-root
/// mapping top-level `m0`, `m1`, ... entries to distinct host folders) over FUSE 7.31+.
pub struct VirtioFs {
    transport: MmioTransport,
    mount_tag: String,
    pub(super) root_canon: PathBuf,
    pub(super) multi_roots: Option<BTreeMap<String, PathBuf>>,
    pub(super) cache_mode: FsCacheMode,
    pub(super) inodes: HashMap<u64, InodeEntry>,
    pub(super) path_to_nodeid: HashMap<PathBuf, u64>,
    pub(super) next_nodeid: u64,
    pub(super) next_generation: u64,
    pub(super) file_handles: HashMap<u64, FileHandle>,
    pub(super) dir_handles: HashMap<u64, DirHandle>,
    pub(super) next_fh: u64,
    pub(super) local_stats: FsStats,
    stats: Arc<Mutex<FsStats>>,
}

impl VirtioFs {
    /// Creates a new `VirtioFs` device confined strictly to `root_dir` (single-mount fast path).
    pub fn new(
        root_dir: &Path,
        mount_tag: &str,
        cache_mode: FsCacheMode,
    ) -> Result<(Self, Arc<Mutex<FsStats>>), String> {
        if mount_tag.is_empty() || mount_tag.len() > VIRTIO_FS_TAG_LEN {
            return Err(format!(
                "virtio-fs mount tag '{}' must be 1..={VIRTIO_FS_TAG_LEN} UTF-8 bytes",
                mount_tag
            ));
        }
        let root_canon = fs::canonicalize(root_dir).map_err(|e| {
            format!(
                "Failed to canonicalize virtio-fs host directory '{}': {e}",
                root_dir.display()
            )
        })?;
        let meta = fs::metadata(&root_canon).map_err(|e| {
            format!(
                "Failed to stat virtio-fs host directory '{}': {e}",
                root_canon.display()
            )
        })?;
        if !meta.is_dir() {
            return Err(format!(
                "virtio-fs host path '{}' is not a directory",
                root_canon.display()
            ));
        }

        let mut inodes = HashMap::new();
        inodes.insert(
            FUSE_ROOT_ID,
            InodeEntry {
                rel_path: PathBuf::new(),
                generation: 1,
                nlookup: 1,
                mode_override: None,
            },
        );
        let mut path_to_nodeid = HashMap::new();
        path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);

        let local_stats = FsStats {
            mount_tag: mount_tag.to_owned(),
            cache_mode,
            ..FsStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));

        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_FS, VIRTIO_F_VERSION_1, 2),
            mount_tag: mount_tag.to_owned(),
            root_canon,
            multi_roots: None,
            cache_mode,
            inodes,
            path_to_nodeid,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_generation: 2,
            file_handles: HashMap::new(),
            dir_handles: HashMap::new(),
            next_fh: 1,
            local_stats,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    /// Creates a virtual multi-root `VirtioFs` device where top-level entries (`m0`, `m1`, ...)
    /// map to separate strictly-confined host directories.
    pub fn new_multi(
        roots: Vec<(String, PathBuf)>,
        mount_tag: &str,
        cache_mode: FsCacheMode,
    ) -> Result<(Self, Arc<Mutex<FsStats>>), String> {
        if mount_tag.is_empty() || mount_tag.len() > VIRTIO_FS_TAG_LEN {
            return Err(format!(
                "virtio-fs mount tag '{}' must be 1..={VIRTIO_FS_TAG_LEN} UTF-8 bytes",
                mount_tag
            ));
        }
        if roots.is_empty() {
            return Err("virtio-fs multi-root requires at least one host directory".to_owned());
        }
        let mut canon_map = BTreeMap::new();
        for (name, dir) in roots {
            if validate_component(&name).is_err() {
                return Err(format!("Invalid virtio-fs virtual root entry '{name}'"));
            }
            let canon = fs::canonicalize(&dir).map_err(|e| {
                format!(
                    "Failed to canonicalize virtio-fs host directory '{}': {e}",
                    dir.display()
                )
            })?;
            let meta = fs::metadata(&canon).map_err(|e| {
                format!(
                    "Failed to stat virtio-fs host directory '{}': {e}",
                    canon.display()
                )
            })?;
            if !meta.is_dir() {
                return Err(format!(
                    "virtio-fs host path '{}' is not a directory",
                    canon.display()
                ));
            }
            canon_map.insert(name, canon);
        }

        let mut inodes = HashMap::new();
        inodes.insert(
            FUSE_ROOT_ID,
            InodeEntry {
                rel_path: PathBuf::new(),
                generation: 1,
                nlookup: 1,
                mode_override: None,
            },
        );
        let mut path_to_nodeid = HashMap::new();
        path_to_nodeid.insert(PathBuf::new(), FUSE_ROOT_ID);

        let local_stats = FsStats {
            mount_tag: mount_tag.to_owned(),
            cache_mode,
            ..FsStats::default()
        };
        let stats = Arc::new(Mutex::new(local_stats.clone()));

        let dev = Self {
            transport: MmioTransport::new(VIRTIO_DEVICE_ID_FS, VIRTIO_F_VERSION_1, 2),
            mount_tag: mount_tag.to_owned(),
            root_canon: PathBuf::new(),
            multi_roots: Some(canon_map),
            cache_mode,
            inodes,
            path_to_nodeid,
            next_nodeid: FUSE_ROOT_ID + 1,
            next_generation: 2,
            file_handles: HashMap::new(),
            dir_handles: HashMap::new(),
            next_fh: 1,
            local_stats,
            stats: Arc::clone(&stats),
        };
        Ok((dev, stats))
    }

    fn config_space(&self) -> [u8; VIRTIO_FS_CONFIG_LEN] {
        let mut cfg = [0u8; VIRTIO_FS_CONFIG_LEN];
        let tag_bytes = self.mount_tag.as_bytes();
        let n = tag_bytes.len().min(VIRTIO_FS_TAG_LEN);
        cfg[..n].copy_from_slice(&tag_bytes[..n]);
        cfg[VIRTIO_FS_TAG_LEN..VIRTIO_FS_CONFIG_LEN].copy_from_slice(&1u32.to_le_bytes());
        cfg
    }

    pub(super) fn sync_stats(&mut self) {
        self.local_stats.total_reads = self.transport.total_reads;
        self.local_stats.total_writes = self.transport.total_writes;
        self.local_stats.queue_notifies = self.transport.queue_notifies;
        self.local_stats.max_status_seen = self.transport.max_status_seen;
        if let Ok(mut st) = self.stats.lock() {
            *st = self.local_stats.clone();
        }
    }

    fn process_queue(&mut self, q_idx: usize, ram: &mut PageBuffer) -> IrqAction {
        let mut processed_any = false;
        while let Some(q) = self.transport.queues.get_mut(q_idx) {
            let popped = match q.pop_avail(ram) {
                Ok(v) => v,
                Err(_) => {
                    self.local_stats.errors += 1;
                    break;
                }
            };
            let Some((head, chain)) = popped else {
                break;
            };
            let used_len = self.handle_chain(q_idx, &chain, ram);
            if let Some(q) = self.transport.queues.get_mut(q_idx) {
                if q.push_used(ram, head, used_len).is_err() {
                    self.local_stats.errors += 1;
                }
            }
            processed_any = true;
        }
        if processed_any {
            self.transport.signal_used_ring()
        } else {
            IrqAction::None
        }
    }

    fn handle_chain(&mut self, q_idx: usize, chain: &[VirtDesc], ram: &mut PageBuffer) -> u32 {
        let mut in_buf = Vec::new();
        let mut out_descs: Vec<VirtDesc> = Vec::new();
        let mut max_out_bytes: usize = 0;

        for &desc in chain {
            if (desc.flags & VRING_DESC_F_WRITE) == 0 {
                if desc.len > 0 {
                    let Ok(slice) = ram.read_slice(desc.addr as usize, desc.len as usize) else {
                        self.local_stats.errors += 1;
                        return 0;
                    };
                    in_buf.extend_from_slice(slice);
                }
            } else {
                out_descs.push(desc);
                max_out_bytes = max_out_bytes.saturating_add(desc.len as usize);
            }
        }

        if q_idx == 0 {
            self.local_stats.hiprio_ops += 1;
        } else {
            self.local_stats.request_ops += 1;
        }

        let Some(reply) = self.dispatch_fuse_bytes(&in_buf, max_out_bytes) else {
            return 0;
        };
        if out_descs.is_empty() {
            return 0;
        }
        if reply.len() > max_out_bytes {
            self.local_stats.errors += 1;
            return 0;
        }

        let mut written: usize = 0;
        for desc in out_descs {
            if written >= reply.len() {
                break;
            }
            let chunk = (desc.len as usize).min(reply.len() - written);
            if ram
                .write_at(desc.addr as usize, &reply[written..written + chunk])
                .is_err()
            {
                self.local_stats.errors += 1;
                return written as u32;
            }
            written += chunk;
        }
        written as u32
    }

    /// Processes a raw FUSE request frame (`fuse_in_header + body`) and returns `Some(reply_bytes)`
    /// for requests expecting a reply, or `None` for one-way notifications (`FORGET`/`BATCH_FORGET`).
    pub fn dispatch_fuse_bytes(&mut self, in_buf: &[u8], max_out_bytes: usize) -> Option<Vec<u8>> {
        let Some(hdr) = FuseInHeader::from_bytes(in_buf) else {
            self.local_stats.errors += 1;
            return None;
        };
        let frame_len = (hdr.len as usize).min(in_buf.len());
        let body = if frame_len >= FuseInHeader::SIZE {
            &in_buf[FuseInHeader::SIZE..frame_len]
        } else {
            &[]
        };

        *self
            .local_stats
            .opcode_counts
            .entry(opcode_name(hdr.opcode).to_owned())
            .or_insert(0) += 1;

        match hdr.opcode {
            FUSE_FORGET => {
                self.handle_forget(hdr.nodeid, body);
                return None;
            }
            FUSE_BATCH_FORGET => {
                self.handle_batch_forget(body);
                return None;
            }
            FUSE_INTERRUPT => return None,
            _ => {}
        }

        let max_payload = max_out_bytes.saturating_sub(FuseOutHeader::SIZE);
        let result = self.dispatch_request(&hdr, body, max_payload);
        Some(encode_fuse_reply(hdr.unique, result))
    }

    fn dispatch_request(
        &mut self,
        hdr: &FuseInHeader,
        body: &[u8],
        max_payload: usize,
    ) -> Result<Vec<u8>, i32> {
        match hdr.opcode {
            FUSE_INIT => self.handle_init(body),
            FUSE_LOOKUP => self.handle_lookup(hdr.nodeid, body),
            FUSE_GETATTR => self.handle_getattr(hdr.nodeid, body),
            FUSE_SETATTR => self.handle_setattr(hdr.nodeid, body),
            FUSE_MKDIR => self.handle_mkdir(hdr.nodeid, body),
            FUSE_UNLINK => self.handle_unlink(hdr.nodeid, body),
            FUSE_RMDIR => self.handle_rmdir(hdr.nodeid, body),
            FUSE_RENAME => self.handle_rename(hdr.nodeid, body, false),
            FUSE_RENAME2 => self.handle_rename(hdr.nodeid, body, true),
            FUSE_OPEN => self.handle_open(hdr.nodeid, body),
            FUSE_CREATE => self.handle_create(hdr.nodeid, body),
            FUSE_READ => self.handle_read(body, max_payload),
            FUSE_WRITE => self.handle_write(body),
            FUSE_STATFS => Ok(Self::handle_statfs()),
            FUSE_RELEASE => self.handle_release(body),
            FUSE_FLUSH => self.handle_flush(body),
            FUSE_FSYNC => self.handle_fsync(body),
            FUSE_FSYNCDIR | FUSE_SYNCFS => Ok(Vec::new()),
            FUSE_OPENDIR => self.handle_opendir(hdr.nodeid),
            FUSE_READDIR => self.handle_readdir(body, max_payload),
            FUSE_RELEASEDIR => self.handle_releasedir(body),
            FUSE_ACCESS => self.handle_access(hdr.nodeid),
            FUSE_DESTROY => self.handle_destroy(),
            FUSE_LSEEK | FUSE_GETXATTR | FUSE_LISTXATTR | FUSE_SETXATTR | FUSE_REMOVEXATTR
            | FUSE_STATX | FUSE_READDIRPLUS | FUSE_SYMLINK | FUSE_LINK | FUSE_MKNOD
            | FUSE_READLINK | FUSE_FALLOCATE => Err(ERRNO_ENOSYS),
            _ => Err(ERRNO_ENOSYS),
        }
    }
}

impl Drop for VirtioFs {
    fn drop(&mut self) {
        self.sync_stats();
    }
}

impl MmioDevice for VirtioFs {
    fn name(&self) -> &'static str {
        "virtio-fs"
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
            return IrqAction::None;
        }
        let val = read_le_u32_from_slice(data, size);
        let (notify_q, irq) = self.transport.write_common_u32(offset, val);
        if let Some(q_idx) = notify_q {
            return self.process_queue(q_idx, ram);
        }
        if offset == 0x070 {
            self.sync_stats();
        }
        irq
    }
}
